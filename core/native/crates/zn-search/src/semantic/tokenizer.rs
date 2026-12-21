//! Zero-dependency pure-Rust BPE Metaspace tokenizer for Hugging Face `tokenizer.json`.
//!
//! Targets SentencePiece-derived models such as `hotchpotch/bekko-embedding-v1-a8m` / `a25m`,
//! supporting `▁` Metaspace replacement, BPE merges (both `"a b"` and `["a", "b"]` JSON forms),
//! `<0xXX>` UTF-8 byte fallback, `<bos>`/`<eos>` framing, and dynamic batch padding.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use serde_json::Value;
use zn_base::error::{CoreError, CoreResult};

const METASPACE: char = '\u{2581}'; // '▁'
const NONE_IDX: usize = usize::MAX;

/// Pure-Rust Metaspace BPE tokenizer loaded from a Hugging Face `tokenizer.json` payload.
#[derive(Debug, Clone)]
pub struct BekkoTokenizer {
    vocab: HashMap<String, i64>,
    /// Maps `(left_id, right_id)` -> `(merge_rank, merged_id)`.
    merges: HashMap<(i64, i64), (usize, i64)>,
    byte_tokens: [Option<i64>; 256],
    pad_id: i64,
    eos_id: i64,
    bos_id: i64,
    unk_id: i64,
}

impl BekkoTokenizer {
    /// Parses a Hugging Face `tokenizer.json` string into a [`BekkoTokenizer`].
    pub fn from_json_str(json: &str) -> CoreResult<Self> {
        let root: Value = serde_json::from_str(json)?;
        let model = root
            .get("model")
            .and_then(Value::as_object)
            .ok_or_else(|| CoreError::InvalidInput("tokenizer.json missing model object".to_owned()))?;

        let vocab_obj = model
            .get("vocab")
            .and_then(Value::as_object)
            .ok_or_else(|| CoreError::InvalidInput("tokenizer.json missing model.vocab".to_owned()))?;

        let mut vocab: HashMap<String, i64> = HashMap::with_capacity(vocab_obj.len());
        for (tok, id_val) in vocab_obj {
            if let Some(id) = id_val.as_i64() {
                vocab.insert(tok.clone(), id);
            }
        }

        if let Some(added) = root.get("added_tokens").and_then(Value::as_array) {
            for entry in added {
                if let (Some(content), Some(id)) = (
                    entry.get("content").and_then(Value::as_str),
                    entry.get("id").and_then(Value::as_i64),
                ) {
                    vocab.entry(content.to_owned()).or_insert(id);
                }
            }
        }

        let unk_token = model
            .get("unk_token")
            .and_then(Value::as_str)
            .unwrap_or("<unk>");
        let pad_id = vocab.get("<pad>").copied().unwrap_or(0);
        let eos_id = vocab.get("<eos>").copied().unwrap_or(1);
        let bos_id = vocab.get("<bos>").copied().unwrap_or(2);
        let unk_id = vocab.get(unk_token).copied().unwrap_or(3);

        let mut byte_tokens = [None; 256];
        for (b, slot) in byte_tokens.iter_mut().enumerate() {
            let key = format!("<0x{b:02X}>");
            *slot = vocab.get(&key).copied();
        }

        let mut merges: HashMap<(i64, i64), (usize, i64)> = HashMap::new();
        if let Some(merge_arr) = model.get("merges").and_then(Value::as_array) {
            merges.reserve(merge_arr.len());
            let mut merged_buf = String::new();
            for (rank, entry) in merge_arr.iter().enumerate() {
                let pair: Option<(&str, &str)> = match entry {
                    Value::String(s) => s.split_once(' '),
                    Value::Array(arr) if arr.len() == 2 => {
                        match (arr.first().and_then(Value::as_str), arr.get(1).and_then(Value::as_str)) {
                            (Some(a), Some(b)) => Some((a, b)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let Some((left, right)) = pair else {
                    continue;
                };
                let (Some(&id_l), Some(&id_r)) = (vocab.get(left), vocab.get(right)) else {
                    continue;
                };
                merged_buf.clear();
                merged_buf.push_str(left);
                merged_buf.push_str(right);
                if let Some(&id_merged) = vocab.get(merged_buf.as_str()) {
                    merges.entry((id_l, id_r)).or_insert((rank, id_merged));
                }
            }
        }

        Ok(Self {
            vocab,
            merges,
            byte_tokens,
            pad_id,
            eos_id,
            bos_id,
            unk_id,
        })
    }

    /// Encodes a single string into `(input_ids, attention_mask)` framed with `<bos>` and `<eos>`.
    pub fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        leading_space: bool,
    ) -> (Vec<i64>, Vec<i64>) {
        if max_tokens == 0 {
            return (Vec::new(), Vec::new());
        }
        if max_tokens == 1 {
            return (vec![self.bos_id], vec![1]);
        }
        if max_tokens == 2 || text.is_empty() {
            return (vec![self.bos_id, self.eos_id], vec![1, 1]);
        }

        let max_content = max_tokens - 2;
        let mut normalized = String::with_capacity(text.len().saturating_add(4));
        if leading_space && !text.starts_with(' ') && !text.starts_with(METASPACE) {
            normalized.push(METASPACE);
        }
        for ch in text.chars() {
            if ch == ' ' {
                normalized.push(METASPACE);
            } else {
                normalized.push(ch);
            }
        }

        let mut ids = Vec::with_capacity(normalized.len().min(max_tokens).saturating_add(2));
        ids.push(self.bos_id);

        let mut piece_tokens: Vec<i64> = Vec::new();
        for piece in split_metaspace_pieces(&normalized) {
            if ids.len().saturating_sub(1) >= max_content {
                break;
            }
            self.encode_piece(piece, &mut piece_tokens);
            let remaining = max_content.saturating_sub(ids.len().saturating_sub(1));
            let take = remaining.min(piece_tokens.len());
            ids.extend_from_slice(&piece_tokens[..take]);
        }

        ids.push(self.eos_id);
        let attention_mask = vec![1i64; ids.len()];
        (ids, attention_mask)
    }

    /// Encodes a batch of strings, padding shorter sequences on the right with `pad_id` / `0`.
    pub fn encode_batch(
        &self,
        texts: &[&str],
        max_tokens: usize,
        leading_space: bool,
    ) -> (Vec<Vec<i64>>, Vec<Vec<i64>>) {
        if texts.is_empty() {
            return (Vec::new(), Vec::new());
        }

        let mut all_ids = Vec::with_capacity(texts.len());
        let mut all_masks = Vec::with_capacity(texts.len());
        let mut max_len = 0usize;

        for &text in texts {
            let (ids, mask) = self.encode(text, max_tokens, leading_space);
            max_len = max_len.max(ids.len());
            all_ids.push(ids);
            all_masks.push(mask);
        }

        for (ids, mask) in all_ids.iter_mut().zip(all_masks.iter_mut()) {
            if ids.len() < max_len {
                ids.resize(max_len, self.pad_id);
                mask.resize(max_len, 0);
            }
        }

        (all_ids, all_masks)
    }

    fn encode_piece(&self, piece: &str, out: &mut Vec<i64>) {
        out.clear();
        if piece.is_empty() {
            return;
        }
        // Fast path: whole piece already exists in vocab (common for short words / punctuation).
        if let Some(&id) = self.vocab.get(piece) {
            out.push(id);
            return;
        }

        let mut utf8_buf = [0u8; 4];
        for ch in piece.chars() {
            let s = ch.encode_utf8(&mut utf8_buf);
            if let Some(&id) = self.vocab.get(s) {
                out.push(id);
            } else {
                for &b in s.as_bytes() {
                    let id = self.byte_tokens[b as usize].unwrap_or(self.unk_id);
                    out.push(id);
                }
            }
        }

        if out.len() <= 1 || self.merges.is_empty() {
            return;
        }

        if out.len() <= 64 {
            self.apply_bpe_linear(out);
        } else {
            self.apply_bpe_heap(out);
        }
    }

    fn apply_bpe_linear(&self, tokens: &mut Vec<i64>) {
        while tokens.len() >= 2 {
            let mut best_rank = usize::MAX;
            let mut best_pos = NONE_IDX;
            let mut best_merged = 0i64;

            for i in 0..tokens.len() - 1 {
                if let Some(&(rank, merged)) = self.merges.get(&(tokens[i], tokens[i + 1])) {
                    if rank < best_rank {
                        best_rank = rank;
                        best_pos = i;
                        best_merged = merged;
                    }
                }
            }

            if best_pos == NONE_IDX {
                break;
            }
            tokens[best_pos] = best_merged;
            tokens.remove(best_pos + 1);
        }
    }

    fn apply_bpe_heap(&self, tokens: &mut Vec<i64>) {
        let len = tokens.len();
        let mut prev = vec![NONE_IDX; len];
        let mut next = vec![NONE_IDX; len];
        let mut alive = vec![true; len];
        let mut ver = vec![0u32; len];
        let mut heap: BinaryHeap<Reverse<(usize, usize, u32, u32)>> = BinaryHeap::new();

        for i in 0..len {
            if i > 0 {
                prev[i] = i - 1;
            }
            if i + 1 < len {
                next[i] = i + 1;
                if let Some(&(rank, _)) = self.merges.get(&(tokens[i], tokens[i + 1])) {
                    heap.push(Reverse((rank, i, 0, 0)));
                }
            }
        }

        while let Some(Reverse((_, left, left_ver, right_ver))) = heap.pop() {
            if !alive[left] || ver[left] != left_ver {
                continue;
            }
            let right = next[left];
            if right == NONE_IDX || !alive[right] || ver[right] != right_ver {
                continue;
            }
            let Some(&(_, merged)) = self.merges.get(&(tokens[left], tokens[right])) else {
                continue;
            };

            tokens[left] = merged;
            ver[left] = ver[left].wrapping_add(1);
            alive[right] = false;

            let right_next = next[right];
            next[left] = right_next;
            if right_next != NONE_IDX {
                prev[right_next] = left;
            }

            let left_prev = prev[left];
            if left_prev != NONE_IDX {
                if let Some(&(rank, _)) = self.merges.get(&(tokens[left_prev], tokens[left])) {
                    heap.push(Reverse((rank, left_prev, ver[left_prev], ver[left])));
                }
            }
            if right_next != NONE_IDX {
                if let Some(&(rank, _)) = self.merges.get(&(tokens[left], tokens[right_next])) {
                    heap.push(Reverse((rank, left, ver[left], ver[right_next])));
                }
            }
        }

        let mut compact = Vec::with_capacity(len);
        let mut cur = 0usize;
        while cur != NONE_IDX {
            if alive[cur] {
                compact.push(tokens[cur]);
            }
            cur = next[cur];
        }
        *tokens = compact;
    }
}

/// Splits a metaspace-normalized string right before each run of `▁` (keeping consecutive `▁`
/// together so indentation merges continue to work without creating quadratic spans).
fn split_metaspace_pieces(s: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0usize;
    let mut prev_was_meta = false;

    for (idx, ch) in s.char_indices() {
        let is_meta = ch == METASPACE;
        if idx > start && is_meta && !prev_was_meta {
            if let Some(piece) = s.get(start..idx) {
                pieces.push(piece);
            }
            start = idx;
        }
        prev_was_meta = is_meta;
    }
    if start < s.len() {
        if let Some(piece) = s.get(start..) {
            pieces.push(piece);
        }
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mini_bekko_json() -> String {
        let mut vocab = serde_json::Map::new();
        vocab.insert("<pad>".into(), 0.into());
        vocab.insert("<eos>".into(), 1.into());
        vocab.insert("<bos>".into(), 2.into());
        vocab.insert("<unk>".into(), 3.into());
        vocab.insert("▁".into(), 4.into());
        vocab.insert("h".into(), 5.into());
        vocab.insert("e".into(), 6.into());
        vocab.insert("l".into(), 7.into());
        vocab.insert("o".into(), 8.into());
        vocab.insert("w".into(), 9.into());
        vocab.insert("r".into(), 10.into());
        vocab.insert("d".into(), 11.into());
        vocab.insert("he".into(), 12.into());
        vocab.insert("ll".into(), 13.into());
        vocab.insert("hell".into(), 14.into());
        vocab.insert("hello".into(), 15.into());
        vocab.insert("▁hello".into(), 16.into());
        vocab.insert("▁w".into(), 17.into());
        vocab.insert("or".into(), 18.into());
        vocab.insert("ld".into(), 19.into());
        vocab.insert("▁wor".into(), 20.into());
        vocab.insert("▁world".into(), 21.into());

        let mut next_id = 100i64;
        for b in 0u8..=255 {
            vocab.insert(format!("<0x{b:02X}>"), next_id.into());
            next_id += 1;
        }

        serde_json::json!({
            "added_tokens": [
                { "id": 0, "content": "<pad>", "special": true },
                { "id": 1, "content": "<eos>", "special": true },
                { "id": 2, "content": "<bos>", "special": true },
                { "id": 3, "content": "<unk>", "special": true }
            ],
            "model": {
                "type": "BPE",
                "unk_token": "<unk>",
                "byte_fallback": true,
                "vocab": vocab,
                "merges": [
                    "h e",
                    ["l", "l"],
                    "he ll",
                    "hell o",
                    "▁ hello",
                    "▁ w",
                    "o r",
                    "l d",
                    "▁w or",
                    "▁wor ld"
                ]
            }
        })
        .to_string()
    }

    #[test]
    fn encodes_bpe_merges_metaspace_and_byte_fallback() {
        let tok = BekkoTokenizer::from_json_str(&mini_bekko_json()).unwrap();

        let (ids, mask) = tok.encode("hello world", 32, true);
        assert_eq!(ids, vec![2, 16, 21, 1]);
        assert_eq!(mask, vec![1, 1, 1, 1]);

        let (ids_no_lead, _) = tok.encode("hello world", 32, false);
        assert_eq!(ids_no_lead, vec![2, 15, 21, 1]);

        // UTF-8 byte fallback for CJK and emoji bytes.
        let sample = "中🔬";
        let (utf8_ids, utf8_mask) = tok.encode(sample, 64, false);
        let expected_bytes: Vec<i64> = sample.as_bytes().iter().map(|&b| 100 + b as i64).collect();
        let mut expected = vec![2i64];
        expected.extend(expected_bytes);
        expected.push(1);
        assert_eq!(utf8_ids, expected);
        assert_eq!(utf8_mask, vec![1i64; expected.len()]);

        // Truncation respects max_tokens including <bos>/<eos>.
        let (trunc_ids, trunc_mask) = tok.encode(sample, 5, false);
        assert_eq!(trunc_ids.len(), 5);
        assert_eq!(trunc_ids[0], 2);
        assert_eq!(trunc_ids[4], 1);
        assert_eq!(trunc_mask, vec![1, 1, 1, 1, 1]);
    }

    #[test]
    fn encode_batch_pads_to_longest_sequence() {
        let tok = BekkoTokenizer::from_json_str(&mini_bekko_json()).unwrap();
        let (batch_ids, batch_mask) = tok.encode_batch(&["hello", "hello world"], 32, true);
        assert_eq!(batch_ids.len(), 2);
        assert_eq!(batch_ids[0], vec![2, 16, 1, 0]);
        assert_eq!(batch_mask[0], vec![1, 1, 1, 0]);
        assert_eq!(batch_ids[1], vec![2, 16, 21, 1]);
        assert_eq!(batch_mask[1], vec![1, 1, 1, 1]);
    }

    #[test]
    fn heap_bpe_matches_linear_bpe_on_long_piece() {
        let tok = BekkoTokenizer::from_json_str(&mini_bekko_json()).unwrap();
        let long = "h".repeat(40) + &"e".repeat(40);
        let mut lin = Vec::new();
        for ch in long.chars() {
            lin.push(*tok.vocab.get(&ch.to_string()).unwrap());
        }
        let mut heap = lin.clone();
        tok.apply_bpe_linear(&mut lin);
        tok.apply_bpe_heap(&mut heap);
        assert_eq!(heap, lin);
    }
}

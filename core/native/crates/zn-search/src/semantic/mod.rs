//! Zotero `#6012`-compatible semantic & hybrid search core.
//!
//! Provides model specifications, page-aware text chunking, deterministic content hashing,
//! a portable [`TextEmbedder`] trait with an offline [`LexicalHashEmbedder`] fallback,
//! SIMD-accelerated `i8[256]` vector scoring ([`simd`]), a pure-Rust Metaspace BPE
//! tokenizer ([`tokenizer`]), and SQLite persistence + Reciprocal Rank Fusion ([`store`]).

pub mod simd;
pub mod store;
pub mod tokenizer;

use std::collections::HashMap;

use zn_base::error::{CoreError, CoreResult};

use crate::search::fold::fold_search_text;
use zn_db::migrations::search_text::is_cjk_char;

/// Embedding dimensionality used by Zotero `#6012` (`bekko-embedding-v1-*` Matryoshka slice).
pub const EMBED_DIM: usize = 256;

/// On-disk SQLite schema / serialization version for `embeddingsMeta`.
pub const STORAGE_VERSION: i64 = 1;

/// Reciprocal Rank Fusion smoothing constant (`1 / (RRF_K + rank)`).
pub const RRF_K: f32 = 60.0;

/// Queries with strictly more than this many terms rank by semantic score alone.
pub const LONG_QUERY_TERMS: usize = 10;

/// Static configuration and score calibration metadata for a 256-dim embedding model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SemanticModelSpec {
    pub name: &'static str,
    pub revision: u32,
    pub model_id: &'static str,
    pub dims: usize,
    pub max_tokens: usize,
    pub leading_space: bool,
    pub min_score: f32,
    pub max_display_score: f32,
}

impl SemanticModelSpec {
    /// Returns the Zotero-compatible version tag (`"{name}/{revision}"`).
    pub fn model_version(&self) -> String {
        format!("{}/{}", self.name, self.revision)
    }
}

/// On-device `bekko-embedding-v1-a8m` specification matching Zotero `#6012`.
pub const BEKKO_LOCAL_MODEL: SemanticModelSpec = SemanticModelSpec {
    name: "bekko-embedding-v1-a8m",
    revision: 1,
    model_id: "hotchpotch/bekko-embedding-v1-a8m",
    dims: EMBED_DIM,
    max_tokens: 8192,
    leading_space: true,
    min_score: 0.34,
    max_display_score: 0.54,
};

/// Remote / higher-capacity `bekko-embedding-v1-a25m` specification matching Zotero `#6012`.
pub const BEKKO_REMOTE_MODEL: SemanticModelSpec = SemanticModelSpec {
    name: "bekko-embedding-v1-a25m",
    revision: 1,
    model_id: "hotchpotch/bekko-embedding-v1-a25m",
    dims: EMBED_DIM,
    max_tokens: 8192,
    leading_space: true,
    min_score: 0.27,
    max_display_score: 0.57,
};

/// Built-in zero-dependency lexical hash embedder model spec.
pub const LEXICAL_HASH_MODEL: SemanticModelSpec = SemanticModelSpec {
    name: "zinc-hash-256",
    revision: 1,
    model_id: "zinc/lexical-hash-256",
    dims: EMBED_DIM,
    max_tokens: 8192,
    leading_space: false,
    min_score: 0.12,
    max_display_score: 0.65,
};

/// A single chunk of text extracted from an item or PDF attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChunk {
    pub chunk_index: i32,
    pub text: String,
    pub page_num: Option<u32>,
}

/// Splits text (optionally `\x0c`-delimited PDF pages) into overlapping chunks.
///
/// Respects UTF-8 character boundaries and prefers splitting on whitespace word boundaries
/// while tracking exact 1-based `page_num` whenever form-feed page delimiters are present.
pub fn chunk_text_with_pages(
    text: &str,
    max_chars: usize,
    overlap_chars: usize,
) -> Vec<TextChunk> {
    if max_chars == 0 || text.trim().is_empty() {
        return Vec::new();
    }

    let effective_overlap = overlap_chars.min(max_chars.saturating_sub(1));
    let has_pages = text.contains('\x0c');
    let mut chunks = Vec::new();
    let mut next_chunk_index: i32 = 0;

    let segments: Vec<(Option<u32>, &str)> = if has_pages {
        text.split('\x0c')
            .enumerate()
            .map(|(idx, page)| {
                let page_num = u32::try_from(idx.saturating_add(1)).ok();
                (page_num, page)
            })
            .collect()
    } else {
        vec![(None, text)]
    };

    for (page_num, raw_segment) in segments {
        let trimmed = raw_segment.trim();
        if trimmed.is_empty() {
            continue;
        }

        let char_indices: Vec<(usize, char)> = trimmed.char_indices().collect();
        let total_chars = char_indices.len();
        let mut start_char = 0usize;

        while start_char < total_chars {
            let mut end_char = (start_char.saturating_add(max_chars)).min(total_chars);

            if end_char < total_chars {
                // Pull back to the nearest whitespace boundary in the trailing half of the chunk
                // while guaranteeing enough forward progress past `overlap`.
                let min_step = (max_chars / 2)
                    .max(effective_overlap.saturating_add(1))
                    .min(max_chars);
                let min_end = start_char.saturating_add(min_step).min(end_char);
                for idx in (min_end..=end_char).rev() {
                    if let Some(&(_, ch)) = char_indices.get(idx) {
                        if ch.is_whitespace() {
                            end_char = idx;
                            break;
                        }
                    }
                }
            }

            let byte_start = match char_indices.get(start_char) {
                Some(&(b, _)) => b,
                None => break,
            };
            let byte_end = char_indices
                .get(end_char)
                .map_or(trimmed.len(), |&(b, _)| b);

            let slice = trimmed
                .get(byte_start..byte_end)
                .map(str::trim)
                .unwrap_or("");
            if !slice.is_empty() {
                chunks.push(TextChunk {
                    chunk_index: next_chunk_index,
                    text: slice.to_owned(),
                    page_num,
                });
                next_chunk_index = next_chunk_index.saturating_add(1);
            }

            if end_char >= total_chars {
                break;
            }

            let mut next_start = end_char.saturating_sub(effective_overlap);
            if next_start <= start_char {
                next_start = end_char;
            } else if effective_overlap > 0 && next_start < end_char {
                // Snap overlap start forward to a clean word boundary if one sits before `end_char`.
                let mut snapped = next_start;
                let starts_mid_word = char_indices
                    .get(snapped.saturating_sub(1))
                    .is_some_and(|&(_, c)| !c.is_whitespace())
                    && char_indices
                        .get(snapped)
                        .is_some_and(|&(_, c)| !c.is_whitespace());
                if starts_mid_word {
                    while snapped < end_char
                        && char_indices
                            .get(snapped)
                            .is_some_and(|&(_, c)| !c.is_whitespace())
                    {
                        snapped += 1;
                    }
                }
                while snapped < end_char
                    && char_indices
                        .get(snapped)
                        .is_some_and(|&(_, c)| c.is_whitespace())
                {
                    snapped += 1;
                }
                if snapped < end_char {
                    next_start = snapped;
                }
            }

            if next_start <= start_char {
                start_char = end_char;
            } else {
                start_char = next_start;
            }
        }
    }

    chunks
}

#[inline]
fn fnv1a_64_seeded(bytes: &[u8], seed: u64) -> u64 {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01B3;
    let mut hash = seed;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Computes a fast deterministic 128-bit lowercase hex hash for incremental re-indexing.
pub fn content_hash_hex(text: &str) -> String {
    const SEED_A: u64 = 0xCBF2_9CE4_8422_2325;
    const SEED_B: u64 = 0x8422_2325_CBF2_9CE4;
    let bytes = text.as_bytes();
    let len_mix = bytes.len() as u64;
    let h1 = splitmix64(fnv1a_64_seeded(bytes, SEED_A) ^ len_mix);
    let h2 = splitmix64(fnv1a_64_seeded(bytes, SEED_B).wrapping_add(len_mix.rotate_left(17)));
    format!("{h1:016x}{h2:016x}")
}

/// Abstraction over local ONNX, remote API, or built-in lexical hash embedding providers.
pub trait TextEmbedder: Send + Sync {
    fn model_spec(&self) -> SemanticModelSpec;

    fn embed_batch(&self, texts: &[&str]) -> CoreResult<Vec<[i8; EMBED_DIM]>>;

    fn embed_one(&self, text: &str) -> CoreResult<[i8; EMBED_DIM]> {
        let mut out = self.embed_batch(&[text])?;
        out.pop().ok_or_else(|| {
            CoreError::InvalidInput("embed_batch returned empty result for single input".to_owned())
        })
    }
}

/// Zero-dependency deterministic 256-dim `i8` embedder using folded word + 3/4-gram feature hashing.
///
/// Serves instant offline/demo/WASM semantic search and "Similar in Library" when neural ONNX
/// weights are not loaded.
#[derive(Debug, Clone, Copy, Default)]
pub struct LexicalHashEmbedder;

impl LexicalHashEmbedder {
    pub const fn new() -> Self {
        Self
    }

    #[inline]
    fn add_feature(acc: &mut [f32; EMBED_DIM], bytes: &[u8], seed: u64, weight: f32) {
        let h = splitmix64(fnv1a_64_seeded(bytes, seed));
        let bucket = (h & 0xFF) as usize;
        let sign = if ((h >> 8) & 1) == 0 { 1.0f32 } else { -1.0f32 };
        if let Some(slot) = acc.get_mut(bucket) {
            *slot += sign * weight;
        }
    }

    fn embed_str(text: &str) -> [i8; EMBED_DIM] {
        let folded = fold_search_text(text);
        let s = folded.as_ref();
        if s.is_empty() {
            return [0i8; EMBED_DIM];
        }

        let mut acc = [0.0f32; EMBED_DIM];
        let mut word_counts: HashMap<&str, u32> = HashMap::new();
        let mut cjk_chars: Vec<char> = Vec::new();
        let mut in_word_start: Option<usize> = None;

        for (idx, ch) in s.char_indices() {
            if is_cjk_char(ch) {
                if let Some(start) = in_word_start.take() {
                    if let Some(word) = s.get(start..idx) {
                        if !word.is_empty() {
                            *word_counts.entry(word).or_insert(0) += 1;
                        }
                    }
                }
                cjk_chars.push(ch);
            } else if ch.is_alphanumeric() {
                if !cjk_chars.is_empty() {
                    Self::flush_cjk(&mut acc, &cjk_chars);
                    cjk_chars.clear();
                }
                if in_word_start.is_none() {
                    in_word_start = Some(idx);
                }
            } else {
                if let Some(start) = in_word_start.take() {
                    if let Some(word) = s.get(start..idx) {
                        if !word.is_empty() {
                            *word_counts.entry(word).or_insert(0) += 1;
                        }
                    }
                }
                if !cjk_chars.is_empty() {
                    Self::flush_cjk(&mut acc, &cjk_chars);
                    cjk_chars.clear();
                }
            }
        }
        if let Some(start) = in_word_start {
            if let Some(word) = s.get(start..) {
                if !word.is_empty() {
                    *word_counts.entry(word).or_insert(0) += 1;
                }
            }
        }
        if !cjk_chars.is_empty() {
            Self::flush_cjk(&mut acc, &cjk_chars);
        }

        const SEED_WORD: u64 = 0x1111_2222_3333_4444;
        const SEED_3GRAM: u64 = 0x5555_6666_7777_8888;
        const SEED_4GRAM: u64 = 0x9999_AAAA_BBBB_CCCC;

        let mut char_offsets: Vec<usize> = Vec::new();
        for (word, count) in word_counts {
            // Sublinear term-frequency damping keeps repeated words from dominating long chunks.
            let tf = 1.0 + (count as f32).ln();
            let word_len_chars = word.chars().count();
            let word_weight = if word_len_chars <= 2 {
                1.2 * tf
            } else {
                2.0 * tf
            };
            Self::add_feature(&mut acc, word.as_bytes(), SEED_WORD, word_weight);

            if word_len_chars >= 3 {
                char_offsets.clear();
                for (b_idx, _) in word.char_indices() {
                    char_offsets.push(b_idx);
                }
                char_offsets.push(word.len());

                let n = word_len_chars;
                for i in 0..=n.saturating_sub(3) {
                    if let (Some(&b0), Some(&b1)) = (char_offsets.get(i), char_offsets.get(i + 3)) {
                        if let Some(gram) = word.get(b0..b1) {
                            Self::add_feature(&mut acc, gram.as_bytes(), SEED_3GRAM, 0.7 * tf);
                        }
                    }
                }
                if n >= 4 {
                    for i in 0..=n.saturating_sub(4) {
                        if let (Some(&b0), Some(&b1)) =
                            (char_offsets.get(i), char_offsets.get(i + 4))
                        {
                            if let Some(gram) = word.get(b0..b1) {
                                Self::add_feature(&mut acc, gram.as_bytes(), SEED_4GRAM, 0.5 * tf);
                            }
                        }
                    }
                }
            }
        }

        let normalized = simd::l2_normalize_truncate_256(&acc);
        simd::quantize_i8_256(&normalized, None)
    }

    fn flush_cjk(acc: &mut [f32; EMBED_DIM], chars: &[char]) {
        const SEED_CJK1: u64 = 0x2468_ACE0_1357_9BDF;
        const SEED_CJK2: u64 = 0xFDB9_7531_0ECA_8642;
        let mut buf = [0u8; 8];
        for &c in chars {
            let s = c.encode_utf8(&mut buf[..4]);
            Self::add_feature(acc, s.as_bytes(), SEED_CJK1, 1.0);
        }
        for pair in chars.windows(2) {
            let len1 = pair[0].encode_utf8(&mut buf[..4]).len();
            let len2 = pair[1].encode_utf8(&mut buf[len1..len1 + 4]).len();
            Self::add_feature(acc, &buf[..len1 + len2], SEED_CJK2, 1.5);
        }
    }
}

impl TextEmbedder for LexicalHashEmbedder {
    fn model_spec(&self) -> SemanticModelSpec {
        LEXICAL_HASH_MODEL
    }

    fn embed_batch(&self, texts: &[&str]) -> CoreResult<Vec<[i8; EMBED_DIM]>> {
        Ok(texts.iter().map(|t| Self::embed_str(t)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_specs_match_zotero_6012() {
        assert_eq!(BEKKO_LOCAL_MODEL.model_version(), "bekko-embedding-v1-a8m/1");
        assert_eq!(
            BEKKO_REMOTE_MODEL.model_version(),
            "bekko-embedding-v1-a25m/1"
        );
        assert_eq!(BEKKO_LOCAL_MODEL.dims, EMBED_DIM);
        assert_eq!(BEKKO_REMOTE_MODEL.dims, EMBED_DIM);
        assert_eq!(STORAGE_VERSION, 1);
        assert_eq!(RRF_K, 60.0);
        assert_eq!(LONG_QUERY_TERMS, 10);
    }

    #[test]
    fn chunk_text_tracks_pdf_pages_and_utf8_word_boundaries() {
        let doc = "Alpha beta gamma delta epsilon.\x0c\x0cZeta eta theta iota kappa lambda mu.";
        let chunks = chunk_text_with_pages(doc, 22, 6);
        assert!(chunks.len() >= 3);
        assert_eq!(chunks[0].chunk_index, 0);
        assert_eq!(chunks[0].page_num, Some(1));
        assert!(chunks.iter().any(|c| c.page_num == Some(3)));
        assert!(!chunks.iter().any(|c| c.page_num == Some(2)));
        for (i, c) in chunks.iter().enumerate() {
            assert_eq!(c.chunk_index, i as i32);
            assert!(!c.text.is_empty());
        }

        // Multibyte UTF-8 text must never split inside a codepoint.
        let utf8 = "café naïve résumé 日本語の研究データ 🧬🔬 analysis summary";
        let utf8_chunks = chunk_text_with_pages(utf8, 18, 5);
        assert!(utf8_chunks.len() >= 2);
        assert!(utf8_chunks.iter().all(|c| c.page_num.is_none()));
    }

    #[test]
    fn content_hash_is_deterministic_and_sensitive() {
        let h1 = content_hash_hex("deep learning for radiology");
        let h2 = content_hash_hex("deep learning for radiology");
        let h3 = content_hash_hex("deep learning for pathology");
        assert_eq!(h1.len(), 32);
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
    }

    #[test]
    fn lexical_hash_embedder_ranks_related_text_higher() {
        let embedder = LexicalHashEmbedder::new();
        let q = embedder
            .embed_one("neural networks pulmonary nodule segmentation")
            .unwrap();
        let rel = embedder
            .embed_one("deep neural network for lung nodule segmentation in ct scans")
            .unwrap();
        let unrl = embedder
            .embed_one("renaissance Florentine banking ledgers and guild taxation")
            .unwrap();
        let s_rel = simd::cosine_i8_256(&q, &rel);
        let s_unrl = simd::cosine_i8_256(&q, &unrl);
        assert!(s_rel > s_unrl, "expected {s_rel} > {s_unrl}");
        assert!(s_rel > 0.25);
        assert_eq!(embedder.embed_one("   ").unwrap(), [0i8; EMBED_DIM]);
    }
}

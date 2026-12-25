//! Last-written bibliography copy, single-range diff, and text check for word processors.
//!
//! Pure Rust: no threads, no filesystem, no network, no clock, no `unsafe`, and `wasm32`-clean.

use super::{norm_text, Run};

/// Maximum number of documents kept by [`DocCopies`].
pub const MAX_DOCS: usize = 8;

/// One formatted bibliography entry stored in [`DocCopy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub runs: Vec<Run>,
}

/// One contiguous slice replacement turning `old` into `new`.
///
/// Word charges per call, so replacing `start..start + removed` with `inserted` in one call
/// handles inserts, deletes, edits, and numbered-style renumbers without a threshold or special
/// "replace all" case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BibliographyChange<'a> {
    pub start: usize,
    pub removed: usize,
    pub inserted: &'a [Entry],
}

/// Return the minimal contiguous change between `old` and `new`, or `None` if they are equal.
pub fn bibliography_change<'a>(old: &[Entry], new: &'a [Entry]) -> Option<BibliographyChange<'a>> {
    let mut start = 0usize;
    while start < old.len() && start < new.len() && old[start] == new[start] {
        start += 1;
    }
    if start == old.len() && start == new.len() {
        return None;
    }
    let mut suffix = 0usize;
    while suffix < old.len() - start
        && suffix < new.len() - start
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    Some(BibliographyChange {
        start,
        removed: old.len() - start - suffix,
        inserted: &new[start..new.len() - suffix],
    })
}

/// True only if the document's reference list still reads exactly as Zinc wrote it.
///
/// Normalizes `\r\n` and `\r` (Word paragraph marks) to `\n` via `integration::norm_text`.
/// Rejects any edited, added (including blank), or removed paragraph; when `false`, the caller
/// rewrites the whole reference list.
pub fn matches_text(entries: &[Entry], text_in_document: &str) -> bool {
    if entries.is_empty() {
        return text_in_document.is_empty();
    }
    let cap: usize = entries
        .iter()
        .map(|e| e.runs.iter().map(|r| r.t.len()).sum::<usize>() + 1)
        .sum();
    let mut expected = String::with_capacity(cap);
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            expected.push('\n');
        }
        for run in &entry.runs {
            expected.push_str(&run.t);
        }
    }
    norm_text(&expected) == norm_text(text_in_document)
}

/// Last bibliography state Zinc confirmed writing for one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocCopy {
    pub entries: Vec<Entry>,
    pub style_id: String,
    pub locale: String,
}

/// Bounded LRU store (at most [`MAX_DOCS`] documents) keyed by document ID.
///
/// Call `remove` whenever a write fails.
#[derive(Debug, Default)]
pub struct DocCopies {
    docs: Vec<(String, DocCopy)>,
}

impl DocCopies {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&mut self, doc_id: &str) -> Option<&DocCopy> {
        let pos = self.docs.iter().position(|(id, _)| id == doc_id)?;
        let last = self.docs.len() - 1;
        if pos != last {
            let item = self.docs.remove(pos);
            self.docs.push(item);
        }
        self.docs.last().map(|(_, copy)| copy)
    }

    pub fn insert(&mut self, doc_id: impl Into<String>, copy: DocCopy) {
        let doc_id = doc_id.into();
        if let Some(pos) = self.docs.iter().position(|(id, _)| id == &doc_id) {
            self.docs.remove(pos);
        } else if self.docs.len() >= MAX_DOCS {
            self.docs.remove(0);
        }
        self.docs.push((doc_id, copy));
    }

    pub fn remove(&mut self, doc_id: &str) {
        if let Some(pos) = self.docs.iter().position(|(id, _)| id == doc_id) {
            self.docs.remove(pos);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng64(u64);

    impl Rng64 {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn gen_range(&mut self, upper: usize) -> usize {
            if upper <= 1 {
                0
            } else {
                (self.next_u64() as usize) % upper
            }
        }
    }

    fn entry(key: &str, text: &str) -> Entry {
        Entry {
            key: key.to_owned(),
            runs: vec![Run {
                t: text.to_owned(),
                ..Default::default()
            }],
        }
    }

    fn apply_change(old: &[Entry], change: Option<BibliographyChange<'_>>) -> Vec<Entry> {
        let mut out = old.to_vec();
        if let Some(c) = change {
            out.splice(c.start..c.start + c.removed, c.inserted.iter().cloned());
        }
        out
    }

    fn join_with(entries: &[Entry], sep: &str) -> String {
        entries
            .iter()
            .map(|e| e.runs.iter().map(|r| r.t.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join(sep)
    }

    #[test]
    fn bibliography_change_handles_empty_duplicates_non_latin_and_numbered_styles() {
        assert_eq!(bibliography_change(&[], &[]), None);

        let ar = entry("AR", "ابن خلدون. المقدمة.");
        let jp = entry("JP", "村上春樹. 海辺のカフカ.");
        let ru = entry("RU", "Толстой. Война и мир.");

        // Insert in middle.
        let old = vec![ar.clone(), ru.clone()];
        let new = vec![ar.clone(), jp.clone(), ru.clone()];
        assert_eq!(
            bibliography_change(&old, &new),
            Some(BibliographyChange {
                start: 1,
                removed: 0,
                inserted: &new[1..2],
            })
        );
        assert_eq!(apply_change(&old, bibliography_change(&old, &new)), new);

        // Duplicate entries: delete one copy.
        let dup_old = vec![ar.clone(), ar.clone(), ar.clone()];
        let dup_new = vec![ar.clone(), ar.clone()];
        assert_eq!(
            bibliography_change(&dup_old, &dup_new),
            Some(BibliographyChange {
                start: 2,
                removed: 1,
                inserted: &[],
            })
        );

        // Numbered style: insert at index 1 renumbers everything after index 0 -> one range.
        let num_old: Vec<Entry> = (1..=5)
            .map(|i| entry(&format!("K{i}"), &format!("{i}. Author {i}.")))
            .collect();
        let mut num_new = vec![num_old[0].clone(), entry("KX", "2. Inserted.")];
        for i in 1..5 {
            num_new.push(entry(&format!("K{}", i + 1), &format!("{}. Author {}.", i + 2, i + 1)));
        }
        let change = bibliography_change(&num_old, &num_new).unwrap();
        assert_eq!(change.start, 1);
        assert_eq!(change.removed, 4);
        assert_eq!(change.inserted.len(), 5);
        assert_eq!(apply_change(&num_old, Some(change)), num_new);
    }

    #[test]
    fn property_bibliography_change_exact_and_none_iff_equal() {
        let pool = [
            entry("A", "Alpha (2001)."),
            entry("B", "Beta (2002)."),
            entry("C", "Gamma (2003)."),
            entry("D", "Дэлта (2004)."),
            entry("E", "中文标题 (2005)."),
            entry("F", "عربي (2006)."),
            entry("A", "Alpha (2001)."),
        ];
        let mut rng = Rng64(0xCAFE_BABE_1234_5678);

        for _ in 0..1_000 {
            let old_len = rng.gen_range(24);
            let old: Vec<Entry> = (0..old_len)
                .map(|_| pool[rng.gen_range(pool.len())].clone())
                .collect();
            let mut new = old.clone();
            let mut history = vec![new.clone()];
            for _ in 0..rng.gen_range(8) {
                match rng.gen_range(6) {
                    0 => {
                        let i = rng.gen_range(new.len() + 1);
                        new.insert(i, pool[rng.gen_range(pool.len())].clone());
                        history.push(new.clone());
                    }
                    1 if !new.is_empty() => {
                        let i = rng.gen_range(new.len());
                        new.remove(i);
                        history.push(new.clone());
                    }
                    2 if !new.is_empty() => {
                        let i = rng.gen_range(new.len());
                        new[i] = pool[rng.gen_range(pool.len())].clone();
                        history.push(new.clone());
                    }
                    3 if new.len() >= 2 => {
                        let from = rng.gen_range(new.len());
                        let to = rng.gen_range(new.len());
                        let item = new.remove(from);
                        new.insert(to, item);
                        history.push(new.clone());
                    }
                    4 if !new.is_empty() => {
                        let from = rng.gen_range(new.len());
                        let to = rng.gen_range(new.len() + 1);
                        let dup = new[from].clone();
                        new.insert(to, dup);
                        history.push(new.clone());
                    }
                    5 if history.len() > 1 => {
                        history.pop();
                        new = history.last().cloned().unwrap_or_default();
                    }
                    _ => {}
                }
            }

            let change = bibliography_change(&old, &new);
            assert_eq!(change.is_none(), old == new);
            if let Some(c) = change {
                assert!(c.start <= old.len() && c.start + c.removed <= old.len());
                assert!(c.removed > 0 || !c.inserted.is_empty());
            }
            assert_eq!(apply_change(&old, change), new);
        }
    }

    #[test]
    fn property_matches_text_accepts_line_endings_and_rejects_any_paragraph_change() {
        let pool = [
            "Smith (2020). Title.",
            "ابن خلدون (1377). المقدمة.",
            "村上春樹 (2002). 海辺のカフカ.",
            "Толстой (1869). Война и мир.",
            "Éditions café (2021). Résumé.",
            "A (2022).\r\nSecond line.",
        ];
        let mut rng = Rng64(0xDEAD_BEEF_9988_7766);

        assert!(matches_text(&[], ""));
        assert!(!matches_text(&[], "\r"));
        assert!(!matches_text(&[], "\n"));
        assert!(!matches_text(&[], "x"));

        for _ in 0..500 {
            let len = rng.gen_range(12) + 1;
            let entries: Vec<Entry> = (0..len)
                .map(|i| entry(&format!("K{i}"), pool[rng.gen_range(pool.len())]))
                .collect();

            // Exact match under LF, CRLF, and Word's CR paragraph marks.
            for sep in ["\n", "\r\n", "\r"] {
                let doc = join_with(&entries, sep);
                assert!(matches_text(&entries, &doc), "sep {sep:?} should match");
            }

            // Edited paragraph (append char, replace char, or add whitespace).
            let mut edited = entries.clone();
            let e_idx = rng.gen_range(edited.len());
            edited[e_idx].runs[0].t.push('x');
            assert!(!matches_text(&entries, &join_with(&edited, "\r")));

            // Added non-empty paragraph.
            let mut added = entries.clone();
            let ins_idx = rng.gen_range(added.len() + 1);
            added.insert(ins_idx, entry("EXTRA", "Extra (2025)."));
            assert!(!matches_text(&entries, &join_with(&added, "\r")));

            // Added blank paragraph (start, middle, or end).
            let mut blank = entries.clone();
            let b_idx = rng.gen_range(blank.len() + 1);
            blank.insert(b_idx, entry("BLANK", ""));
            assert!(!matches_text(&entries, &join_with(&blank, "\r")));

            // Removed paragraph.
            let mut removed = entries.clone();
            let r_idx = rng.gen_range(removed.len());
            removed.remove(r_idx);
            assert!(!matches_text(&entries, &join_with(&removed, "\r")));
        }
    }

    #[test]
    fn doc_copies_keeps_eight_lru_and_removes_on_drop() {
        let mut store = DocCopies::new();
        for i in 0..MAX_DOCS {
            store.insert(
                format!("d{i}"),
                DocCopy {
                    entries: vec![entry(&format!("K{i}"), "Text.")],
                    style_id: "apa".to_owned(),
                    locale: "en-US".to_owned(),
                },
            );
        }
        // Touch d0 so d1 becomes least recently used.
        assert!(store.get("d0").is_some());
        store.insert(
            "d8",
            DocCopy {
                entries: Vec::new(),
                style_id: "apa".to_owned(),
                locale: "en-US".to_owned(),
            },
        );
        assert!(store.get("d1").is_none());
        assert!(store.get("d0").is_some());
        assert!(store.get("d8").is_some());

        // Caller removes entry on failed write.
        store.remove("d0");
        assert!(store.get("d0").is_none());
    }
}

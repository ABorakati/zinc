//! Per-library limits shared by the extractor and the desktop settings.

use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};

#[derive(Clone, Copy, Debug)]
pub struct IndexingLimits {
    pub pdf_pages: usize,
    pub characters: usize,
}

impl Default for IndexingLimits {
    fn default() -> Self {
        Self {
            pdf_pages: 100,
            characters: 500_000,
        }
    }
}

pub fn read(db: &dyn SqlBackend) -> CoreResult<IndexingLimits> {
    let mut limits = IndexingLimits::default();
    for row in db.query_rows(
        "SELECT name, value FROM meta WHERE name IN ('fulltext_pdf_pages', 'fulltext_characters')",
        &[],
    )? {
        let Some(value) = row.get_str("value").and_then(|s| s.parse().ok()) else {
            continue;
        };
        match row.get_str("name") {
            Some("fulltext_pdf_pages") => limits.pdf_pages = value,
            Some("fulltext_characters") => limits.characters = value,
            _ => {}
        }
    }
    Ok(limits)
}

pub fn write(db: &dyn SqlBackend, limits: IndexingLimits) -> CoreResult<()> {
    db.execute(
        "INSERT INTO meta(name, value) VALUES ('fulltext_pdf_pages', ?), ('fulltext_characters', ?)
         ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[
            SqlValue::Text(limits.pdf_pages.to_string()),
            SqlValue::Text(limits.characters.to_string()),
        ],
    )?;
    Ok(())
}

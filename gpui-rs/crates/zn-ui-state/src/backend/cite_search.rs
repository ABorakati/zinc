//! Finds papers to cite in the whole library, whatever list the main window shows.
//!
//! A [`CiteSearch`] belongs to one window. It reads what can be searched when the window opens, on
//! another thread and newest papers first, so that the first ones can be found before the last
//! ones are read. It is given up with the window.

use std::collections::HashSet;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AppContext as _, AsyncApp, WeakEntity};
use gpui::{Context, Entity, Task};
use serde::Deserialize;
use serde_json::{Map, Value};
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_db::db::items::ItemSummary;
use zn_db::db::libraries::USER_LIBRARY;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::search::fold::fold_search_text;

use super::AppState;

/// Papers read at a time. The first ones are there within one frame.
const ROWS_AT_A_TIME: i64 = 1_000;

/// One paper or note that can be cited.
#[derive(Debug)]
struct Row {
    key: Box<str>,
    item_type: Box<str>,
    title: Box<str>,
    /// "Smith et al.", as the lists show it.
    creators: Box<str>,
    year: Option<i64>,
    publication: Option<Box<str>>,
    citation_key: Option<Box<str>>,
    date_added: Box<str>,
    library: i64,
    /// All that is searched, without accents and capitals: citation key, names of all creators,
    /// title, then the rest, one in each line.
    text: Box<str>,
    names_at: usize,
    title_at: usize,
    rest_at: usize,
}

/// A paper that was found.
#[derive(Debug, Clone)]
pub struct CiteMatch {
    pub item: ItemSummary,
    pub library_id: i64,
}

/// What to look for, and where.
#[derive(Debug, Default)]
pub struct CiteQuery<'a> {
    /// Words that must all occur.
    pub text: &'a str,
    /// Only this library.
    pub library: Option<i64>,
    /// Only these items.
    pub members: Option<&'a HashSet<String>>,
    /// Libraries that the document cites already, most cited first. Their papers come first.
    pub cited_libraries: &'a [i64],
    /// The library that is open. Its papers come before equally good ones of other libraries.
    pub open_library: i64,
    /// Papers that come first while nothing is typed.
    pub selected: &'a [String],
    /// Sort by title while nothing is typed, instead of the newest first.
    pub by_title: bool,
    pub limit: usize,
}

#[derive(Default)]
pub struct CiteSearch {
    rows: Vec<Row>,
    /// Goes up when a search can have another result.
    revision: u64,
    notes: bool,
    /// Every paper was read once.
    complete: bool,
    /// The revision of the list in the main window that `rows` follow.
    follows: Option<u64>,
    reading: Option<Task<()>>,
    /// Kept open to see whether another connection changed the library.
    #[cfg(not(target_arch = "wasm32"))]
    source: Option<(RusqliteBackend, Option<i64>)>,
}

impl CiteSearch {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether papers can be missing because they are not read yet.
    pub fn is_loading(&self) -> bool {
        !self.complete
    }

    /// Forget everything; [`Self::keep_ready`] reads it again.
    pub fn release(&mut self) {
        *self = Self {
            revision: self.revision.wrapping_add(1),
            ..Self::default()
        };
    }

    /// Read the library if that was not done yet, or again if it may have changed. `notes` is for
    /// the dialog that adds a note: it finds notes and no papers.
    pub fn keep_ready(&mut self, state: &Entity<AppState>, notes: bool, cx: &mut Context<Self>) {
        if self.notes != notes {
            self.release();
            self.notes = notes;
        }
        let st = state.read(cx);
        let list = st.list_rows_revision();
        if self.follows == Some(list) || self.reading.is_some() {
            return;
        }
        self.follows = Some(list);
        #[cfg(not(target_arch = "wasm32"))]
        if st.background_reads_ok() {
            let path = st.db_path.clone();
            let source = self.source.take();
            let again = self.complete;
            self.reading = Some(cx.spawn(async move |this, cx| {
                read_in_background(&this, path, source, again, notes, cx).await;
            }));
            return;
        }
        let mut rows = Vec::new();
        let mut below = None;
        while let Ok((mut some, next)) = read_rows(st.db(), notes, below) {
            rows.append(&mut some);
            below = next;
            if below.is_none() {
                break;
            }
        }
        self.rows = rows;
        self.complete = true;
        self.revision = self.revision.wrapping_add(1);
    }

    /// How many papers `library` has.
    pub fn count_in(&self, library: i64) -> usize {
        self.rows
            .iter()
            .filter(|row| row.library == library)
            .count()
    }

    /// The best matches, best first.
    pub fn find(&self, query: &CiteQuery) -> Vec<CiteMatch> {
        let typed = fold_search_text(query.text);
        let words: Vec<&str> = typed.split_whitespace().collect();
        // `rows` has the newest first. Among equals that order stays, so that papers do not change
        // places while the rest is still being read.
        let mut found: Vec<(Rank, usize)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| query.library.is_none_or(|library| row.library == library))
            .filter(|(_, row)| query.members.is_none_or(|members| members.contains(&*row.key)))
            .filter_map(|(at, row)| Some((row.rank(&words, query)?, at)))
            .collect();
        let order = |(a_rank, a): &(Rank, usize), (b_rank, b): &(Rank, usize)| {
            let (a_row, b_row) = (&self.rows[*a], &self.rows[*b]);
            a_rank
                .cmp(b_rank)
                .then_with(|| {
                    if query.by_title && words.is_empty() {
                        a_row.sort_title().cmp(b_row.sort_title())
                    } else {
                        b_row.date_added.cmp(&a_row.date_added)
                    }
                })
                .then(a.cmp(b))
        };
        if found.len() > query.limit {
            found.select_nth_unstable_by(query.limit, order);
            found.truncate(query.limit);
        }
        found.sort_unstable_by(order);
        found
            .into_iter()
            .map(|(_, at)| CiteMatch {
                item: self.rows[at].summary(),
                library_id: self.rows[at].library,
            })
            .collect()
    }
}

/// What decides the order, smallest first.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    /// Its place among the selected papers.
    selected: usize,
    cited_library: usize,
    words: u32,
    library: (u8, i64),
}

impl Row {
    /// `None` if a word of the search is nowhere in it.
    fn rank(&self, words: &[&str], query: &CiteQuery) -> Option<Rank> {
        let mut score = 0;
        for word in words {
            score += self.word_score(word)?;
        }
        let selected = if words.is_empty() {
            query.selected.iter().position(|key| **key == *self.key)
        } else {
            None
        };
        let cited = query
            .cited_libraries
            .iter()
            .position(|id| *id == self.library);
        let library = if self.library == query.open_library {
            0
        } else if self.library == USER_LIBRARY {
            1
        } else {
            2
        };
        Some(Rank {
            selected: selected.unwrap_or(usize::MAX),
            cited_library: cited.unwrap_or(usize::MAX),
            words: score,
            library: (library, self.library),
        })
    }

    /// How well `word` fits, 0 is best: the start of the citation key or of the first author, of
    /// another name, of a word of the title, or any other place.
    fn word_score(&self, word: &str) -> Option<u32> {
        let mut best = None;
        for (at, _) in self.text.match_indices(word) {
            let starts_word = self.text[..at]
                .chars()
                .next_back()
                .is_none_or(|before| !before.is_alphanumeric());
            let score = if at >= self.rest_at || !starts_word {
                3
            } else if at >= self.title_at {
                2
            } else if at > self.names_at {
                1
            } else {
                0
            };
            if best.is_none_or(|b| score < b) {
                best = Some(score);
            }
            if score == 0 {
                break;
            }
        }
        best
    }

    fn sort_title(&self) -> &str {
        &self.text[self.title_at..self.rest_at]
    }

    fn summary(&self) -> ItemSummary {
        ItemSummary {
            key: self.key.to_string(),
            item_type: self.item_type.to_string(),
            title: self.title.to_string(),
            creators_summary: self.creators.to_string(),
            year: self.year,
            publication: self.publication.as_deref().map(str::to_owned),
            date_added: self.date_added.to_string(),
            primary_attachment: None,
            attachment_count: 0,
            note_count: 0,
            fields: self.citation_key.as_deref().map(|key| {
                Map::from_iter([("citationKey".to_owned(), Value::String(key.to_owned()))])
            }),
            creators: None,
            tags: None,
        }
    }

    fn read(row: &SqlRow) -> Option<Self> {
        let text = |column: &str| row.get_str(column).unwrap_or_default().trim();
        let data: Searched = serde_json::from_str(text("data")).unwrap_or_default();
        let citation_key = [
            text("citekey"),
            data.citation_key.trim(),
            citation_key_in_extra(&data.extra).unwrap_or_default(),
        ]
        .into_iter()
        .find(|key| !key.is_empty());
        let (key, title, creators) = (text("key"), text("title"), text("creators_summary"));
        let year = row.get_i64("year");
        let publication = Some(text("publication")).filter(|name| !name.is_empty());

        let mut searched = fold_search_text(citation_key.unwrap_or_default()).into_owned();
        searched.push('\n');
        let names_at = searched.len();
        let mut names = String::new();
        for creator in &data.creators {
            for part in [&creator.last_name, &creator.first_name, &creator.name] {
                if !part.is_empty() {
                    names.push_str(part);
                    names.push(' ');
                }
            }
        }
        if names.is_empty() {
            names.push_str(creators);
        }
        searched.push_str(&fold_search_text(&names));
        searched.push('\n');
        let title_at = searched.len();
        searched.push_str(&fold_search_text(title));
        searched.push('\n');
        let rest_at = searched.len();
        let rest = format!(
            "{}\n{}\n{key}",
            year.map(|y| y.to_string()).unwrap_or_default(),
            publication.unwrap_or_default(),
        );
        searched.push_str(&fold_search_text(&rest));

        Some(Self {
            key: row.get_str("key")?.into(),
            item_type: text("item_type").into(),
            title: title.into(),
            creators: creators.into(),
            year,
            publication: publication.map(Into::into),
            citation_key: citation_key.map(Into::into),
            date_added: text("date_added").into(),
            library: row.get_i64("library_id").unwrap_or(USER_LIBRARY),
            text: searched.into(),
            names_at,
            title_at,
            rest_at,
        })
    }
}

/// The parts of an item's data that are searched and have no column of their own.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Searched {
    creators: Vec<Creator>,
    extra: String,
    #[serde(rename = "citationKey")]
    citation_key: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Creator {
    first_name: String,
    last_name: String,
    name: String,
}

fn citation_key_in_extra(extra: &str) -> Option<&str> {
    const LABEL: &str = "citation key:";
    extra.lines().find_map(|line| {
        let line = line.trim();
        let label = line.get(..LABEL.len())?;
        label
            .eq_ignore_ascii_case(LABEL)
            .then(|| line[LABEL.len()..].trim())
            .filter(|key| !key.is_empty())
    })
}

/// Papers saved before the one with the number `below`, newest first, and where to go on.
fn read_rows(
    db: &dyn SqlBackend,
    notes: bool,
    below: Option<i64>,
) -> CoreResult<(Vec<Row>, Option<i64>)> {
    let wanted = if notes {
        "i.item_type = 'note' AND (i.parent_key IS NULL OR p.deleted = 0)"
    } else {
        "i.parent_key IS NULL AND i.item_type NOT IN ('attachment', 'note', 'annotation')"
    };
    // A note below a paper is in the library of the paper.
    let sql = format!(
        "SELECT i.rowid AS number, i.key, i.item_type, i.title, i.creators_summary, i.year, \
         i.publication, i.date_added, coalesce(p.library_id, i.library_id) AS library_id, i.data, \
         k.key AS citekey \
         FROM items i LEFT JOIN items p ON p.key = i.parent_key \
         LEFT JOIN bbt_keys k ON k.item_key = i.key \
         WHERE i.rowid < ? AND i.deleted = 0 AND {wanted} ORDER BY i.rowid DESC LIMIT ?"
    );
    let found = db.query_rows(
        &sql,
        &[
            SqlValue::Integer(below.unwrap_or(i64::MAX)),
            SqlValue::Integer(ROWS_AT_A_TIME),
        ],
    )?;
    let next = (found.len() as i64 == ROWS_AT_A_TIME)
        .then(|| found.last().and_then(|row| row.get_i64("number")))
        .flatten();
    Ok((found.iter().filter_map(Row::read).collect(), next))
}

impl AppState {
    /// Read the library on another thread. A library that only this connection has is read at
    /// once, and the result is the error.
    pub fn read_in_background<T: Send + 'static>(
        &self,
        read: impl FnOnce(&dyn SqlBackend) -> T + Send + 'static,
        cx: &gpui::App,
    ) -> Result<Task<Option<T>>, T> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.background_reads_ok() {
            let path = self.db_path.clone();
            return Ok(cx.background_spawn(async move {
                let db = RusqliteBackend::open_readonly(&path).ok()?;
                Some(read(&db))
            }));
        }
        let _ = cx;
        Err(read(self.db()))
    }

    pub fn library_of_item(&self, key: &str) -> CoreResult<Option<i64>> {
        zn_db::db::libraries::library_of_item(self.db(), key)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn changes_seen(db: &dyn SqlBackend) -> Option<i64> {
    let rows = db.query_rows("PRAGMA data_version", &[]).ok()?;
    rows.first()?.get_i64("data_version")
}

/// `again`: what was read before stays until everything is read anew.
#[cfg(not(target_arch = "wasm32"))]
async fn read_in_background(
    this: &WeakEntity<CiteSearch>,
    path: String,
    source: Option<(RusqliteBackend, Option<i64>)>,
    again: bool,
    notes: bool,
    cx: &mut AsyncApp,
) {
    let opened = cx
        .background_spawn(async move {
            let (db, before) = match source {
                Some(source) => source,
                None => (RusqliteBackend::open_readonly(&path).ok()?, None),
            };
            let now = changes_seen(&db);
            Some((db, now, again && before.is_some() && before == now))
        })
        .await;
    let Some((mut db, version, unchanged)) = opened else {
        let _ = this.update(cx, |search, cx| search.was_read(None, cx));
        return;
    };
    let mut new_rows = Vec::new();
    let mut below = None;
    let mut failed = false;
    while !unchanged {
        let read = cx
            .background_spawn(async move {
                let read = read_rows(&db, notes, below);
                (db, read)
            })
            .await;
        db = read.0;
        let Ok((mut rows, next)) = read.1 else {
            failed = true;
            break;
        };
        if again {
            new_rows.append(&mut rows);
        } else {
            let shown = this.update(cx, |search, cx| {
                search.rows.append(&mut rows);
                search.revision = search.revision.wrapping_add(1);
                cx.notify();
            });
            if shown.is_err() {
                return;
            }
        }
        below = next;
        if below.is_none() {
            break;
        }
    }
    let _ = this.update(cx, |search, cx| {
        if again && !unchanged && !failed {
            search.rows = new_rows;
            search.revision = search.revision.wrapping_add(1);
        }
        search.was_read(Some((db, version)), cx);
    });
}

#[cfg(not(target_arch = "wasm32"))]
impl CiteSearch {
    fn was_read(&mut self, source: Option<(RusqliteBackend, Option<i64>)>, cx: &mut Context<Self>) {
        self.source = source;
        self.complete = true;
        self.reading = None;
        cx.notify();
    }
}

//! Field-by-field merge of an object changed on both sides, as Zotero's `_reconcileChanges` does it.

use std::collections::HashSet;

use serde_json::{Map, Value};
use zn_base::annotation::tag_name;
use zn_base::schema::convert_item_type;

use crate::websync::client::parse_iso_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeKind {
    Item,
    Collection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Local,
    Remote,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Merge {
    /// Both sides' changes; a field in conflict has the value of `prefer`.
    pub merged: Map<String, Value>,
    /// Like `merged`, with the local value of every field in conflict.
    pub local: Map<String, Value>,
    /// Like `merged`, with the remote value of every field in conflict.
    pub remote: Map<String, Value>,
    /// Fields that both sides changed differently, sorted.
    pub conflicts: Vec<String>,
    /// `merged` differs from `remote` input: there is something left to send.
    pub local_changed: bool,
}

/// Bookkeeping fields: never compared.
const IGNORED: [&str; 7] = [
    "key",
    "version",
    "dateModified",
    "mtime",
    "md5",
    "synced",
    // Each computer has its own. A moved linked file is sent apart from this.
    "path",
];

/// Which file belongs to an attachment. With WebDAV, zotero.org learns this from us.
const FILE_FIELDS: [&str; 2] = ["mtime", "md5"];

/// `base` is the last synced version, `None` when it is not known.
pub fn reconcile(
    kind: MergeKind,
    base: Option<&Map<String, Value>>,
    local: &Map<String, Value>,
    remote: &Map<String, Value>,
    prefer: Side,
) -> Merge {
    let type_of = |m: &Map<String, Value>| m.get("itemType").and_then(Value::as_str).map(str::to_owned);
    let (Some(ours), Some(theirs)) = (type_of(local), type_of(remote)) else {
        return merge_fields(kind, base, local, remote, prefer);
    };
    if ours == theirs {
        return merge_fields(kind, base, local, remote, prefer);
    }
    // One side made it another type of item, which has other fields: zotero.org refuses a book with an
    // issue number. So all versions become that type first, as when a person changes the type.
    let old = base.and_then(type_of);
    let both = old.as_ref().is_none_or(|old| *old != ours && *old != theirs);
    let remote_type = if both { prefer == Side::Remote } else { old.as_ref() == Some(&ours) };
    let wanted = if remote_type { theirs } else { ours };
    let as_wanted = |m: &Map<String, Value>| convert_item_type(m, &wanted).map_or_else(|_| m.clone(), |c| c.0);
    let mut merge = merge_fields(kind, base.map(as_wanted).as_ref(), &as_wanted(local), &as_wanted(remote), prefer);
    merge.local_changed = !same_version(&merge.merged, remote);
    if both {
        merge.conflicts.push("itemType".to_owned());
        merge.conflicts.sort_unstable();
        merge.local = local.clone();
        merge.remote = remote.clone();
    }
    merge
}

fn merge_fields(
    kind: MergeKind,
    base: Option<&Map<String, Value>>,
    local: &Map<String, Value>,
    remote: &Map<String, Value>,
    prefer: Side,
) -> Merge {
    let remote_wins = kind == MergeKind::Collection
        || (get(local, "deleted").is_some() && get(remote, "deleted").is_some());
    let mut merged = Map::new();
    let mut clashes: Vec<(&str, Option<&Value>, Option<&Value>)> = Vec::new();

    for field in fields(local, remote) {
        let ours = get(local, field);
        let theirs = get(remote, field);
        let old = base.map(|base| get(base, field));
        if field == "dateAdded" {
            // A plugin can set it. Nobody is asked about it: the newer change wins, and without a
            // change made here, the merge takes the other side's date.
            let unchanged = |side| old.flatten().is_none() || same(field, old.flatten(), side);
            let keep = !unchanged(ours) && (unchanged(theirs) || prefer == Side::Local);
            put(&mut merged, field, if keep { ours } else { theirs.or(ours) });
            continue;
        }
        let value = if same(field, ours, theirs) {
            theirs
        } else if old.is_some_and(|old| same(field, old, ours)) {
            theirs
        } else if old.is_some_and(|old| same(field, old, theirs)) {
            ours
        } else if is_set(field) {
            if let Some(value) = combine(field, old.flatten(), ours, theirs) {
                merged.insert(field.to_owned(), value);
                continue;
            }
            None
        } else if base.is_none() && field == "note" && same_text(ours, theirs) {
            theirs
        } else if remote_wins {
            theirs
        } else if field == "lastRead" {
            let number = |v: Option<&Value>| v.and_then(Value::as_f64).unwrap_or(0.0);
            if number(ours) > number(theirs) {
                ours
            } else {
                theirs
            }
        } else {
            clashes.push((field, ours, theirs));
            match prefer {
                Side::Local => ours,
                Side::Remote => theirs,
            }
        };
        put(&mut merged, field, value);
    }

    // A list that ended up empty is still sent as a list.
    for field in ["tags", "collections"] {
        if (local.contains_key(field) || remote.contains_key(field)) && !merged.contains_key(field)
        {
            merged.insert(field.to_owned(), Value::Array(Vec::new()));
        }
    }

    let mut ours = merged.clone();
    let mut theirs = merged.clone();
    for &(field, local_value, remote_value) in &clashes {
        put(&mut ours, field, local_value);
        put(&mut theirs, field, remote_value);
    }
    // A child item is in no collection.
    for map in [&mut merged, &mut ours, &mut theirs] {
        if map.contains_key("parentItem") {
            map.remove("collections");
        }
    }

    let modified = |side: Side| {
        let (first, second) = match side {
            Side::Local => (local, remote),
            Side::Remote => (remote, local),
        };
        first.get("dateModified").or(second.get("dateModified"))
    };
    for field in IGNORED {
        let new_file_here = FILE_FIELDS.contains(&field)
            && base.is_some_and(|b| {
                b.get(field) == remote.get(field) && b.get(field) != local.get(field)
            });
        let value = if new_file_here {
            local.get(field)
        } else {
            remote.get(field).or(local.get(field))
        };
        if let Some(value) = value {
            for map in [&mut merged, &mut ours, &mut theirs] {
                map.insert(field.to_owned(), value.clone());
            }
        }
    }
    let local_changed = !same_version(&merged, remote);
    let newer = if !clashes.is_empty() {
        prefer
    } else if local_changed && date_modified(local) > date_modified(remote) {
        Side::Local
    } else {
        Side::Remote
    };
    for (map, side) in [
        (&mut merged, newer),
        (&mut ours, Side::Local),
        (&mut theirs, Side::Remote),
    ] {
        put(map, "dateModified", modified(side));
    }

    let mut conflicts: Vec<String> = clashes.iter().map(|c| c.0.to_owned()).collect();
    conflicts.sort_unstable();
    Merge {
        merged,
        local: ours,
        remote: theirs,
        conflicts,
        local_changed,
    }
}

/// Whether two versions differ in bookkeeping only.
pub fn same_version(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    FILE_FIELDS.iter().all(|f| a.get(*f) == b.get(*f))
        && fields(a, b).all(|f| same(f, get(a, f), get(b, f)))
}

/// The fields of `local` that differ from `base`, as zotero.org's write API needs them:
/// a field that is gone is sent as "" (`false` for flags and parents,
/// an empty list or object for `creators`, `tags`, `collections`, `relations`; `collections`
/// is left out when the item became a child).
/// Always keeps `key`, `version` and `dateModified` of `local` when present.
pub fn patch(base: &Map<String, Value>, local: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for field in ["key", "version", "dateModified"] {
        put(&mut out, field, local.get(field));
    }
    for field in fields(local, base) {
        let new = get(local, field);
        if same(field, get(base, field), new) {
            continue;
        }
        let value = match new {
            Some(value) => value.clone(),
            None => match field {
                "collections" if get(local, "parentItem").is_some() => continue,
                "deleted" | "parentItem" | "inPublications" | "parentCollection" => {
                    Value::Bool(false)
                }
                "creators" | "tags" | "collections" => Value::Array(Vec::new()),
                "relations" => Value::Object(Map::new()),
                _ => Value::String(String::new()),
            },
        };
        out.insert(field.to_owned(), value);
    }
    for field in FILE_FIELDS {
        if let Some(value) = local.get(field).filter(|v| base.get(field) != Some(*v)) {
            out.insert(field.to_owned(), value.clone());
        }
    }
    out
}

/// Every compared field of either map, once.
fn fields<'a>(
    a: &'a Map<String, Value>,
    b: &'a Map<String, Value>,
) -> impl Iterator<Item = &'a str> {
    a.keys()
        .chain(b.keys().filter(move |k| !a.contains_key(*k)))
        .map(String::as_str)
        .filter(move |k| !IGNORED.contains(k) && !(*k == "filename" && (is_link(a) || is_link(b))))
}

/// zotero.org has no file name for these, and Zotero on this computer does.
fn is_link(map: &Map<String, Value>) -> bool {
    map.get("linkMode").and_then(Value::as_str) == Some("linked_file")
}

fn date_modified(map: &Map<String, Value>) -> Option<&str> {
    map.get("dateModified").and_then(Value::as_str)
}

fn is_flag(field: &str) -> bool {
    matches!(field, "deleted" | "inPublications")
}

/// Fields that are sent whole, although each of their members is a change of its own.
pub(crate) const SETS: [&str; 3] = ["collections", "tags", "relations"];

fn is_set(field: &str) -> bool {
    SETS.contains(&field)
}

/// The value of `field`, unless it means "no value".
fn get<'a>(map: &'a Map<String, Value>, field: &str) -> Option<&'a Value> {
    map.get(field).filter(|value| match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty() && !(field == "note" && bare_note(s).is_empty()),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => !(is_flag(field) && n.as_f64() == Some(0.0)),
    })
}

fn put(map: &mut Map<String, Value>, field: &str, value: Option<&Value>) {
    match value {
        Some(value) => {
            map.insert(field.to_owned(), value.clone());
        }
        None => {
            map.remove(field);
        }
    }
}

fn same(field: &str, a: Option<&Value>, b: Option<&Value>) -> bool {
    if a == b {
        return true;
    }
    if is_set(field) {
        return keys(field, a) == keys(field, b);
    }
    if field == "dateAdded" {
        // Zinc notes the milliseconds, Zotero does not. A missing or unreadable date is no change.
        let second = |v: Option<&Value>| Some(parse_iso_ms(v?.as_str()?)?.div_euclid(1000));
        return second(a).zip(second(b)).is_none_or(|(a, b)| a == b);
    }
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    match (field, a, b) {
        // 1 and true
        _ if is_flag(field) => true,
        ("creators", Value::Array(a), Value::Array(b)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| {
                    ["creatorType", "firstName", "lastName", "name"]
                        .iter()
                        .all(|part| text(a, part) == text(b, part))
                })
        }
        // "2020-11-08 11:39:22" in Zotero's database is "2020-11-08T11:39:22Z" on the server.
        ("accessDate", Value::String(a), Value::String(b)) => {
            let at = parse_iso_ms(a);
            at.is_some() && at == parse_iso_ms(b)
        }
        // The server and the editor write an empty paragraph differently.
        ("note", Value::String(a), Value::String(b)) => {
            let unify = |s: &str| bare_note(s).replace("<p>&nbsp;</p>", "<p>\u{a0}</p>");
            unify(a) == unify(b)
        }
        // Zotero turns the line breaks of a one-line field into spaces.
        (_, Value::String(a), Value::String(b)) if !matches!(field, "extra" | "abstractNote") => {
            a.replace('\n', " ") == b.replace('\n', " ")
        }
        _ => false,
    }
}

/// The note without the element that Zotero's database wraps every note in, which zotero.org and
/// Zotero itself leave out.
pub(crate) fn bare_note(note: &str) -> &str {
    note.strip_prefix(r#"<div class="zotero-note znv1">"#)
        .and_then(|rest| rest.strip_suffix("</div>"))
        .unwrap_or(note)
}

fn text<'a>(object: &'a Value, key: &str) -> &'a str {
    object.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Identity of a set element: (collection key | tag | predicate, related URI, tag type).
type Member<'a> = (&'a str, &'a str, i64);

fn members<'a>(
    field: &str,
    value: Option<&'a Value>,
) -> Box<dyn Iterator<Item = (Member<'a>, &'a Value)> + 'a> {
    match (field, value) {
        ("collections", Some(Value::Array(list))) => {
            Box::new(list.iter().filter_map(|v| Some(((v.as_str()?, "", 0), v))))
        }
        ("tags", Some(Value::Array(list))) => Box::new(list.iter().filter_map(|v| {
            let kind = v.get("type").and_then(Value::as_i64).unwrap_or(0);
            Some(((tag_name(v)?, "", kind), v))
        })),
        ("relations", Some(Value::Object(map))) => Box::new(map.iter().flat_map(|(pred, v)| {
            let values = v.as_array().map_or(std::slice::from_ref(v), Vec::as_slice);
            values.iter().filter_map(move |v| {
                let uri = v.as_str().filter(|s| !s.is_empty())?;
                Some(((pred.as_str(), uri, 0), v))
            })
        })),
        _ => Box::new(std::iter::empty()),
    }
}

fn keys<'a>(field: &str, value: Option<&'a Value>) -> HashSet<Member<'a>> {
    members(field, value).map(|m| m.0).collect()
}

/// The set `field` to send when the other side has `there`, and `base` became `ours` here.
pub(crate) fn set_to_send(
    field: &str,
    base: Option<&Value>,
    ours: Option<&Value>,
    there: Option<&Value>,
) -> Value {
    combine(field, base, ours, there).unwrap_or_else(|| match field {
        "relations" => Value::Object(Map::new()),
        _ => Value::Array(Vec::new()),
    })
}

/// Additions and removals of both sides; `None` when nothing is left.
fn combine(
    field: &str,
    base: Option<&Value>,
    local: Option<&Value>,
    remote: Option<&Value>,
) -> Option<Value> {
    let old = keys(field, base);
    let ours = keys(field, local);
    let theirs = keys(field, remote);
    let mut seen = HashSet::new();
    let mut kept: Vec<(Member, &Value)> = members(field, remote)
        .filter(|(m, _)| ours.contains(m) || !old.contains(m))
        .chain(members(field, local).filter(|(m, _)| !theirs.contains(m) && !old.contains(m)))
        .filter(|(m, _)| seen.insert(*m))
        .collect();

    if field == "tags" {
        // Added with both types: the manual tag (type 0) wins.
        let manual: HashSet<&str> = kept
            .iter()
            .filter(|(m, _)| m.2 == 0)
            .map(|(m, _)| m.0)
            .collect();
        kept.retain(|(m, _)| m.2 == 0 || !manual.contains(m.0));
    }
    set_of(field, kept)
}

/// The value of a set field with these members; `None` without any.
fn set_of(field: &str, kept: Vec<(Member, &Value)>) -> Option<Value> {
    if kept.is_empty() {
        return None;
    }
    if field != "relations" {
        return Some(Value::Array(
            kept.into_iter().map(|m| m.1.clone()).collect(),
        ));
    }
    let mut relations = Map::new();
    for ((predicate, _, _), uri) in kept {
        match relations.get_mut(predicate) {
            None => {
                relations.insert(predicate.to_owned(), uri.clone());
            }
            Some(Value::Array(list)) => list.push(uri.clone()),
            Some(one) => *one = Value::Array(vec![one.take(), uri.clone()]),
        }
    }
    Some(Value::Object(relations))
}

/// The version that `theirs` was made from: `base`, with what arrived of the versions `sent` since.
///
/// Zinc does not always hear whether a version arrived. Where it differs from the one before, the
/// other side shows which of the two it had.
pub(crate) fn base_after(base: Option<Map<String, Value>>, sent: &[Map<String, Value>], theirs: &Map<String, Value>) -> Option<Map<String, Value>> {
    let mut sent = sent.iter();
    // A new object that the other side has can only be from a version that was sent.
    let mut base = match base {
        Some(base) => base,
        None => sent.next()?.clone(),
    };
    for sent in sent {
        let mut next = base.clone();
        for field in fields(sent, &base).filter(|f| !same(f, get(&base, f), get(sent, f))) {
            let now = get(theirs, field);
            if is_set(field) {
                let value = majority(field, [get(&base, field), get(sent, field), now]);
                put(&mut next, field, value.as_ref());
            } else if same(field, get(sent, field), now) {
                put(&mut next, field, now);
            }
        }
        base = next;
    }
    Some(base)
}

/// The members that at least two of the three sets have.
fn majority(field: &str, sets: [Option<&Value>; 3]) -> Option<Value> {
    let of = sets.map(|set| keys(field, set));
    let mut seen = HashSet::new();
    let kept = sets
        .iter()
        .flat_map(|set| members(field, *set))
        .filter(|(m, _)| of.iter().filter(|set| set.contains(m)).count() > 1 && seen.insert(*m))
        .collect();
    set_of(field, kept)
}

/// Whether two notes read the same once markup and spacing are gone.
fn same_text(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a.and_then(Value::as_str), b.and_then(Value::as_str)) {
        (Some(a), Some(b)) => plain_text(a) == plain_text(b),
        _ => false,
    }
}

fn plain_text(html: &str) -> String {
    const ENTITIES: [(&str, char); 6] = [
        ("&nbsp;", ' '),
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
        ("&#39;", '\''),
    ];
    let mut decoded = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(c) = rest.chars().next() {
        // "a < b" is text, not a tag.
        let opens_tag = c == '<'
            && rest[1..].starts_with(|n: char| n.is_ascii_alphabetic() || n == '/' || n == '!');
        if let Some(end) = opens_tag.then(|| rest.find('>')).flatten() {
            rest = &rest[end + 1..];
        } else if let Some(&(name, to)) = ENTITIES.iter().find(|e| rest.starts_with(e.0)) {
            decoded.push(to);
            rest = &rest[name.len()..];
        } else {
            decoded.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn run(base: Option<Value>, local: Value, remote: Value, prefer: Side) -> Merge {
        let base = base.map(map);
        reconcile(
            MergeKind::Item,
            base.as_ref(),
            &map(local),
            &map(remote),
            prefer,
        )
    }

    /// zotero.org refuses a field that the type of the item does not have.
    #[test]
    fn a_changed_type_and_a_changed_field_fit_together() {
        let article = json!({ "itemType": "journalArticle", "title": "T", "issue": "1", "publicationTitle": "Nature" });
        let edited = json!({ "itemType": "journalArticle", "title": "New", "issue": "2", "publicationTitle": "Nature" });
        let book = json!({ "itemType": "book", "title": "T", "publisher": "P" });
        for (local, remote, unsent) in [(&edited, &book, true), (&book, &edited, true), (&article, &book, false)] {
            let got = run(Some(article.clone()), local.clone(), remote.clone(), Side::Remote);
            assert_eq!(got.conflicts, Vec::<String>::new());
            let title = if unsent { "New" } else { "T" };
            assert_eq!(Value::Object(got.merged), json!({ "itemType": "book", "title": title, "publisher": "P" }));
            assert_eq!(got.local_changed, unsent);
        }
        let report = json!({ "itemType": "report", "title": "T" });
        let got = run(Some(article), book.clone(), report.clone(), Side::Local);
        assert_eq!(got.conflicts, ["itemType"]);
        assert_eq!((Value::Object(got.local), Value::Object(got.remote)), (book, report));
    }

    /// (base, local, remote, merged) for merges that need no question.
    fn assert_clean(cases: &[(Value, Value, Value, Value)]) {
        for (base, local, remote, merged) in cases {
            let got = run(
                Some(base.clone()),
                local.clone(),
                remote.clone(),
                Side::Remote,
            );
            assert_eq!(got.conflicts, Vec::<String>::new(), "{local} / {remote}");
            assert_eq!(Value::Object(got.merged), *merged, "{local} / {remote}");
        }
    }

    #[test]
    fn changes_to_different_fields_are_both_kept() {
        let got = run(
            Some(json!({"title": "A", "date": "1", "version": 1})),
            json!({"title": "B", "date": "1", "version": 1, "dateModified": "2026-02"}),
            json!({"title": "A", "date": "2", "version": 5, "dateModified": "2026-01"}),
            Side::Remote,
        );
        assert_eq!(
            Value::Object(got.merged),
            json!({"title": "B", "date": "2", "version": 5, "dateModified": "2026-02"})
        );
        assert!(got.conflicts.is_empty() && got.local_changed);
    }

    #[test]
    fn same_field_changed_differently_asks_and_prefer_picks() {
        for (prefer, title, date) in [
            (Side::Local, "L", "2026-01"),
            (Side::Remote, "R", "2026-02"),
        ] {
            let got = run(
                Some(json!({"title": "A", "pages": "1"})),
                json!({"title": "L", "pages": "1", "dateModified": "2026-01"}),
                json!({"title": "R", "pages": "2", "dateModified": "2026-02"}),
                prefer,
            );
            assert_eq!(got.conflicts, ["title"]);
            assert_eq!(got.merged["title"], title);
            assert_eq!(got.merged["dateModified"], date);
            assert_eq!(got.local["title"], "L");
            assert_eq!(got.remote["title"], "R");
            assert_eq!(got.local["pages"], "2");
        }
    }

    #[test]
    fn collections_tags_and_relations_combine_additions_and_removals() {
        assert_clean(&[
            (
                json!({"title": "A", "collections": []}),
                json!({"title": "B", "collections": []}),
                json!({"title": "A", "collections": ["X"]}),
                json!({"title": "B", "collections": ["X"]}),
            ),
            (
                json!({"collections": ["A", "B", "C"]}),
                json!({"collections": ["B", "C", "L"]}),
                json!({"collections": ["A", "C", "R"]}),
                json!({"collections": ["C", "R", "L"]}),
            ),
            (
                json!({"collections": ["A", "B"]}),
                json!({"collections": ["B"]}),
                json!({"collections": ["A"]}),
                json!({"collections": []}),
            ),
            (
                json!({"tags": [{"tag": "old"}, {"tag": "stay", "type": 0}]}),
                json!({"tags": [{"tag": "stay"}, {"tag": "mine"}]}),
                json!({"tags": [{"tag": "old"}, {"tag": "stay"}, {"tag": "theirs", "type": 1}]}),
                json!({"tags": [{"tag": "stay"}, {"tag": "theirs", "type": 1}, {"tag": "mine"}]}),
            ),
            (
                json!({"relations": {"dc:relation": "a"}}),
                json!({"relations": {"dc:relation": ["a", "b"]}}),
                json!({"relations": {"owl:sameAs": "c"}}),
                json!({"relations": {"dc:relation": "b", "owl:sameAs": "c"}}),
            ),
        ]);
    }

    #[test]
    fn a_tag_added_by_hand_and_automatically_stays_manual() {
        let manual = json!({"tags": [{"tag": "x"}]});
        let auto = json!({"tags": [{"tag": "x", "type": 1}]});
        for (local, remote) in [(&manual, &auto), (&auto, &manual)] {
            for base in [Some(json!({"tags": []})), None] {
                let got = run(base, local.clone(), remote.clone(), Side::Remote);
                assert_eq!(Value::Object(got.merged), manual);
                assert!(got.conflicts.is_empty());
            }
        }
    }

    #[test]
    fn moving_under_a_parent_drops_collections_added_elsewhere() {
        assert_clean(&[(
            json!({"collections": ["A"]}),
            json!({"parentItem": "P"}),
            json!({"collections": ["A", "B"]}),
            json!({"parentItem": "P"}),
        )]);
    }

    #[test]
    fn trashing_merges_with_edits_and_both_trashed_takes_remote() {
        assert_clean(&[
            (
                json!({"title": "A"}),
                json!({"title": "B"}),
                json!({"title": "A", "deleted": 1}),
                json!({"title": "B", "deleted": 1}),
            ),
            (
                json!({"title": "A"}),
                json!({"title": "L", "deleted": true}),
                json!({"title": "R", "deleted": 1}),
                json!({"title": "R", "deleted": 1}),
            ),
            (
                json!({"title": "A", "deleted": true}),
                json!({"title": "A", "deleted": 0}),
                json!({"title": "R", "deleted": true}),
                json!({"title": "R"}),
            ),
        ]);
    }

    #[test]
    fn a_cleared_field_stays_cleared() {
        assert_clean(&[
            (
                json!({"title": "A", "pages": "1"}),
                json!({"title": "A", "pages": ""}),
                json!({"title": "B", "pages": "1"}),
                json!({"title": "B"}),
            ),
            (
                json!({"title": "A", "creators": [{"creatorType": "author", "name": "N"}]}),
                json!({"title": "A", "creators": [{"creatorType": "author", "name": "N", "firstName": ""}]}),
                json!({"title": "A"}),
                json!({"title": "A"}),
            ),
        ]);
    }

    #[test]
    fn without_a_base_every_difference_asks_but_lists_unite() {
        let got = run(
            None,
            json!({"title": "L", "pages": "1", "collections": ["A"], "lastRead": 9,
                   "note": "<p>a &amp;  b</p>"}),
            json!({"title": "R", "collections": ["B"], "lastRead": 3, "note": "<div>a &amp; b</div>"}),
            Side::Local,
        );
        assert_eq!(got.conflicts, ["pages", "title"]);
        assert_eq!(got.merged["collections"], json!(["B", "A"]));
        assert_eq!(got.merged["lastRead"], 9);
        assert_eq!(got.merged["note"], "<div>a &amp; b</div>");
        assert!(!got.remote.contains_key("pages"));
    }

    #[test]
    fn identical_content_leaves_nothing_to_send() {
        let got = run(
            None,
            json!({"tags": [{"tag": "a", "type": 0}, {"tag": "b"}], "deleted": false, "dateModified": "2"}),
            json!({"tags": [{"tag": "b"}, {"tag": "a"}], "dateModified": "1"}),
            Side::Local,
        );
        assert!(got.conflicts.is_empty() && !got.local_changed);
        assert_eq!(got.merged["dateModified"], "1");
    }

    #[test]
    fn a_new_file_here_is_announced_and_one_from_the_server_is_taken() {
        let base = json!({"title": "A", "md5": "old", "mtime": 1});
        let edited = json!({"title": "B", "md5": "old", "mtime": 1});
        let replaced = json!({"title": "A", "md5": "new", "mtime": 2});
        let both = json!({"title": "B", "md5": "new", "mtime": 2});
        for (local, remote, unsent) in [(&edited, &replaced, "title"), (&replaced, &edited, "md5")]
        {
            let got = run(
                Some(base.clone()),
                local.clone(),
                remote.clone(),
                Side::Remote,
            );
            assert!(got.local_changed && got.conflicts.is_empty());
            assert_eq!(Value::Object(got.merged.clone()), both);
            assert!(patch(&map(remote.clone()), &got.merged).contains_key(unsent));
        }
    }

    #[test]
    fn collections_of_the_library_never_ask() {
        let got = reconcile(
            MergeKind::Collection,
            Some(&map(
                json!({"name": "A", "parentCollection": false, "relations": {}}),
            )),
            &map(json!({"name": "L", "parentCollection": "P"})),
            &map(json!({"name": "R", "parentCollection": false})),
            Side::Local,
        );
        assert!(got.conflicts.is_empty() && got.local_changed);
        assert_eq!(
            Value::Object(got.merged),
            json!({"name": "R", "parentCollection": "P"})
        );
    }

    #[test]
    fn a_date_added_that_was_changed_on_one_side_is_kept() {
        let with = |added: &str| map(json!({ "title": "A", "dateAdded": added }));
        let (old, new, other) = ("2026-01-01T10:00:00Z", "2026-01-01T10:00:07Z", "2026-01-01T10:00:09Z");
        let base = with(old);
        let merge = |local: &str, remote: &str, prefer| {
            let got = reconcile(MergeKind::Item, Some(&base), &with(local), &with(remote), prefer);
            assert!(got.conflicts.is_empty());
            (got.merged["dateAdded"].as_str().unwrap().to_owned(), got.local_changed)
        };
        assert_eq!(merge(new, old, Side::Remote), (new.to_owned(), true));
        assert_eq!(merge(old, new, Side::Local), (new.to_owned(), false));
        // Changed on both sides: the newer change.
        assert_eq!(merge(new, other, Side::Local), (new.to_owned(), true));
        assert_eq!(merge(new, other, Side::Remote), (other.to_owned(), false));
        // Only the milliseconds, which Zotero does not have.
        assert_eq!(merge("2026-01-01T10:00:00.123Z", old, Side::Local), (old.to_owned(), false));

        // Without a version that both had, the merge takes the other side's date.
        let got = reconcile(MergeKind::Item, None, &with(new), &with(old), Side::Local);
        assert!(got.merged["dateAdded"] == old && got.conflicts.is_empty() && !got.local_changed);
        // A side that names no date has not removed it.
        let bare = map(json!({ "title": "A" }));
        let got = reconcile(MergeKind::Item, Some(&base), &base, &bare, Side::Remote);
        assert!(got.merged["dateAdded"] == old && !got.local_changed);

        assert_eq!(patch(&base, &with(new))["dateAdded"], new);
        assert!(!patch(&base, &with("2026-01-01T10:00:00.123Z")).contains_key("dateAdded"));
        assert!(!patch(&base, &bare).contains_key("dateAdded"));

        // A future date arriving by sync is kept untouched.
        let future = "2099-01-01T00:00:00Z";
        assert_eq!(merge(old, future, Side::Local), (future.to_owned(), false));
    }

    #[test]
    fn patch_sends_changes_and_blanks_that_rebuild_the_local_version() {
        let base = map(json!({
            "key": "K", "version": 1, "title": "A", "pages": "1", "date": "2000",
            "deleted": true, "collections": ["C"], "tags": [{"tag": "t"}],
            "creators": [{"creatorType": "author", "name": "N"}]
        }));
        let local = map(json!({
            "key": "K", "version": 2, "dateModified": "d", "title": "B", "date": "2000",
            "parentItem": "P"
        }));
        let sent = patch(&base, &local);
        assert_eq!(
            Value::Object(sent.clone()),
            json!({"key": "K", "version": 2, "dateModified": "d", "title": "B", "pages": "",
                   "deleted": false, "parentItem": "P", "tags": [], "creators": []})
        );

        let mut applied = base;
        applied.extend(sent);
        for field in fields(&applied, &local) {
            if field != "collections" {
                assert!(
                    same(field, get(&applied, field), get(&local, field)),
                    "{field}"
                );
            }
        }
    }
}

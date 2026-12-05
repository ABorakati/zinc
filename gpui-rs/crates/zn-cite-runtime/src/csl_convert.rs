//! Zotero Web API item JSON -> CSL-JSON conversion and BBT normalization helpers.

use serde_json::{json, Map, Value};

/// Map a Zotero `itemType` string to its CSL 1.0.2 `type`.
pub fn zotero_type_to_csl(item_type: &str) -> &'static str {
    match item_type {
        "artwork" => "graphic",
        "attachment" | "document" | "note" => "document",
        "audioRecording" => "song",
        "bill" => "bill",
        "blogPost" => "post-weblog",
        "book" => "book",
        "bookSection" => "chapter",
        "case" => "legal_case",
        "computerProgram" => "software",
        "conferencePaper" => "paper-conference",
        "dataset" => "dataset",
        "dictionaryEntry" => "entry-dictionary",
        "email" | "instantMessage" | "letter" => "personal_communication",
        "encyclopediaArticle" => "entry-encyclopedia",
        "film" | "videoRecording" => "motion_picture",
        "forumPost" => "post",
        "hearing" => "hearing",
        "interview" => "interview",
        "journalArticle" => "article-journal",
        "magazineArticle" => "article-magazine",
        "manuscript" => "manuscript",
        "map" => "map",
        "newspaperArticle" => "article-newspaper",
        "patent" => "patent",
        "podcast" | "radioBroadcast" | "tvBroadcast" => "broadcast",
        "preprint" => "article",
        "presentation" => "speech",
        "report" => "report",
        "standard" => "standard",
        "statute" => "legislation",
        "thesis" => "thesis",
        "webpage" => "webpage",
        _ => "document",
    }
}

/// Map a Zotero `creatorType` to its CSL name variable.
fn creator_type_to_csl(item_type: &str, creator_type: &str) -> Option<&'static str> {
    let mapped = match creator_type {
        "author" | "artist" | "cartographer" | "inventor" | "performer" | "podcaster"
        | "presenter" | "programmer" | "sponsor" => "author",
        "editor" => "editor",
        "translator" => "translator",
        "contributor" => "contributor",
        "director" => "director",
        "composer" => "composer",
        "interviewer" => "interviewer",
        "interviewee" => "author",
        "recipient" => "recipient",
        "reviewedAuthor" => "reviewed-author",
        "seriesEditor" => "collection-editor",
        "bookAuthor" => "container-author",
        "scriptwriter" => "script-writer",
        "producer" => "producer",
        "guest" => "guest",
        "host" => "host",
        "illustrator" => "illustrator",
        "commenter" | "cosponsor" | "counsel" | "wordsBy" | "castMember" => "contributor",
        _ => {
            // Fall back to `author` for primary creator types of specific item types.
            return match (item_type, creator_type) {
                (_, "") => Some("author"),
                _ => None,
            };
        }
    };
    Some(mapped)
}

fn is_valid_csl_type(ty: &str) -> bool {
    matches!(
        ty,
        "article"
            | "article-journal"
            | "article-magazine"
            | "article-newspaper"
            | "bill"
            | "book"
            | "broadcast"
            | "chapter"
            | "dataset"
            | "document"
            | "entry"
            | "entry-dictionary"
            | "entry-encyclopedia"
            | "figure"
            | "graphic"
            | "hearing"
            | "interview"
            | "legal_case"
            | "legislation"
            | "manuscript"
            | "map"
            | "motion_picture"
            | "musical_score"
            | "pamphlet"
            | "paper-conference"
            | "patent"
            | "personal_communication"
            | "post"
            | "post-weblog"
            | "report"
            | "review"
            | "review-book"
            | "software"
            | "song"
            | "speech"
            | "standard"
            | "thesis"
            | "treaty"
            | "webpage"
    )
}

fn str_val(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn first_str(obj: &Map<String, Value>, fields: &[&str]) -> Option<String> {
    for &field in fields {
        if let Some(mut s) = str_val(obj.get(field)) {
            if s.len() > 1
                && s.starts_with('"')
                && s.ends_with('"')
                && s[1..s.len() - 1].find('"').is_none()
            {
                s = s[1..s.len() - 1].to_owned();
            }
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn first_isbn(raw: &str) -> String {
    // CSL-JSON carries a single ISBN; take the first whitespace/comma/semicolon token.
    raw.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .find(|tok| !tok.is_empty())
        .unwrap_or(raw)
        .to_owned()
}

fn month_number(s: &str) -> Option<i32> {
    let lower = s.trim_end_matches('.').to_ascii_lowercase();
    match lower.as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn strip_ordinal_suffix(tok: &str) -> &str {
    for suffix in ["st", "nd", "rd", "th", "ST", "ND", "RD", "TH"] {
        if let Some(rest) = tok.strip_suffix(suffix) {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                return rest;
            }
        }
    }
    tok
}

fn parse_single_date(raw: &str) -> Option<Vec<i32>> {
    let cleaned = raw.trim().replace(',', " ");
    let s = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() {
        return None;
    }

    // Zotero multipart "YYYY-MM-DD <original text>" or ISO timestamp "YYYY-MM-DDTHH:MM:SSZ"
    let iso_head = s.split(['T', ' ']).next().unwrap_or(s.as_str());
    if let Some(parts) = parse_iso_date(iso_head) {
        if iso_head.len() == s.len()
            || s.as_bytes().get(iso_head.len()) == Some(&b'T')
            || (iso_head.len() == 10 && s.as_bytes().get(10) == Some(&b' '))
        {
            return Some(parts);
        }
    }

    // Slash or dot numeric: MM/DD/YYYY or DD/MM/YYYY
    let sep_tokens: Vec<&str> = s.split(['/', '.']).collect();
    if sep_tokens.len() == 3
        && sep_tokens
            .iter()
            .all(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
    {
        if sep_tokens[2].len() == 4 {
            let a: i32 = sep_tokens[0].parse().ok()?;
            let b: i32 = sep_tokens[1].parse().ok()?;
            let y: i32 = sep_tokens[2].parse().ok()?;
            if a > 12 && (1..=12).contains(&b) && (1..=31).contains(&a) {
                return Some(vec![y, b, a]);
            }
            if (1..=12).contains(&a) && (1..=31).contains(&b) {
                return Some(vec![y, a, b]);
            }
        }
    }

    // Space-separated text dates: "May 4 2020", "4 May 2020", "May 2020"
    let words: Vec<&str> = s.split_whitespace().collect();
    match words.as_slice() {
        [m_tok, d_tok, y_tok] => {
            if let (Some(mo), Ok(day), Ok(yr)) = (
                month_number(m_tok),
                strip_ordinal_suffix(d_tok).parse::<i32>(),
                y_tok.parse::<i32>(),
            ) {
                if (1..=31).contains(&day) {
                    return Some(vec![yr, mo, day]);
                }
            }
            if let (Ok(day), Some(mo), Ok(yr)) = (
                strip_ordinal_suffix(m_tok).parse::<i32>(),
                month_number(d_tok),
                y_tok.parse::<i32>(),
            ) {
                if (1..=31).contains(&day) {
                    return Some(vec![yr, mo, day]);
                }
            }
        }
        [m_tok, y_tok] => {
            if let (Some(mo), Ok(yr)) = (month_number(m_tok), y_tok.parse::<i32>()) {
                return Some(vec![yr, mo]);
            }
        }
        _ => {}
    }

    None
}

fn parse_iso_date(s: &str) -> Option<Vec<i32>> {
    let (neg, body) = if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else {
        (false, s)
    };
    let parts: Vec<&str> = body.split(['-', '/', '.']).collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    if parts[0].is_empty() || parts[0].len() > 4 || !parts[0].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut year: i32 = parts[0].parse().ok()?;
    if neg {
        year = -year;
    }
    let mut out = vec![year];
    if let Some(m_str) = parts.get(1) {
        if m_str.is_empty() || m_str.len() > 2 || !m_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let m: i32 = m_str.parse().ok()?;
        if m == 0 {
            return Some(out);
        }
        if !(1..=12).contains(&m) {
            return None;
        }
        out.push(m);
        if let Some(d_str) = parts.get(2) {
            if d_str.is_empty() || d_str.len() > 2 || !d_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let d: i32 = d_str.parse().ok()?;
            if d == 0 {
                return Some(out);
            }
            if !(1..=31).contains(&d) {
                return None;
            }
            out.push(d);
        }
    }
    Some(out)
}

/// Convert a Zotero date string into a CSL-JSON date object (`{"date-parts": ...}`, `{"raw": ...}`, or `{"literal": ...}`).
pub fn to_csl_date(raw: &str) -> Option<Value> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    if let Some(single) = parse_single_date(s) {
        return Some(json!({ "date-parts": [single] }));
    }

    // Range like "2019-2020", "2019/2020", "2019–2020", "May 3 - May 5, 2020"
    for sep in [" - ", " – ", " — ", "–", "—", "/"] {
        if let Some((left, right)) = s.split_once(sep) {
            if let (Some(a), Some(b)) = (parse_single_date(left), parse_single_date(right)) {
                return Some(json!({ "date-parts": [a, b] }));
            }
        }
    }
    // Tight hyphen year range "2019-2020"
    if let Some((left, right)) = s.split_once('-') {
        if left.trim().len() == 4
            && right.trim().len() == 4
            && left.trim().bytes().all(|b| b.is_ascii_digit())
            && right.trim().bytes().all(|b| b.is_ascii_digit())
        {
            if let (Ok(y1), Ok(y2)) = (left.trim().parse::<i32>(), right.trim().parse::<i32>()) {
                return Some(json!({ "date-parts": [[y1], [y2]] }));
            }
        }
    }

    // Contains a 4-digit year somewhere (e.g. "Spring 2020"): let citeproc/Hayagriva parse `raw`,
    // or fall back to extracting the year if needed.
    if has_four_digit_year(s) {
        return Some(json!({ "raw": s }));
    }

    Some(json!({ "literal": s }))
}

fn has_four_digit_year(s: &str) -> bool {
    let b = s.as_bytes();
    b.windows(4).any(|w| w.iter().all(|c| c.is_ascii_digit()))
}

// ---- Zotero name-particle parsing ----------------------------------------------------------------
//
// Port of Zotero.Utilities.Item.parseParticles (zotero/utilities, utilities_item.js), itself a port of
// citeproc-js splitParticles/parseSuffix. Zotero turns citeproc-js's parse_names off and splits
// particles and suffixes itself in itemToCSLJSON, so every engine must receive names parsed the
// same way. The TypeScript twin is core/src/cite/name-particles.ts; keep the two in step.
//
// The two regexps are matched by hand (this crate has no regex dependency), over chars:
//   PARTICLE_FAMILY_REGEXP  /^([^ ]+(?:\-|\u02bb|\u2019| |\') *)(.+)$/
//   PARTICLE_GIVEN_REGEXP   /^([^ ]+(?:\u02bb |\u2019 | |\' ) *)(.+)$/   (run on the reversed given name)
// Known divergence: JavaScript counts UTF-16 units, so for a name starting with an astral-plane
// letter (outside the BMP) the particle test sees half a surrogate pair there and never finds a
// particle; here the whole char is tested.

/// JavaScript `\s` (also what `String.prototype.trim` strips).
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// The chars a JavaScript regexp `.` does not match.
fn js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// Tail shared by both particle regexps, ` *(.+)$`: `from` is the index just past the separator.
/// Returns where group 2 starts.
fn particle_rest_start(chars: &[char], from: usize) -> Option<usize> {
    let spaces = chars[from..].iter().take_while(|c| **c == ' ').count();
    let mut start = from + spaces;
    if start == chars.len() {
        // `.+` needs one char: the last space goes back to it.
        if spaces == 0 {
            return None;
        }
        start -= 1;
    }
    if chars[start..].iter().any(|c| js_line_terminator(*c)) {
        None
    } else {
        Some(start)
    }
}

/// Matches a particle regexp (family, or reversed given) against `chars`, with the same greedy-then-backtrack
/// order as JavaScript. Returns the end of group 1 (= start of group 2).
fn particle_match(chars: &[char], given: bool) -> Option<usize> {
    let run = chars.iter().take_while(|c| **c != ' ').count();
    let longest = run.min(chars.len().saturating_sub(1));
    for k in (1..=longest).rev() {
        let c = chars[k];
        let after = if given {
            if c == ' ' {
                k + 1
            } else if matches!(c, '\u{02bb}' | '\u{2019}' | '\'') && chars.get(k + 1) == Some(&' ')
            {
                k + 2
            } else {
                continue;
            }
        } else if matches!(c, '-' | '\u{02bb}' | '\u{2019}' | ' ' | '\'') {
            k + 1
        } else {
            continue;
        };
        if let Some(rest) = particle_rest_start(chars, after) {
            return Some(rest);
        }
    }
    None
}

/// `m1.replace(/^[-'\u02bb\u2019\s]*(.).*$/, "$1")`: the first char past leading punctuation and
/// whitespace, or all of `m1` when the pattern does not match (a line terminator in the way).
fn particle_first_char(m1: &[char]) -> String {
    let skip = |c: char| matches!(c, '-' | '\'' | '\u{02bb}' | '\u{2019}') || js_space(c);
    let run = m1.iter().take_while(|c| skip(**c)).count();
    for start in (0..=run).rev() {
        if start < m1.len()
            && !js_line_terminator(m1[start])
            && !m1[start + 1..].iter().any(|c| js_line_terminator(*c))
        {
            return m1[start].to_string();
        }
    }
    m1.iter().collect()
}

/// citeproc-js splitParticles (without its unused `caseOverride`): returns the name left after removing
/// leading particles of a family name, or trailing particles of a given name (`first_name`), and the
/// particles removed, in name order.
fn split_particles(name: &str, first_name: bool) -> (String, Vec<String>) {
    let mut orig: Vec<char> = name.chars().collect();
    let mut value: Vec<char> = if first_name {
        orig.iter().rev().copied().collect()
    } else {
        orig.clone()
    };
    let mut list: Vec<String> = Vec::new();
    while let Some(rest) = particle_match(&value, first_name) {
        let m1: Vec<char> = if first_name {
            value[..rest].iter().rev().copied().collect()
        } else {
            value[..rest].to_vec()
        };
        let first = particle_first_char(&m1);
        if first.to_uppercase() == first {
            break;
        }
        let n = m1.len();
        if first_name {
            let keep = orig.len() - n;
            list.push(orig[keep..].iter().collect());
            orig.truncate(keep);
        } else {
            list.push(orig[..n].iter().collect());
            orig.drain(..n);
        }
        value.drain(..rest);
    }
    if first_name {
        list.reverse();
        for i in 1..list.len() {
            if list[i].starts_with(' ') {
                list[i - 1].push(' ');
            }
        }
        for particle in list.iter_mut() {
            if particle.starts_with(' ') {
                particle.remove(0);
            }
        }
    }
    // `value` always mirrors what is left of `orig`, so what is left is the name.
    (orig.into_iter().collect(), list)
}

fn trim_last(s: &str) -> String {
    let last = s.chars().last();
    let mut out = js_trim(s).to_owned();
    if last == Some(' ') && matches!(out.chars().last(), Some('\'' | '\u{2019}')) {
        out.push(' ');
    }
    out
}

/// Zotero.Utilities.Item.parseParticles: splits particles and a suffix out of `family` / `given`
/// (both non-empty) and returns the CSL-JSON name.
fn parse_particles(family: &str, given: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let (family, family_particles) = split_particles(family, false);
    let non_dropping = trim_last(&family_particles.concat());

    // parseSuffix: ", Jr." / ",! Jr." in the given name; an explicit "et al." becomes a dropping particle.
    let mut given: Vec<char> = given.chars().collect();
    let mut suffix: Option<String> = None;
    let mut comma_suffix = false;
    let mut dropping_et_al: Option<String> = None;
    if !given.is_empty() {
        if let Some(comma) = given.iter().position(|c| *c == ',') {
            // The first match of /\s*,!*\s*/
            let mut start = comma;
            while start > 0 && js_space(given[start - 1]) {
                start -= 1;
            }
            let mut end = comma + 1;
            while end < given.len() && given[end] == '!' {
                end += 1;
            }
            let bangs = end - (comma + 1);
            while end < given.len() && js_space(given[end]) {
                end += 1;
            }
            let possible_suffix: String = given[end..].iter().collect();
            if possible_suffix.replace('.', "") == "et al" {
                dropping_et_al = Some(possible_suffix);
            } else {
                comma_suffix = bangs == 1;
                suffix = Some(possible_suffix);
            }
            given.truncate(start);
        }
    }

    let given: String = given.into_iter().collect();
    let (given, given_particles) = split_particles(&given, true);
    let dropping = js_trim(&given_particles.concat()).to_owned();

    out.insert("family".to_owned(), Value::String(family));
    out.insert("given".to_owned(), Value::String(given));
    if !non_dropping.is_empty() {
        out.insert(
            "non-dropping-particle".to_owned(),
            Value::String(non_dropping),
        );
    }
    if let Some(suffix) = suffix {
        if comma_suffix {
            out.insert("comma-suffix".to_owned(), Value::Bool(true));
        }
        out.insert("suffix".to_owned(), Value::String(suffix));
    }
    if let Some(et_al) = dropping_et_al {
        out.insert("dropping-particle".to_owned(), Value::String(et_al));
        out.insert(
            "comma-dropping-particle".to_owned(),
            Value::String(",".to_owned()),
        );
    }
    // As in Zotero, a dropping particle found in the given name replaces the "et al." one
    if !dropping.is_empty() {
        out.insert("dropping-particle".to_owned(), Value::String(dropping));
    }
    out
}

fn zotero_creator_to_csl(creator: &Value) -> Option<Value> {
    let obj = creator.as_object()?;
    if let Some(name) = str_val(obj.get("name")) {
        return Some(json!({ "literal": name }));
    }
    if let Some(lit) = str_val(obj.get("literal")) {
        return Some(json!({ "literal": lit }));
    }
    let family = str_val(obj.get("lastName"))
        .or_else(|| str_val(obj.get("family")))
        .unwrap_or_default();
    let given = str_val(obj.get("firstName"))
        .or_else(|| str_val(obj.get("given")))
        .unwrap_or_default();
    if family.is_empty() && given.is_empty() {
        return None;
    }
    // Zotero marks a one-field (organisation) name with `fieldMode: 1` and keeps the whole name
    // in `lastName`. It must reach the citation engines as a literal, not as a surname.
    let single_field = match obj.get("fieldMode") {
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => s.trim() == "1",
        _ => false,
    };
    if single_field {
        let literal = if given.is_empty() {
            family
        } else {
            format!("{given} {family}")
        };
        return Some(json!({ "literal": literal }));
    }
    // Zotero splits particles and suffixes itself (itemToCSLJSON -> parseParticles) because it turns
    // citeproc-js's parse_names off. A creator that already carries explicit particles, a suffix or a
    // parse-names flag is CSL-JSON that someone already parsed (or chose not to): keep it as it is.
    let pre_parsed = [
        "non-dropping-particle",
        "dropping-particle",
        "suffix",
        "parse-names",
    ]
    .iter()
    .any(|k| obj.get(*k).is_some_and(|v| !v.is_null()));
    let quoted_family =
        family.chars().count() > 1 && family.starts_with('"') && family.ends_with('"');
    let mut out = if pre_parsed || family.is_empty() || given.is_empty() {
        let mut out = serde_json::Map::new();
        out.insert("family".to_owned(), Value::String(family));
        out.insert("given".to_owned(), Value::String(given));
        out
    } else if quoted_family {
        // A quoted family name is never parsed
        let mut out = serde_json::Map::new();
        out.insert(
            "family".to_owned(),
            Value::String(family[1..family.len() - 1].to_owned()),
        );
        out.insert("given".to_owned(), Value::String(given));
        out
    } else {
        parse_particles(&family, &given)
    };
    // CSL-JSON creators can carry name particles and suffixes; keep them so both engines see them.
    for key in [
        "non-dropping-particle",
        "dropping-particle",
        "suffix",
        "comma-suffix",
        "static-ordering",
        "parse-names",
    ] {
        if let Some(v) = obj.get(key).filter(|v| !v.is_null()) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    Some(Value::Object(out))
}

#[cfg(test)]
mod creator_tests {
    use super::zotero_creator_to_csl;
    use serde_json::json;

    #[test]
    fn single_field_creator_becomes_a_literal_name() {
        let c = json!({ "creatorType": "author", "lastName": "World Health Organization", "fieldMode": 1 });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(json!({ "literal": "World Health Organization" }))
        );
        let c = json!({ "creatorType": "author", "lastName": "WHO", "fieldMode": "1" });
        assert_eq!(zotero_creator_to_csl(&c), Some(json!({ "literal": "WHO" })));
        let c = json!({ "creatorType": "author", "name": "Cochrane" });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(json!({ "literal": "Cochrane" }))
        );
    }

    #[test]
    fn two_field_creator_keeps_names_and_particles() {
        let c = json!({ "creatorType": "author", "lastName": "Smith", "firstName": "Jane" });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(json!({ "family": "Smith", "given": "Jane" }))
        );
        let c = json!({ "family": "Beethoven", "given": "Ludwig", "dropping-particle": "van", "suffix": "Jr." });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(
                json!({ "family": "Beethoven", "given": "Ludwig", "dropping-particle": "van", "suffix": "Jr." })
            )
        );
        let c = json!({ "lastName": "Smith", "fieldMode": 0 });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(json!({ "family": "Smith", "given": "" }))
        );
        assert_eq!(zotero_creator_to_csl(&json!({ "lastName": "" })), None);
    }

    fn name(last: &str, first: &str) -> Option<serde_json::Value> {
        zotero_creator_to_csl(
            &json!({ "creatorType": "author", "lastName": last, "firstName": first }),
        )
    }

    #[test]
    fn family_particles_are_split_like_zotero() {
        assert_eq!(
            name("van der Berg", "Pieter"),
            Some(
                json!({ "family": "Berg", "given": "Pieter", "non-dropping-particle": "van der" })
            )
        );
        assert_eq!(
            name("van Gogh", "Vincent"),
            Some(json!({ "family": "Gogh", "given": "Vincent", "non-dropping-particle": "van" }))
        );
        // d'Alembert: the apostrophe belongs to the particle
        assert_eq!(
            name("d'Alembert", "Jean"),
            Some(json!({ "family": "Alembert", "given": "Jean", "non-dropping-particle": "d'" }))
        );
        // Uppercase first letter: not a particle
        assert_eq!(
            name("Van Gogh", "Vincent"),
            Some(json!({ "family": "Van Gogh", "given": "Vincent" }))
        );
        assert_eq!(
            name("Smith", "Jane"),
            Some(json!({ "family": "Smith", "given": "Jane" }))
        );
    }

    #[test]
    fn given_particles_and_suffixes_are_split_like_zotero() {
        assert_eq!(
            name("Humboldt", "Alexander von"),
            Some(json!({ "family": "Humboldt", "given": "Alexander", "dropping-particle": "von" }))
        );
        assert_eq!(
            name("Fontaine", "Jean de"),
            Some(json!({ "family": "Fontaine", "given": "Jean", "dropping-particle": "de" }))
        );
        assert_eq!(
            name("van der Berg", "Pieter van"),
            Some(json!({
                "family": "Berg", "given": "Pieter", "non-dropping-particle": "van der", "dropping-particle": "van"
            }))
        );
        // A comma in the given name splits off the suffix; ",!" marks a comma before it
        assert_eq!(
            name("Smith", "John, Jr."),
            Some(json!({ "family": "Smith", "given": "John", "suffix": "Jr." }))
        );
        assert_eq!(
            name("Smith", "John,! Jr."),
            Some(
                json!({ "family": "Smith", "given": "John", "suffix": "Jr.", "comma-suffix": true })
            )
        );
        // An explicit "et al." becomes a dropping particle
        assert_eq!(
            name("Smith", "John, et al."),
            Some(json!({
                "family": "Smith", "given": "John", "dropping-particle": "et al.", "comma-dropping-particle": ","
            }))
        );
    }

    #[test]
    fn quoted_one_field_and_family_only_names_are_not_parsed() {
        assert_eq!(
            name("\"van der Berg\"", "Pieter"),
            Some(json!({ "family": "van der Berg", "given": "Pieter" }))
        );
        let c = json!({ "creatorType": "author", "lastName": "van der Berg", "fieldMode": 1 });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(json!({ "literal": "van der Berg" }))
        );
        assert_eq!(
            name("van der Berg", ""),
            Some(json!({ "family": "van der Berg", "given": "" }))
        );
        assert_eq!(
            name("", "Pieter van"),
            Some(json!({ "family": "", "given": "Pieter van" }))
        );
    }

    #[test]
    fn explicit_particles_or_parse_names_are_kept_as_they_are() {
        let c = json!({ "family": "van der Berg", "given": "Pieter", "parse-names": false });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(json!({ "family": "van der Berg", "given": "Pieter", "parse-names": false }))
        );
        let c = json!({ "family": "van der Berg", "given": "Pieter", "suffix": "Jr." });
        assert_eq!(
            zotero_creator_to_csl(&c),
            Some(json!({ "family": "van der Berg", "given": "Pieter", "suffix": "Jr." }))
        );
    }
}

#[cfg(test)]
mod parity_tests;

/// CSL name variables a `Variable: Family || Given` line in Extra may set (Zotero extractExtraFields).
const EXTRA_NAME_VARS: &[&str] = &[
    "author",
    "editor",
    "translator",
    "contributor",
    "container-author",
    "collection-editor",
    "director",
    "composer",
    "interviewer",
    "recipient",
    "reviewed-author",
];

struct ParsedExtra {
    text: Vec<(String, String)>,
    dates: Vec<(String, String)>,
    names: Vec<(String, Value)>,
    csl_type: Option<String>,
    rest: String,
}

/// `Family || Given` is a two-field name, a lone value is a literal (one-field) name.
fn parse_extra_name(v: &str) -> Option<Value> {
    let mut parts = v.split("||");
    let family = parts.next()?.trim();
    if family.is_empty() {
        return None;
    }
    Some(match parts.next() {
        Some(given) => json!({ "family": family, "given": given.trim() }),
        None => json!({ "literal": family }),
    })
}

fn parse_extra_field(extra: &str) -> ParsedExtra {
    let mut text = Vec::new();
    let mut dates = Vec::new();
    let mut names = Vec::new();
    let mut csl_type = None;
    let mut rest_lines = Vec::new();

    for line in extra.lines() {
        if let Some((raw_key, raw_val)) = line.split_once(':') {
            let val = raw_val.trim();
            if !val.is_empty()
                && raw_key
                    .chars()
                    .all(|c| c.is_ascii_alphabetic() || c == ' ' || c == '-' || c == '_')
            {
                let canon = raw_key
                    .trim()
                    .to_ascii_lowercase()
                    .split(|c: char| c.is_whitespace() || c == '_')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("-");
                match canon.as_str() {
                    "type" if is_valid_csl_type(val) => {
                        csl_type = Some(val.to_owned());
                        continue;
                    }
                    "doi" => {
                        text.push(("DOI".to_owned(), val.to_owned()));
                        continue;
                    }
                    "pmid" => {
                        text.push(("PMID".to_owned(), val.to_owned()));
                        continue;
                    }
                    "pmcid" => {
                        text.push(("PMCID".to_owned(), val.to_owned()));
                        continue;
                    }
                    "isbn" => {
                        text.push(("ISBN".to_owned(), first_isbn(val)));
                        continue;
                    }
                    "issn" => {
                        text.push(("ISSN".to_owned(), val.to_owned()));
                        continue;
                    }
                    "url" => {
                        text.push(("URL".to_owned(), val.to_owned()));
                        continue;
                    }
                    "citation-key"
                    | "publisher"
                    | "publisher-place"
                    | "volume"
                    | "issue"
                    | "page"
                    | "edition"
                    | "container-title"
                    | "container-title-short"
                    | "title-short"
                    | "language"
                    | "status"
                    | "version"
                    | "event-title"
                    | "event-place"
                    | "archive"
                    | "call-number"
                    | "genre"
                    | "number" => {
                        text.push((canon, val.to_owned()));
                        continue;
                    }
                    "archive-location" => {
                        text.push(("archive_location".to_owned(), val.to_owned()));
                        continue;
                    }
                    "issued" | "original-date" | "accessed" | "submitted" | "available-date"
                    | "event-date" => {
                        dates.push((canon, val.to_owned()));
                        continue;
                    }
                    _ if EXTRA_NAME_VARS.contains(&canon.as_str()) => {
                        if let Some(name) = parse_extra_name(val) {
                            names.push((canon.clone(), name));
                        }
                        continue;
                    }
                    _ => {}
                }
            }
        }
        rest_lines.push(line);
    }

    ParsedExtra {
        text,
        dates,
        names,
        csl_type,
        rest: rest_lines.join("\n").trim().to_owned(),
    }
}

/// Convert a Zotero Web API item JSON (or already-CSL-JSON / `{key, data}` wrapper) into CSL-JSON
/// for citing.
///
/// Covers `creators` (`author`/`editor`/etc.), `issued.date-parts`, `title`, `container-title`,
/// `volume`, `issue`, `page`, `DOI`, `URL`, `publisher`, `ISSN`, `ISBN`, `type` mapping, and
/// CSL variable overrides embedded in `extra`. Like Zotero's citation processor (with its default
/// "Include URLs of paper articles in references" off), a journal, magazine or newspaper article
/// that has pages loses `URL` and `accessed`, so styles do not print "[Internet] … Available from".
pub fn zotero_item_to_csl_json(item: &Value) -> Value {
    zotero_item_to_csl_json_with(item, false)
}

/// Like [`zotero_item_to_csl_json`], with Zotero's preference "Include URLs of paper articles in
/// references" (`export.citePaperJournalArticleURL`) as `include_paper_urls`. When `true`, `URL` and
/// `accessed` stay on paper articles that have pages.
pub fn zotero_item_to_csl_json_with(item: &Value, include_paper_urls: bool) -> Value {
    let Some(root) = item.as_object() else {
        return json!({ "id": "item-0", "type": "document" });
    };

    // Already CSL-JSON (a word processor's embedded `itemData`): give it to the engine as it is,
    // the way Zotero does, so variables this conversion does not know are kept.
    if !root.contains_key("itemType")
        && !root.contains_key("creators")
        && !root.contains_key("data")
        && str_val(root.get("type")).is_some_and(|t| is_valid_csl_type(&t))
    {
        let mut out = root.clone();
        let id = match root.get("id") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => str_val(root.get("key")).unwrap_or_else(|| "item-0".to_owned()),
        };
        out.insert("id".to_owned(), Value::String(id));
        return Value::Object(out);
    }

    // Support both flat Zotero `data` objects and `{ key, data: { ... } }` envelopes.
    let (obj, envelope_key) = match root.get("data").and_then(Value::as_object) {
        Some(data_obj) if !root.contains_key("itemType") && !root.contains_key("type") => (
            data_obj,
            str_val(root.get("key")).or_else(|| str_val(root.get("id"))),
        ),
        _ => (root, None),
    };

    let extra = str_val(obj.get("extra"))
        .map(|s| parse_extra_field(&s))
        .unwrap_or(ParsedExtra {
            text: Vec::new(),
            dates: Vec::new(),
            names: Vec::new(),
            csl_type: None,
            rest: String::new(),
        });

    let id = str_val(obj.get("key"))
        .or_else(|| str_val(obj.get("id")))
        .or(envelope_key)
        .unwrap_or_else(|| "item-0".to_owned());

    let item_type = str_val(obj.get("itemType")).unwrap_or_default();
    let csl_type = if let Some(ref et) = extra.csl_type {
        et.clone()
    } else if !item_type.is_empty() {
        zotero_type_to_csl(&item_type).to_owned()
    } else if let Some(existing_type) = str_val(obj.get("type")) {
        if is_valid_csl_type(&existing_type) {
            existing_type
        } else {
            zotero_type_to_csl(&existing_type).to_owned()
        }
    } else {
        "document".to_owned()
    };

    let mut out = Map::new();
    out.insert("id".to_owned(), Value::String(id));
    out.insert("type".to_owned(), Value::String(csl_type));

    // Standard CSL text fields mapped from Zotero fields (with CSL-JSON passthrough fallback).
    const TEXT_MAPPINGS: &[(&str, &[&str])] = &[
        ("title", &["title", "caseName", "nameOfAct", "subject"]),
        ("title-short", &["shortTitle", "title-short"]),
        (
            "container-title",
            &[
                "publicationTitle",
                "container-title",
                "bookTitle",
                "proceedingsTitle",
                "encyclopediaTitle",
                "dictionaryTitle",
                "websiteTitle",
                "blogTitle",
                "forumTitle",
                "programTitle",
                "reporter",
                "code",
            ],
        ),
        (
            "container-title-short",
            &["journalAbbreviation", "container-title-short"],
        ),
        (
            "collection-title",
            &["seriesTitle", "series", "collection-title"],
        ),
        ("collection-number", &["seriesNumber", "collection-number"]),
        (
            "volume",
            &["volume", "codeNumber", "codeVolume", "reporterVolume"],
        ),
        ("issue", &["issue", "priorityNumbers"]),
        ("page", &["pages", "page", "firstPage", "codePages"]),
        (
            "number-of-volumes",
            &["numberOfVolumes", "number-of-volumes"],
        ),
        ("number-of-pages", &["numPages", "number-of-pages"]),
        ("edition", &["edition"]),
        ("version", &["versionNumber", "version"]),
        ("section", &["section", "committee"]),
        (
            "publisher",
            &[
                "publisher",
                "distributor",
                "institution",
                "university",
                "studio",
                "label",
                "company",
                "repository",
            ],
        ),
        ("publisher-place", &["place", "publisher-place"]),
        (
            "authority",
            &["authority", "court", "legislativeBody", "issuingAuthority"],
        ),
        (
            "event-title",
            &["conferenceName", "meetingName", "event-title"],
        ),
        ("event-place", &["eventPlace", "event-place"]),
        ("DOI", &["DOI", "doi"]),
        ("URL", &["url", "URL"]),
        ("ISSN", &["ISSN", "issn"]),
        ("ISBN", &["ISBN", "isbn"]),
        ("PMID", &["PMID", "pmid"]),
        ("PMCID", &["PMCID", "pmcid"]),
        ("abstract", &["abstractNote", "abstract"]),
        ("language", &["language"]),
        ("citation-key", &["citationKey", "citation-key"]),
        (
            "call-number",
            &["callNumber", "applicationNumber", "call-number"],
        ),
        ("archive", &["archive"]),
        ("archive_location", &["archiveLocation", "archive_location"]),
        ("source", &["libraryCatalog", "source"]),
        ("license", &["rights", "license"]),
        ("status", &["status", "legalStatus"]),
        (
            "genre",
            &[
                "reportType",
                "thesisType",
                "letterType",
                "manuscriptType",
                "mapType",
                "presentationType",
                "websiteType",
                "postType",
                "programmingLanguage",
                "genre",
            ],
        ),
        (
            "number",
            &[
                "number",
                "patentNumber",
                "reportNumber",
                "billNumber",
                "docketNumber",
                "documentNumber",
                "publicLawNumber",
                "episodeNumber",
                "archiveID",
                "identifier",
                "issueNumber",
            ],
        ),
    ];

    for &(csl_var, zotero_fields) in TEXT_MAPPINGS {
        if let Some(mut v) = first_str(obj, zotero_fields) {
            if csl_var == "ISBN" {
                v = first_isbn(&v);
            }
            out.insert(csl_var.to_owned(), Value::String(v));
        }
    }

    if !extra.rest.is_empty() {
        out.insert("note".to_owned(), Value::String(extra.rest));
    } else if let Some(note) = str_val(obj.get("note")) {
        if item_type != "note" {
            out.insert("note".to_owned(), Value::String(note));
        }
    }

    // Event-place handling for conference papers & presentations.
    if matches!(
        item_type.as_str(),
        "audioRecording" | "presentation" | "videoRecording"
    ) {
        if let Some(place) = out.remove("publisher-place") {
            out.entry("event-place".to_owned()).or_insert(place);
        }
    } else if item_type == "conferencePaper" {
        if let Some(place) = out.get("publisher-place").cloned() {
            out.entry("event-place".to_owned()).or_insert(place);
        }
    }

    // Creators -> CSL name arrays.
    let mut mapped_any_creator = false;
    if item_type != "note" && item_type != "attachment" {
        if let Some(creators) = obj.get("creators").and_then(Value::as_array) {
            for creator in creators {
                let creator_type = creator
                    .get("creatorType")
                    .and_then(Value::as_str)
                    .unwrap_or("author");
                let Some(csl_var) = creator_type_to_csl(&item_type, creator_type) else {
                    continue;
                };
                let Some(name_val) = zotero_creator_to_csl(creator) else {
                    continue;
                };
                mapped_any_creator = true;
                out.entry(csl_var.to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .expect("name variable must be array")
                    .push(name_val);
            }
        }
    }

    // Preserve already-CSL name arrays if input was CSL-JSON without `creators`.
    if !mapped_any_creator {
        for csl_name_var in [
            "author",
            "editor",
            "translator",
            "contributor",
            "container-author",
            "collection-editor",
            "director",
            "composer",
            "interviewer",
            "recipient",
            "reviewed-author",
        ] {
            if let Some(arr) = obj.get(csl_name_var).and_then(Value::as_array) {
                let normalized: Vec<Value> = arr.iter().filter_map(zotero_creator_to_csl).collect();
                if !normalized.is_empty() {
                    out.insert(csl_name_var.to_owned(), Value::Array(normalized));
                }
            }
        }
    }

    // Dates -> CSL date objects (`issued`, `accessed`, `submitted`, `original-date`).
    const DATE_MAPPINGS: &[(&str, &[&str])] = &[
        (
            "issued",
            &["date", "dateDecided", "dateEnacted", "issueDate"],
        ),
        ("accessed", &["accessDate"]),
        ("submitted", &["filingDate"]),
        ("original-date", &["originalDate"]),
    ];

    for &(csl_date_var, zotero_fields) in DATE_MAPPINGS {
        if let Some(raw_date) = first_str(obj, zotero_fields) {
            if let Some(parsed) = to_csl_date(&raw_date) {
                out.insert(csl_date_var.to_owned(), parsed);
            }
        } else if let Some(existing_date) = obj.get(csl_date_var) {
            if existing_date.is_object() {
                out.insert(csl_date_var.to_owned(), existing_date.clone());
            } else if let Some(s) = str_val(Some(existing_date)) {
                if let Some(parsed) = to_csl_date(&s) {
                    out.insert(csl_date_var.to_owned(), parsed);
                }
            }
        }
    }

    // Apply Extra overrides (without clobbering an existing title).
    for (k, v) in extra.text {
        if k == "title" && out.contains_key("title") {
            continue;
        }
        out.insert(k, Value::String(v));
    }
    for (k, v) in extra.dates {
        if let Some(parsed) = to_csl_date(&v) {
            out.insert(k, parsed);
        }
    }
    let mut extra_names: Map<String, Value> = Map::new();
    for (k, v) in extra.names {
        extra_names
            .entry(k)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("name variable must be array")
            .push(v);
    }
    for (k, v) in extra_names {
        out.insert(k, v);
    }
    if !include_paper_urls
        && matches!(
            item_type.as_str(),
            "journalArticle" | "magazineArticle" | "newspaperArticle"
        )
        && first_str(obj, &["pages"]).is_some()
    {
        out.remove("URL");
        out.remove("accessed");
    }

    Value::Object(out)
}

/// Normalize an item JSON (Zotero Web API, `{key, data}` envelope, or CSL-JSON) into the shape
/// expected by `zn_bbt::formula::generate`.
pub(crate) fn normalize_item_for_bbt(item: &Value) -> Value {
    let Some(root) = item.as_object() else {
        return json!({});
    };

    let mut obj = match root.get("data").and_then(Value::as_object) {
        Some(data_obj) if !root.contains_key("itemType") && !root.contains_key("title") => {
            let mut m = data_obj.clone();
            if !m.contains_key("key") {
                if let Some(k) = root.get("key").or_else(|| root.get("id")) {
                    m.insert("key".to_owned(), k.clone());
                }
            }
            m
        }
        _ => root.clone(),
    };

    if !obj.contains_key("key") {
        if let Some(id) = obj.get("id").cloned() {
            obj.insert("key".to_owned(), id);
        }
    }

    // If CSL-JSON `author`/`editor` were provided without Zotero `creators`, synthesize `creators`.
    if !obj.contains_key("creators") {
        let mut creators = Vec::new();
        for (csl_key, creator_type) in [("author", "author"), ("editor", "editor")] {
            if let Some(arr) = obj.get(csl_key).and_then(Value::as_array) {
                for person in arr {
                    if let Some(p) = person.as_object() {
                        if let Some(lit) = str_val(p.get("literal")) {
                            creators.push(json!({
                                "creatorType": creator_type,
                                "name": lit,
                            }));
                        } else {
                            let family = str_val(p.get("family")).unwrap_or_default();
                            let given = str_val(p.get("given")).unwrap_or_default();
                            if !family.is_empty() || !given.is_empty() {
                                creators.push(json!({
                                    "creatorType": creator_type,
                                    "firstName": given,
                                    "lastName": family,
                                }));
                            }
                        }
                    }
                }
            }
        }
        if !creators.is_empty() {
            obj.insert("creators".to_owned(), Value::Array(creators));
        }
    }

    // If CSL-JSON `issued` was provided without Zotero `date`, synthesize `date`.
    if !obj.contains_key("date") {
        if let Some(issued) = obj.get("issued").and_then(Value::as_object) {
            if let Some(first_part) = issued
                .get("date-parts")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_array)
            {
                let nums: Vec<i64> = first_part.iter().filter_map(Value::as_i64).collect();
                let formatted = match nums.as_slice() {
                    [y] => Some(format!("{y:04}")),
                    [y, m] => Some(format!("{y:04}-{m:02}")),
                    [y, m, d, ..] => Some(format!("{y:04}-{m:02}-{d:02}")),
                    _ => None,
                };
                if let Some(date_str) = formatted {
                    obj.insert("date".to_owned(), Value::String(date_str));
                }
            } else if let Some(raw) =
                str_val(issued.get("raw")).or_else(|| str_val(issued.get("literal")))
            {
                obj.insert("date".to_owned(), Value::String(raw));
            }
        }
    }

    // Map `container-title` -> `publicationTitle` if missing.
    if !obj.contains_key("publicationTitle") {
        if let Some(ct) = obj.get("container-title").cloned() {
            obj.insert("publicationTitle".to_owned(), ct);
        }
    }
    if !obj.contains_key("pages") {
        if let Some(p) = obj.get("page").cloned() {
            obj.insert("pages".to_owned(), p);
        }
    }

    Value::Object(obj)
}

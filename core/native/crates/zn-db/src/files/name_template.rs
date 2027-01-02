//! Names of files and folders from a template such as
//! `{{ authors max="1" suffix=" - " }}{{ year }}{{ if volume }} {{ volume }}{{ endif }}`.
//!
//! The syntax is that of Zotero's file name templates
//! (<https://www.zotero.org/support/file_renaming>); the code is our own. `collectionPath` and
//! `citationKey` from "Extra" are additions. The older patterns with `{%a}` are in [`super::zotmoov`].

use std::cmp::Ordering;

use regex::{NoExpand, Regex, RegexBuilder};
use serde_json::Value;
use zn_base::schema::{canonical_field, field_for, item_type_schemas};

use super::zotmoov::{PatternMeta, sanitize_file_name, truncate_word_boundary};

pub mod parts;

/// The name that a file gets without another setting: "Smith et al. - 2020 - Quiet rooms".
pub const DEFAULT_FILE_NAME: &str =
    r#"{{ firstCreator truncate="50" suffix=" - " }}{{ year suffix=" - " }}{{ title truncate="100" }}"#;

/// Separates folders in the result of [`expand`]. A `/` in a title is not one.
pub(super) const FOLDER: char = '\u{1}';
const MAX_LENGTH: usize = 2000;

/// Values that are not fields of an item.
const NAMES: [&str; 11] = [
    "authors", "authorsCount", "editors", "editorsCount", "creators", "creatorsCount", "firstCreator", "year", "itemType",
    "citationKey", "collectionPath",
];
const CREATOR_OPTIONS: [&str; 6] = ["max", "name", "name-part-separator", "join", "initialize", "initialize-with"];
const TEXT_OPTIONS: [&str; 9] =
    ["start", "truncate", "prefix", "suffix", "case", "replaceFrom", "replaceTo", "regexOpts", "match"];
const CASES: [&str; 8] = ["upper", "lower", "sentence", "title", "hyphen", "snake", "camel", "pascal"];

pub fn is_template(pattern: &str) -> bool {
    pattern.contains("{{")
}

/// What is wrong with the template, or `None`.
pub(super) fn mistake(template: &str) -> Option<String> {
    if template.chars().count() > MAX_LENGTH {
        return Some("the template is too long".to_owned());
    }
    parse(template).err()
}

/// The text for one paper, with [`FOLDER`] between folders. Empty when the template has a mistake.
pub(super) fn expand(template: &str, paper: &PatternMeta) -> String {
    let mut out = Output::default();
    if let Ok(parts) = parse(template) {
        write(&parts, paper, &mut out);
    }
    out.end_of_name();
    out.text
}

/// The text that a part of a template gives for a paper, with `/` between folders.
pub fn preview(template: &str, paper: &PatternMeta) -> String {
    expand(template, paper).replace(FOLDER, "/")
}

// ------------------------------------------------------------------ parsing

#[derive(Debug)]
enum Part<'a> {
    Text(&'a str),
    Value(Call<'a>),
    /// The first branch whose condition is true. `{{ else }}` is a branch without a condition.
    If(Vec<(Option<Condition<'a>>, Vec<Part<'a>>)>),
}

#[derive(Debug)]
struct Call<'a> {
    name: &'a str,
    options: Vec<(&'a str, &'a str)>,
    pattern: Option<Regex>,
}

#[derive(Debug)]
enum Operand<'a> {
    Text(&'a str),
    Value(Call<'a>),
}

#[derive(Debug)]
struct Condition<'a> {
    left: Operand<'a>,
    compare: Option<(&'static str, Operand<'a>)>,
}

fn parse(template: &str) -> Result<Vec<Part<'_>>, String> {
    let mut parser = Parser { rest: template };
    let (parts, end) = parser.parts()?;
    match end {
        None => Ok(parts),
        Some(word) => Err(format!("{{{{ {word} }}}} without {{{{ if … }}}}")),
    }
}

enum Step<'a> {
    Part(Part<'a>),
    /// `elseif`, `else` or `endif`
    Word(&'a str),
    End,
}

struct Parser<'a> {
    rest: &'a str,
}

impl<'a> Parser<'a> {
    /// Everything up to the end of the template or to an `elseif`, `else` or `endif`, which it returns.
    fn parts(&mut self) -> Result<(Vec<Part<'a>>, Option<&'a str>), String> {
        let mut parts = Vec::new();
        loop {
            match self.step()? {
                Step::Part(part) => parts.push(part),
                Step::Word(word) => return Ok((parts, Some(word))),
                Step::End => return Ok((parts, None)),
            }
        }
    }

    /// The text before the next `{{`, or the statement that begins here.
    fn step(&mut self) -> Result<Step<'a>, String> {
        let end = self.rest.find("{{").unwrap_or(self.rest.len());
        let (text, rest) = self.rest.split_at(end);
        if text.contains("{%") {
            return Err("{{ … }} and {%…} cannot be used together".to_owned());
        }
        if text.contains("}}") {
            return Err("}} without {{".to_owned());
        }
        if !text.is_empty() {
            self.rest = rest;
            return Ok(Step::Part(Part::Text(text)));
        }
        if !self.take("{{") {
            return Ok(Step::End);
        }
        if let Some(text) = self.quoted()? {
            self.close()?;
            return Ok(Step::Part(Part::Text(text)));
        }
        match self.word() {
            "if" => Ok(Step::Part(self.branches()?)),
            word @ ("elseif" | "else" | "endif") => Ok(Step::Word(word)),
            "" => Err("a name is missing in {{ }}".to_owned()),
            name => {
                let call = self.call(name)?;
                self.close()?;
                Ok(Step::Part(Part::Value(call)))
            }
        }
    }

    /// The rest of a block after its `if`.
    fn branches(&mut self) -> Result<Part<'a>, String> {
        let mut branches = Vec::new();
        let mut condition = Some(self.condition()?);
        loop {
            self.close()?;
            let (parts, end) = self.parts()?;
            let last = condition.is_none();
            branches.push((condition, parts));
            condition = match end {
                Some("elseif") if !last => Some(self.condition()?),
                Some("else") if !last => None,
                Some("endif") => {
                    self.close()?;
                    return Ok(Part::If(branches));
                }
                Some(word) => return Err(format!("{{{{ {word} }}}} after {{{{ else }}}}")),
                None => return Err("{{ endif }} is missing".to_owned()),
            };
        }
    }

    fn condition(&mut self) -> Result<Condition<'a>, String> {
        // A comparison can stand in brackets of its own.
        let before = self.rest;
        if self.take("{{") {
            let left = self.operand()?;
            if let Some(compare) = self.comparison(&left)? {
                self.close_inner()?;
                return Ok(Condition { left, compare: Some(compare) });
            }
            self.rest = before;
        }
        let left = self.operand()?;
        let compare = self.comparison(&left)?;
        Ok(Condition { left, compare })
    }

    fn comparison(&mut self, left: &Operand<'a>) -> Result<Option<(&'static str, Operand<'a>)>, String> {
        let Some(sign) = ["==", "!=", "<=", ">=", "<", ">"].into_iter().find(|sign| self.take(sign)) else {
            return match left {
                Operand::Text(text) => Err(format!("\"{text}\" is not compared with anything")),
                Operand::Value(_) => Ok(None),
            };
        };
        Ok(Some((sign, self.operand()?)))
    }

    fn operand(&mut self) -> Result<Operand<'a>, String> {
        if self.take("{{") {
            let operand = self.operand_inside(true)?;
            self.close_inner()?;
            return Ok(operand);
        }
        self.operand_inside(false)
    }

    fn operand_inside(&mut self, options: bool) -> Result<Operand<'a>, String> {
        if let Some(text) = self.quoted()? {
            return Ok(Operand::Text(text));
        }
        let word = self.word();
        if word.is_empty() {
            return Err("a condition is not complete".to_owned());
        }
        if number(word).is_some() {
            return Ok(Operand::Text(word));
        }
        Ok(Operand::Value(if options { self.call(word)? } else { Call::new(word, Vec::new())? }))
    }

    fn call(&mut self, name: &'a str) -> Result<Call<'a>, String> {
        let mut options = Vec::new();
        loop {
            let before = self.rest;
            let option = self.word();
            // In a comparison, the signs follow.
            if option.is_empty() || self.rest.starts_with("==") {
                self.rest = before;
                return Call::new(name, options);
            }
            let value = if self.take("=") { self.quoted()? } else { None };
            let Some(value) = value else {
                return Err(format!("{option} needs a value, for example {option}=\"…\""));
            };
            options.push((option, value));
        }
    }

    fn take(&mut self, text: &str) -> bool {
        let found = self.rest.strip_prefix(text);
        self.rest = found.unwrap_or(self.rest).trim_start();
        found.is_some()
    }

    fn close(&mut self) -> Result<(), String> {
        match self.rest.strip_prefix("}}") {
            Some(rest) => {
                self.rest = rest;
                Ok(())
            }
            None if self.rest.is_empty() => Err("}} is missing".to_owned()),
            None => Err(format!("this is not expected here: {}", self.rest.chars().take(12).collect::<String>())),
        }
    }

    /// As [`Self::close`], inside another statement: spaces after it mean nothing.
    fn close_inner(&mut self) -> Result<(), String> {
        self.close()?;
        self.rest = self.rest.trim_start();
        Ok(())
    }

    fn word(&mut self) -> &'a str {
        let end = self.rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))).unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest.trim_start();
        word
    }

    fn quoted(&mut self) -> Result<Option<&'a str>, String> {
        for quote in ['"', '\''] {
            if let Some(rest) = self.rest.strip_prefix(quote) {
                let (text, rest) = rest.split_once(quote).ok_or_else(|| format!("{quote} is missing"))?;
                self.rest = rest.trim_start();
                return Ok(Some(text));
            }
        }
        Ok(None)
    }
}

impl<'a> Call<'a> {
    fn new(name: &'a str, options: Vec<(&'a str, &'a str)>) -> Result<Self, String> {
        if !NAMES.contains(&name) && canonical_field(name) != Some(name) {
            return Err(format!("unknown name: {name}"));
        }
        let creators = matches!(name, "authors" | "editors" | "creators");
        for &(option, value) in &options {
            let known = (TEXT_OPTIONS.contains(&option) && (name != "collectionPath" || matches!(option, "prefix" | "suffix")))
                || (creators && CREATOR_OPTIONS.contains(&option))
                || (name == "itemType" && option == "localize");
            if !known {
                return Err(format!("{name} has no option {option}"));
            }
            let good = match option {
                "max" => value.parse::<i32>().is_ok(),
                "start" | "truncate" => value.parse::<u32>().is_ok(),
                "case" => CASES.contains(&value),
                _ => true,
            };
            if !good {
                return Err(format!("this value is not possible: {option}=\"{value}\""));
            }
        }
        let mut call = Self { name, options, pattern: None };
        if let Some(pattern) = call.option("match").or_else(|| call.option("replaceFrom")).filter(|p| !p.is_empty()) {
            let ignore_case = call.option("regexOpts").is_none_or(|options| options.contains('i'));
            let regex = RegexBuilder::new(pattern).case_insensitive(ignore_case).build();
            call.pattern = Some(regex.map_err(|_| format!("Zinc cannot read this search pattern: {pattern}"))?);
        }
        Ok(call)
    }

    fn option(&self, name: &str) -> Option<&'a str> {
        self.options.iter().rev().find(|(option, _)| *option == name).map(|(_, value)| *value)
    }

    fn number(&self, name: &str) -> Option<usize> {
        self.option(name)?.parse().ok()
    }
}

// --------------------------------------------------------------- evaluation

/// Text that already has its name for the file system, except for the separators at its end.
#[derive(Default)]
struct Output {
    text: String,
    /// The separator of the last value, such as " - ". It goes away when nothing follows.
    separator: String,
}

impl Output {
    fn text(&mut self, text: &str) {
        for c in text.chars() {
            if matches!(c, '/' | '\\') {
                self.end_of_name();
                self.text.push(FOLDER);
            } else {
                self.text.push_str(&std::mem::take(&mut self.separator));
                self.text.push(c);
            }
        }
    }

    fn value(&mut self, prefix: &str, value: &str, suffix: &str) {
        let starts = self.text.is_empty() || self.text.ends_with(FOLDER);
        let separator = std::mem::take(&mut self.separator);
        self.text.push_str(&separator);
        let needless = is_separator(prefix) && (starts || separator == prefix);
        if !needless && !value.starts_with(prefix) {
            self.text.push_str(prefix);
        }
        self.text.push_str(value);
        if value.ends_with(suffix) {
            return;
        }
        if is_separator(suffix) {
            suffix.clone_into(&mut self.separator);
        } else {
            self.text.push_str(suffix);
        }
    }

    fn end_of_name(&mut self) {
        self.separator.clear();
    }
}

fn is_separator(text: &str) -> bool {
    text.chars().all(|c| c.is_whitespace() || matches!(c, '-' | '–' | '—' | '_' | ',' | ';' | '.'))
}

fn write(parts: &[Part<'_>], paper: &PatternMeta, out: &mut Output) {
    for part in parts {
        match part {
            Part::Text(text) => out.text(text),
            Part::Value(call) => {
                let value = call.value(paper, true);
                if !value.is_empty() {
                    let affix = |name| call.option(name).unwrap_or_default().replace(['/', '\\'], "");
                    out.value(&affix("prefix"), &value, &affix("suffix"));
                }
            }
            Part::If(branches) => {
                let holds = |condition: &Option<Condition<'_>>| condition.as_ref().is_none_or(|c| c.holds(paper));
                if let Some((_, parts)) = branches.iter().find(|(condition, _)| holds(condition)) {
                    write(parts, paper, out);
                }
            }
        }
    }
}

impl Condition<'_> {
    fn holds(&self, paper: &PatternMeta) -> bool {
        let text = |operand: &Operand<'_>| match operand {
            Operand::Text(text) => (*text).to_owned(),
            Operand::Value(call) => call.value(paper, false),
        };
        let left = text(&self.left);
        let Some((sign, right)) = &self.compare else {
            return !left.is_empty();
        };
        let right = text(right);
        let order = match (number(&left), number(&right)) {
            (Some(left), Some(right)) => left.partial_cmp(&right).unwrap_or(Ordering::Equal),
            _ => left.to_lowercase().cmp(&right.to_lowercase()),
        };
        match *sign {
            "==" => order.is_eq(),
            "!=" => order.is_ne(),
            "<=" => order.is_le(),
            ">=" => order.is_ge(),
            "<" => order.is_lt(),
            _ => order.is_gt(),
        }
    }
}

fn number(text: &str) -> Option<f64> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let (whole, part) = text.split_once('.').unwrap_or((text, "0"));
    (digits(whole.strip_prefix(['-', '+']).unwrap_or(whole)) && digits(part)).then(|| text.parse().ok())?
}

impl Call<'_> {
    /// The value without its prefix and suffix. For a name, it has no characters that files cannot have.
    fn value(&self, paper: &PatternMeta, for_name: bool) -> String {
        if self.name == "collectionPath" {
            let names = paper.collection_path.iter().flatten().map(|name| if for_name { sanitize_file_name(name, true) } else { name.clone() });
            return names.filter(|name| !name.is_empty()).collect::<Vec<_>>().join(if for_name { "\u{1}" } else { "/" });
        }
        let mut value = self.raw(paper);
        if self.option("match").is_some() {
            value = self.pattern.as_ref().and_then(|p| p.find(&value)).map(|found| found.as_str().to_owned()).unwrap_or_default();
        } else {
            if let Some(start) = self.number("start") {
                value = value.chars().skip(start).collect();
            }
            if let Some(pattern) = &self.pattern {
                let to = self.option("replaceTo").unwrap_or_default();
                let all = self.option("regexOpts").is_some_and(|options| options.contains('g'));
                let limit = if all { 0 } else { 1 };
                value = if to.contains('$') {
                    pattern.replacen(&value, limit, group_references(to).as_str()).into_owned()
                } else {
                    pattern.replacen(&value, limit, NoExpand(to)).into_owned()
                };
            }
        }
        if for_name {
            value = sanitize_file_name(&value, true);
        }
        if let Some(max) = self.number("truncate") {
            value = truncate_word_boundary(&value, max);
        }
        in_case(value.trim(), self.option("case").unwrap_or_default())
    }

    fn raw(&self, paper: &PatternMeta) -> String {
        match self.name {
            "year" => paper.year.clone(),
            "firstCreator" => paper.creators_summary.clone(),
            "title" if !paper.title.is_empty() => paper.title.clone(),
            "itemType" if self.option("localize") == Some("true") => {
                zn_base::schema_l10n::item_type_label(zn_base::schema_l10n::DEFAULT_LOCALE, &paper.item_type)
            }
            "itemType" => paper.item_type.clone(),
            "citationKey" => paper.citekey.clone().unwrap_or_default(),
            "authors" | "editors" | "creators" => self.creators(paper),
            "authorsCount" | "editorsCount" | "creatorsCount" => {
                creators_of(paper, self.name.trim_end_matches("Count")).count().to_string()
            }
            field => text_of(&paper.data, field)
                .or_else(|| text_of(&paper.data, field_for(&paper.item_type, field)?))
                .unwrap_or_default()
                .to_owned(),
        }
    }

    fn creators(&self, paper: &PatternMeta) -> String {
        let mut names: Vec<String> = creators_of(paper, self.name).map(|creator| self.creator(creator)).collect();
        if let Some(max) = self.option("max").and_then(|max| max.parse::<i32>().ok()) {
            if max.is_negative() {
                // The last ones, beginning with the very last.
                names.reverse();
            }
            names.truncate(max.unsigned_abs() as usize);
        }
        names.retain(|name| !name.is_empty());
        names.join(self.option("join").unwrap_or(", "))
    }

    fn creator(&self, creator: &Value) -> String {
        let initialize = self.option("initialize").unwrap_or_default();
        let part = |text: &str, which: &[&str]| match text.chars().next() {
            Some(first) if which.contains(&initialize) => {
                format!("{}{}", first.to_uppercase(), self.option("initialize-with").unwrap_or("."))
            }
            _ => text.to_owned(),
        };
        let (given, family) = (text_of(creator, "firstName").unwrap_or_default(), text_of(creator, "lastName").unwrap_or_default());
        if family.is_empty() {
            return part(text_of(creator, "name").unwrap_or(given), &["full", "name"]);
        }
        let family = part(family, &["full", "family", "last"]);
        let given = part(given, &["full", "given", "first"]);
        let both = match self.option("name").unwrap_or_default() {
            "given" | "first" => return given,
            "full" | "given-family" | "first-last" => [given, family],
            "full-reversed" | "family-given" | "last-first" => [family, given],
            _ => return family,
        };
        let separator = self.option("name-part-separator").unwrap_or(" ");
        both.into_iter().filter(|name| !name.is_empty()).collect::<Vec<_>>().join(separator)
    }
}

fn text_of<'a>(data: &'a Value, field: &str) -> Option<&'a str> {
    data.get(field).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty())
}

fn creators_of<'a>(paper: &'a PatternMeta, which: &'a str) -> impl Iterator<Item = &'a Value> {
    // The main creators of a film are its directors, for example.
    let main = item_type_schemas()
        .get(&paper.item_type)
        .and_then(|t| t.creator_types.iter().find(|(_, primary)| *primary))
        .map_or("author", |(name, _)| name.as_str());
    paper.data.get("creators").and_then(Value::as_array).into_iter().flatten().filter(move |creator| {
        let kind = creator.get("creatorType").and_then(Value::as_str).unwrap_or_default();
        match which {
            "authors" => kind == main,
            "editors" => matches!(kind, "editor" | "seriesEditor"),
            _ => true,
        }
    })
}

/// `$1` as the regex crate wants it: `${1}`.
fn group_references(to: &str) -> String {
    let mut out = String::new();
    let mut rest = to;
    while let Some((before, after)) = rest.split_once('$') {
        out.push_str(before);
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            out.push_str("$$");
        } else {
            out.push_str(&format!("${{{}}}", &after[..digits]));
        }
        rest = &after[digits..];
    }
    out + rest
}

fn in_case(text: &str, case: &str) -> String {
    let capital = |word: &str| {
        let mut chars = word.chars();
        chars.next().map(|first| first.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
    };
    let words = |separator: &str| {
        // "a - b" becomes "a-b" and not "a---b".
        let text = text.to_lowercase();
        let parts = text.split(separator).map(|part| part.split_whitespace().collect::<Vec<_>>().join(separator));
        parts.collect::<Vec<_>>().join(separator)
    };
    let joined = || text.to_lowercase().split(|c: char| !c.is_alphanumeric()).map(capital).collect::<String>();
    match case {
        "upper" => text.to_uppercase(),
        "lower" => text.to_lowercase(),
        "sentence" => capital(text),
        "title" => {
            const SMALL: [&str; 17] =
                ["a", "an", "and", "as", "at", "but", "by", "for", "from", "in", "nor", "of", "on", "or", "the", "to", "with"];
            let words = text.split(' ').enumerate();
            words.map(|(i, word)| if i > 0 && SMALL.contains(&word) { word.to_owned() } else { capital(word) }).collect::<Vec<_>>().join(" ")
        }
        "hyphen" => words("-"),
        "snake" => words("_"),
        "camel" => {
            let joined = joined();
            let mut chars = joined.chars();
            chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
        }
        "pascal" => joined(),
        _ => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zn_base::traits::SqlBackend;

    use super::*;
    use crate::files::storage::is_windows_reserved_filename;
    use crate::files::zotmoov::{PatternOptions, expand_pattern, validate_pattern};

    fn paper(item_type: &str, last_names: &[&str], fields: Value) -> PatternMeta {
        let creators: Vec<Value> =
            last_names.iter().map(|name| json!({ "creatorType": "author", "firstName": "Ann Bea", "lastName": name })).collect();
        let summary = match last_names {
            [] => String::new(),
            [one] => (*one).to_owned(),
            [one, two] => format!("{one} and {two}"),
            [one, ..] => format!("{one} et al."),
        };
        let mut data = json!({ "creators": creators });
        data.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        PatternMeta {
            item_type: item_type.to_owned(),
            year: "2026".to_owned(),
            creators_summary: summary,
            data,
            collection_path: Some(vec!["Physics".to_owned(), "Atoms/Ions".to_owned()]),
            ..Default::default()
        }
    }

    fn article(last_names: &[&str]) -> PatternMeta {
        let fields = json!({
            "title": "Cold atoms: a review", "publicationTitle": "Journal of Cold Atoms", "journalAbbreviation": "J. Cold At.",
            "volume": "114", "pages": "063110", "url": "https://example.org/a",
        });
        paper("journalArticle", last_names, fields)
    }

    fn name(template: &str, paper: &PatternMeta) -> String {
        assert_eq!(mistake(template), None, "{template}");
        sanitize_file_name(&expand(template, paper), false)
    }

    #[test]
    fn the_default_is_authors_year_and_title() {
        for (authors, expected) in [
            (&[][..], "2026 - Cold atoms a review"),
            (&["Smith"], "Smith - 2026 - Cold atoms a review"),
            (&["Smith", "Jones"], "Smith and Jones - 2026 - Cold atoms a review"),
            (&["Smith", "Jones", "Lee"], "Smith et al. - 2026 - Cold atoms a review"),
        ] {
            assert_eq!(name(DEFAULT_FILE_NAME, &article(authors)), expected);
        }
        let no_title = paper("journalArticle", &["Smith"], json!({}));
        assert_eq!(name(DEFAULT_FILE_NAME, &no_title), "Smith - 2026", "no separator at the end");
        let long = paper("book", &[], json!({ "title": "word ".repeat(40) }));
        assert_eq!(name(DEFAULT_FILE_NAME, &long), format!("2026 - {}", ["word"; 20].join(" ")), "cut after a whole word");
    }

    #[test]
    fn the_last_author_can_be_named() {
        let template = concat!(
            r#"{{ journalAbbreviation suffix=" " }}{{ year suffix=" " }}{{ volume }}{{ pages prefix="(" suffix=")" }} "#,
            r#"{{ authors max="1" }}{{ if authorsCount > 2 }}-[…]{{ endif }}{{ if authorsCount > 1 }}{{ authors max="-1" prefix="-" }}{{ endif }}"#,
        );
        for (authors, expected) in [
            (&["Smith"][..], "J. Cold At. 2026 114(063110) Smith"),
            (&["Smith", "Jones"], "J. Cold At. 2026 114(063110) Smith-Jones"),
            (&["Smith", "Lee", "Stone-Hill"], "J. Cold At. 2026 114(063110) Smith-[…]-Stone-Hill"),
        ] {
            assert_eq!(name(template, &article(authors)), expected);
        }
        let preprint = paper("preprint", &["Smith"], json!({}));
        assert_eq!(name(template, &preprint), "2026 Smith");
        assert_eq!(name(r#"{{ authors max="-2" join="+" }}"#, &article(&["A", "B", "C"])), "C+B");
        assert_eq!(name(r#"{{ authors max="0" }}x"#, &article(&["A"])), "x");
    }

    #[test]
    fn people_and_their_names() {
        let mut film = paper("film", &[], json!({}));
        film.data = json!({ "creators": [
            { "creatorType": "scriptwriter", "firstName": "Will", "lastName": "Writer" },
            { "creatorType": "director", "firstName": "Dora", "lastName": "Director" },
            { "creatorType": "director", "name": "Film Group" },
        ] });
        assert_eq!(name("{{ authors }}", &film), "Director, Film Group", "the main creators of a film");
        assert_eq!(name("{{ creatorsCount }}{{ authorsCount }}{{ editorsCount }}", &film), "320");
        assert_eq!(name(r#"{{ creators max="1" }}"#, &film), "Writer", "the first one of any kind");
        film.data["creators"][1].as_object_mut().unwrap().remove("firstName");
        film.data["creators"][2]["name"] = json!("");
        assert_eq!(name(r#"{{ creators name="given" }}"#, &film), "Will", "nobody leaves a comma behind");
        let one = |options: &str| name(&format!("{{{{ authors {options} }}}}"), &article(&["Smith"]));
        assert_eq!(one(r#"name="given-family""#), "Ann Bea Smith");
        assert_eq!(one(r#"name="given-family" initialize="given""#), "A. Smith");
        assert_eq!(one(r#"name="family-given" initialize="given" initialize-with="" name-part-separator="""#), "SmithA");
        assert_eq!(one(r#"name="full" initialize="full" initialize-with="" name-part-separator="""#), "AS");
        assert_eq!(one(r#"name="given""#), "Ann Bea");
        assert_eq!(one(r#"truncate="1" case="upper""#), "S");
    }

    #[test]
    fn options_change_the_text() {
        let paper = article(&["Smith"]);
        for (template, expected) in [
            (r#"{{ title start="5" }}"#, "atoms a review"),
            (r#"{{ title truncate="14" }}"#, "Cold atoms a"),
            (r#"{{ title truncate="8" }}"#, "Cold ato"),
            (r#"{{ title case="upper" }}"#, "COLD ATOMS A REVIEW"),
            (r#"{{ title case="title" }}"#, "Cold Atoms a Review"),
            (r#"{{ title case="hyphen" }}"#, "cold-atoms-a-review"),
            (r#"{{ title case="snake" }}"#, "cold_atoms_a_review"),
            (r#"{{ title case="camel" }}"#, "coldAtomsAReview"),
            (r#"{{ title case="pascal" }}"#, "ColdAtomsAReview"),
            (r#"{{ title replaceFrom=":.*" replaceTo="" }}"#, "Cold atoms"),
            (r#"{{ title replaceFrom="(COLD) (\w+)" replaceTo="$2-$1$" }}"#, "atoms-Cold$ a review"),
            (r#"{{ title replaceFrom="a" replaceTo="o" }}"#, "Cold otoms a review"),
            (r#"{{ title replaceFrom="a" replaceTo="o" regexOpts="g" }}"#, "Cold otoms o review"),
            (r#"{{ title replaceFrom="COLD" replaceTo="Hot" regexOpts="g" }}"#, "Cold atoms a review"),
            (r#"{{ url match="[a-z]+\.org" }}"#, "example.org"),
            (r#"{{ itemType }} {{ itemType localize="true" }}"#, "journalArticle Journal Article"),
            (r#"{{ "{{ }}" }}{{ '"' }}x"#, "{{ }}x"),
            (r#"{{ volume suffix="-" }}{{ year prefix="-" }}"#, "114-2026"),
            (r#"{{ issue suffix=" - " }}{{ volume prefix=" no. " }}"#, "no. 114"),
            (r#"{{ year }} - {{ issue }}"#, "2026 -"),
            (r#"{{ volume suffix=" - " }}{{ year prefix=", " }}"#, "114 - , 2026"),
            (r#"{{ volume suffix=" - " }}{{ year prefix=" - " }}"#, "114 - 2026"),
            (r#"{{ volume }}{{ year prefix=" - " }}"#, "114 - 2026"),
            (r#"{{ volume suffix="(" }}{{ year prefix="(" }}"#, "114((2026"),
            (r#"{{ publicationTitle case="lower" }}"#, "journal of cold atoms"),
            (r#"{{ publicationTitle case="sentence" }} {{ title replaceFrom="C" replaceTo="c" case="sentence" }}"#, "Journal of Cold Atoms Cold atoms a review"),
            (r#"{{ title start="11" case="title" }}"#, "A Review"),
        ] {
            assert_eq!(name(template, &paper), expected, "{template}");
        }
    }

    #[test]
    fn a_field_has_one_name_for_all_kinds_of_papers() {
        let chapter = paper("bookSection", &[], json!({ "bookTitle": "The Book", "publisher": "House" }));
        assert_eq!(name("{{ publicationTitle }}, {{ bookTitle }}, {{ publisher }}", &chapter), "The Book, The Book, House");
        let thesis = paper("thesis", &[], json!({ "university": "Somewhere" }));
        assert_eq!(name("{{ publisher }}", &thesis), "Somewhere");
    }

    #[test]
    fn conditions_choose_a_part() {
        let paper = article(&["Smith", "Jones"]);
        for (condition, holds) in [
            ("volume", true),
            ("issue", false),
            ("authorsCount == 2", true),
            ("{{ authorsCount >= 10 }}", false),
            ("authorsCount < 10", true),
            ("authorsCount < 2", false),
            ("authorsCount > 2", false),
            ("authorsCount > 1", true),
            ("authorsCount <= 1", false),
            ("authorsCount <= 2", true),
            ("authorsCount <= 3", true),
            ("authorsCount >= 1", true),
            ("authorsCount >= 2", true),
            ("authorsCount >= 3", false),
            ("authorsCount != 2", false),
            ("authorsCount != 1", true),
            ("authorsCount != 3", true),
            // Not numbers, so they are compared as texts.
            ("\"10\" < \"9a\"", true),
            ("\"1.x\" == \"1.0\"", false),
            ("\"\" < \"0\"", true),
            ("\"2.\" == \"2\"", false),
            ("\"1.5e1\" == \"15\"", false),
            ("\".5\" == \"0.5\"", false),
            ("{{ authorsCount }} != \"2.0\"", false),
            ("itemType == 'JOURNALARTICLE'", true),
            ("\"book\" == itemType", false),
            (r#"{{ title match="^cold" }}"#, true),
            (r#"{{ title match="^warm" }} == """#, true),
            (r#"{{ authors max="1" }} == "Smith""#, true),
        ] {
            let template = format!("{{{{ if {condition} }}}}yes{{{{ else }}}}no{{{{ endif }}}}");
            assert_eq!(name(&template, &paper), if holds { "yes" } else { "no" }, "{condition}");
        }
        let nested = "{{if issue}}a{{elseif volume}}b{{if pages}}c{{endif}}{{elseif title}}d{{else}}e{{endif}}f";
        assert_eq!(name(nested, &paper), "bcf");
    }

    #[test]
    fn only_a_slash_of_the_template_makes_a_folder() {
        let mut paper = article(&["Smith/Jones"]);
        let folders = |template: &str, paper: &PatternMeta| expand_pattern(template, paper, &PatternOptions::default());
        assert_eq!(expand(r#"{{ year prefix=" - " }}/{{ volume prefix=" - " }}"#, &paper), "2026\u{1}114", "no separator at the start");
        assert_eq!(folders("{{ authors }}/{{ year }}", &paper), ["SmithJones", "2026"]);
        assert_eq!(folders("{{ collectionPath }}/{{ issue }}/{{ year }}", &paper), ["Physics", "AtomsIons", "2026"]);
        assert_eq!(folders(r#"{{ authors suffix=" - " }}/{{ year suffix="/../" }}"#, &paper), ["SmithJones", "2026"]);
        paper.data["title"] = json!("..");
        assert_eq!(folders("../{{ title }}/{{ year }}", &paper), ["2026"]);
        assert_eq!(name("{{ authors }}/{{ year }}", &paper), "SmithJones 2026");
    }

    #[test]
    fn mistakes_are_explained() {
        for (template, reason) in [
            ("{{ title", "}} is missing"),
            ("{{ }}", "a name is missing in {{ }}"),
            ("{{ title }} }}", "}} without {{"),
            ("{{ autor }}", "unknown name: autor"),
            ("{{ Title }}", "unknown name: Title"),
            (r#"{{ title max="1" }}"#, "title has no option max"),
            (r#"{{ collectionPath case="lower" }}"#, "collectionPath has no option case"),
            (r#"{{ title truncate="ten" }}"#, "this value is not possible: truncate=\"ten\""),
            ("{{ title truncate=10 }}", "truncate needs a value, for example truncate=\"…\""),
            (r#"{{ title prefix="( }}"#, "\" is missing"),
            (r#"{{ title replaceFrom="(" }}"#, "Zinc cannot read this search pattern: ("),
            ("{{ if title }}x", "{{ endif }} is missing"),
            ("x{{ endif }}", "{{ endif }} without {{ if … }}"),
            ("{{ if title }}a{{ else }}b{{ else }}c{{ endif }}", "{{ else }} after {{ else }}"),
            ("{{ if title }}a{{ else }}b{{ elseif year }}c{{ endif }}", "{{ elseif }} after {{ else }}"),
            ("{{ if }}a{{ endif }}", "a condition is not complete"),
            ("{{ if \"a\" }}a{{ endif }}", "\"a\" is not compared with anything"),
            ("{{ if title = \"a\" }}a{{ endif }}", "this is not expected here: = \"a\" }}a{{ "),
            ("{{ title }}{%y}", "{{ … }} and {%…} cannot be used together"),
            ("/{{ title }}", "the pattern must be relative to the storage folder"),
        ] {
            assert_eq!(validate_pattern(template).as_deref(), Some(reason), "{template}");
        }
        assert!(expand("{{ title", &article(&[])).is_empty());
        assert_eq!(mistake(&"x".repeat(2000)), None);
        assert_eq!(mistake(&"x".repeat(2001)).as_deref(), Some("the template is too long"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn any_template_is_a_mistake_or_gives_names_that_files_can_have() {
        const PIECES: [&str; 34] = [
            "{{ ", " }}", "{{", "}}", "if ", "elseif ", "else", "endif", "authors", "authorsCount", "title", "year", "collectionPath",
            " max=\"-1\"", " truncate=\"3\"", " start=\"4\"", " suffix=\" - \"", " prefix=\"../\"", " replaceFrom=\"(.)\"",
            " replaceTo=\"$1/$\"", " case=\"snake\"", " > ", " == ", "\"", "'", "/", "..", "{%a}", "λ ", "1",
            ": * ?", "<b>|", "NUL", " truncate=\"5\"",
        ];
        let mut paper = article(&["Smith", "Łuk/asz", "原子"]);
        paper.data["title"] = json!("CON: a*b? .");
        paper.collection_path = Some(vec!["..".to_owned(), "A/B".to_owned(), "aux".to_owned()]);
        let mut state = 7_u64;
        let mut next = |below: usize| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % below
        };
        let mut good = 0;
        for _ in 0..50_000 {
            let length = 1 + next(12);
            let mut template: String = (0..length).map(|_| PIECES[next(PIECES.len())]).collect();
            if next(2) == 0 {
                template = format!("{{{{ title{template} }}}}");
            }
            good += usize::from(mistake(&template).is_none());
            let mut names = expand_pattern(&template, &paper, &PatternOptions::default());
            names.push(sanitize_file_name(&expand(&template, &paper), false));
            for name in names.iter().filter(|name| !name.is_empty()) {
                let bad = |c: char| c.is_control() || "/\\:*?\"<>|".contains(c);
                assert!(!name.contains(bad) && !name.ends_with(['.', ' ']), "{template} gives {name}");
                assert!(!is_windows_reserved_filename(name), "{template} gives {name}");
            }
        }
        assert!(good > 500, "only {good} templates had no mistake");
    }

    #[test]
    fn a_paper_of_the_library_gives_all_its_fields() {
        let db = crate::db::rusqlite_backend::RusqliteBackend::open_library(":memory:").unwrap();
        let data = json!({
            "title": "Quiet rooms", "pages": "7-9", "extra": "Citation Key: smith2020",
            "creators": [{ "creatorType": "author", "lastName": "Smith" }, { "creatorType": "author", "lastName": "Lee" }],
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified, deleted, library_id)
             VALUES('PAPER111', 'journalArticle', 'Quiet rooms', 'Smith and Lee', 2020, ?, '2020-01-01', '2020-01-01', 0, 1)",
            &[zn_base::traits::SqlValue::Text(data.to_string())],
        )
        .unwrap();
        let named = |pattern: &str| {
            crate::files::zotmoov::pattern_file_name(&db, pattern, Some("PAPER111"), "undefined", false).unwrap().unwrap_or_default()
        };
        assert_eq!(named(DEFAULT_FILE_NAME), "Smith and Lee - 2020 - Quiet rooms");
        assert_eq!(named(r#"{{ citationKey }} {{ pages }} {{ authors max="-1" }}"#), "smith2020 7-9 Lee");
        assert_eq!(named("{%a} {%y}"), "Smith 2020", "the older patterns still work");
    }
}

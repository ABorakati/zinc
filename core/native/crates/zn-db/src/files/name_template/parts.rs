//! A template as a row of parts, which a person can change without knowing the syntax.
//!
//! The template stays what is saved. A part that nobody changed is written back exactly as it was,
//! and a template with something that the parts cannot show is not read at all: see [`TextOnly`].

use super::{Call, Condition, FOLDER, Operand, Parser, Part as Node, Step, is_separator, is_template};

/// Why a template can be changed only as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextOnly {
    /// It has an `if` that is not one of those that [`People`] stands for.
    Condition,
    /// It has an option, or a value for an option, that the parts do not have.
    Option(String),
    /// It is an older pattern such as `{%a}/{%y}`.
    Older,
    /// It has a mistake, or a text in `{{ }}` that makes a folder.
    Other,
}

/// Why a text cannot be put before, after or between parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A `/` makes a folder only as a part of its own.
    Slash,
    /// The syntax has no way to write both `"` and `'` in one text.
    Quotes,
}

pub fn refusal(text: &str) -> Option<Refusal> {
    if text.contains(['/', '\\']) {
        return Some(Refusal::Slash);
    }
    (text.contains('"') && text.contains('\'')).then_some(Refusal::Quotes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub kind: Kind,
    /// At most this many characters.
    pub limit: Option<u32>,
    /// Text that is there only together with the value.
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Text(String),
    /// What follows is in a folder inside the one before.
    Folder,
    /// `firstCreator`: "Smith", "Smith and Jones" or "Smith et al."
    ShortCreators,
    People(People),
    /// The short name of the journal, or the whole name when there is no short one.
    Journal,
    /// A value of the paper, such as its year.
    Field(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct People {
    pub who: Who,
    pub which: Which,
    pub style: NameStyle,
    /// The text between two names.
    pub between: String,
    /// With [`Which::FirstAndLast`], the text for the people who are left out.
    pub left_out: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    /// The authors, or everybody when the paper has no authors, such as the editors of a book.
    AuthorsElseEverybody,
    Authors,
    Editors,
    Everybody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    First,
    Last,
    FirstAndLast,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameStyle {
    /// Smith
    Last,
    /// A. Smith
    Initials,
    /// Ann Smith
    Full,
}

impl Who {
    fn name(self) -> &'static str {
        match self {
            Self::AuthorsElseEverybody | Self::Authors => "authors",
            Self::Editors => "editors",
            Self::Everybody => "creators",
        }
    }
}

impl People {
    pub fn new(which: Which) -> Self {
        Self {
            who: Who::AuthorsElseEverybody,
            which,
            style: NameStyle::Last,
            between: Self::usual_between(which).to_owned(),
            left_out: String::new(),
        }
    }

    pub fn usual_between(which: Which) -> &'static str {
        if which == Which::FirstAndLast { "-" } else { ", " }
    }
}

impl Part {
    pub fn new(kind: Kind) -> Self {
        Self { kind, limit: None, before: String::new(), after: String::new() }
    }

    /// Whether the part can have a text before and after it.
    pub fn has_affixes(&self) -> bool {
        !matches!(self.kind, Kind::Text(_) | Kind::Folder)
    }

    /// Whether the part can be shortened.
    pub fn has_limit(&self) -> bool {
        match &self.kind {
            Kind::Text(_) | Kind::Folder => false,
            Kind::People(people) => people.which != Which::FirstAndLast,
            Kind::Field(name) => name != "collectionPath",
            Kind::ShortCreators | Kind::Journal => true,
        }
    }

    /// The part as a template.
    pub fn template(&self) -> String {
        match &self.kind {
            Kind::Text(text) => literal(text),
            Kind::Folder => "/".to_owned(),
            Kind::ShortCreators => self.call("firstCreator", ""),
            Kind::Field(name) => self.call(name, ""),
            Kind::Journal => format!(
                "{{{{ if journalAbbreviation }}}}{}{{{{ else }}}}{}{{{{ endif }}}}",
                self.call("journalAbbreviation", ""),
                self.call("publicationTitle", ""),
            ),
            Kind::People(people) if people.who == Who::AuthorsElseEverybody => format!(
                "{{{{ if authors }}}}{}{{{{ else }}}}{}{{{{ endif }}}}",
                self.people(people, "authors"),
                self.people(people, "creators"),
            ),
            Kind::People(people) => self.people(people, people.who.name()),
        }
    }

    fn call(&self, name: &str, options: &str) -> String {
        let mut out = format!("{{{{ {name}{options}");
        if let Some(limit) = self.limit.filter(|_| self.has_limit()) {
            out.push_str(&format!(" truncate=\"{limit}\""));
        }
        push_option(&mut out, "prefix", &self.before);
        push_option(&mut out, "suffix", &self.after);
        out.push_str(" }}");
        out
    }

    fn people(&self, people: &People, name: &str) -> String {
        let style = match people.style {
            NameStyle::Last => "",
            NameStyle::Initials => r#" name="given-family" initialize="given""#,
            NameStyle::Full => r#" name="given-family""#,
        };
        let one = |max: &str, before: &str, after: &str| {
            let part = Self { kind: self.kind.clone(), limit: self.limit, before: before.to_owned(), after: after.to_owned() };
            part.call(name, &format!(" max=\"{max}\"{style}"))
        };
        match people.which {
            Which::First => one("1", &self.before, &self.after),
            Which::Last => one("-1", &self.before, &self.after),
            Which::All => {
                let mut options = style.to_owned();
                if people.between != People::usual_between(Which::All) {
                    options.push_str(&format!(" join={}", quoted(&people.between)));
                }
                self.call(name, &options)
            }
            Which::FirstAndLast => {
                let first = one("1", &self.before, "");
                let last = one("-1", &people.between, &self.after);
                let left_out = match people.left_out.as_str() {
                    "" => String::new(),
                    text => format!("{{{{ if {name}Count > 2 }}}}{}{{{{ endif }}}}", literal(text)),
                };
                if self.after.is_empty() {
                    return format!("{first}{left_out}{{{{ if {name}Count > 1 }}}}{last}{{{{ endif }}}}");
                }
                // The text after the names has to follow whoever is the last one.
                let only = one("1", &self.before, &self.after);
                format!("{{{{ if {name}Count > 1 }}}}{first}{left_out}{last}{{{{ else }}}}{only}{{{{ endif }}}}")
            }
        }
    }
}

fn push_option(out: &mut String, name: &str, value: &str) {
    if !value.is_empty() {
        out.push_str(&format!(" {name}={}", quoted(value)));
    }
}

/// [`refusal`] keeps texts with both quotes away.
fn quoted(text: &str) -> String {
    let quote = if text.contains('"') { '\'' } else { '"' };
    format!("{quote}{text}{quote}")
}

/// Text that stays as it is. In `{{ }}` when it could be read as syntax.
fn literal(text: &str) -> String {
    if text.contains(['{', '}', '%']) { format!("{{{{ {} }}}}", quoted(text)) } else { text.to_owned() }
}

/// A part, and how the template wrote it until somebody changes it.
#[derive(Debug, Clone)]
pub struct NamePart {
    part: Part,
    source: Option<String>,
}

impl NamePart {
    pub fn new(part: Part) -> Self {
        Self { part, source: None }
    }

    pub fn get(&self) -> &Part {
        &self.part
    }

    pub fn change(&mut self, change: impl FnOnce(&mut Part)) {
        let before = self.part.clone();
        change(&mut self.part);
        if self.part != before {
            self.source = None;
        }
    }

    fn template(&self) -> String {
        self.source.clone().unwrap_or_else(|| self.part.template())
    }
}

/// Moves a part to another place. The separators, such as " - ", stay where they are, so that a title without one can
/// come to the front.
pub fn move_part(parts: &mut [NamePart], from: usize, to: usize) {
    if from.max(to) >= parts.len() {
        return;
    }
    let range = from.min(to)..=from.max(to);
    let separates = |p: &NamePart| p.part.has_affixes() && is_separator(&p.part.after);
    let mut after: Vec<String> =
        parts[range.clone()].iter().filter(|p| separates(p)).map(|p| p.part.after.clone()).rev().collect();
    if from < to { parts[range.clone()].rotate_left(1) } else { parts[range.clone()].rotate_right(1) }
    for part in parts[range].iter_mut().filter(|p| separates(p)) {
        let after = after.pop().unwrap_or_default();
        part.change(|part| part.after = after);
    }
}

/// Adds a part at the end, with the separator of the other parts before it, or the `usual` one.
pub fn add_part(parts: &mut Vec<NamePart>, part: Part, usual: &str) {
    if part.has_affixes() && parts.last().is_some_and(|last| last.part.has_affixes() && last.part.after.is_empty()) {
        let others = parts.iter().rev().map(|p| &p.part.after).find(|after| !after.is_empty() && is_separator(after));
        let after = others.map_or(usual, String::as_str).to_owned();
        if let Some(last) = parts.last_mut() {
            last.change(|last| last.after = after);
        }
    }
    parts.push(NamePart::new(part));
}

/// The template that the parts stand for. Folders at the start are left out: a name cannot begin with one.
pub fn write(parts: &[NamePart]) -> String {
    let start = parts.iter().position(|p| p.part.kind != Kind::Folder).unwrap_or(parts.len());
    let parts = &parts[start..];
    let out: String = parts.iter().map(NamePart::template).collect();
    // A `{` of a text can now stand before a `{{`.
    let same = read(&out).is_ok_and(|read| read.iter().map(NamePart::get).eq(parts.iter().map(NamePart::get)));
    if same {
        return out;
    }
    let plain = |p: &NamePart| if matches!(p.part.kind, Kind::Text(_)) { p.part.template() } else { p.template() };
    parts.iter().map(plain).collect()
}

/// The parts of a template. [`write`] gives the same template again.
pub fn read(template: &str) -> Result<Vec<NamePart>, TextOnly> {
    if !is_template(template) && template.contains(['{', '}', '%']) {
        return Err(TextOnly::Older);
    }
    let mut parser = Parser { rest: template };
    let (mut nodes, mut sources) = (Vec::new(), Vec::new());
    loop {
        let before = parser.rest;
        match parser.step() {
            Ok(Step::Part(node)) => {
                nodes.push(node);
                sources.push(&before[..before.len() - parser.rest.len()]);
            }
            Ok(Step::End) => break,
            Ok(Step::Word(_)) | Err(_) => return Err(TextOnly::Other),
        }
    }
    let mut parts = Vec::new();
    let mut at = 0;
    while at < nodes.len() {
        if let Node::Text(text) = nodes[at] {
            if sources[at].starts_with("{{") {
                if text.contains(['/', '\\']) {
                    return Err(TextOnly::Other);
                }
                parts.push(NamePart { part: Part::new(Kind::Text(text.to_owned())), source: Some(sources[at].to_owned()) });
            } else {
                parts.extend(text.split_inclusive(['/', '\\']).flat_map(texts));
            }
            at += 1;
            continue;
        }
        let (part, count) = values(&nodes[at..])?;
        parts.push(NamePart { part, source: Some(sources[at..at + count].concat()) });
        at += count;
    }
    Ok(parts)
}

/// A text with at most one folder separator, at its end.
fn texts(text: &str) -> impl Iterator<Item = NamePart> {
    let name = text.trim_end_matches(['/', '\\']);
    let part = |text: &str, kind| (!text.is_empty()).then(|| NamePart { part: Part::new(kind), source: Some(text.to_owned()) });
    [part(name, Kind::Text(name.to_owned())), part(&text[name.len()..], Kind::Folder)].into_iter().flatten()
}

/// The part at the start of `nodes`, and how many of them it takes.
fn values(nodes: &[Node<'_>]) -> Result<(Part, usize), TextOnly> {
    match nodes.first() {
        None | Some(Node::Text(_)) => Err(TextOnly::Other),
        Some(Node::If(branches)) => match branches.as_slice() {
            [(Some(condition), yes), (None, no)] => {
                authors_else_everybody(condition, yes, no)
                    .or_else(|| first_and_last_before_text(condition, yes, no))
                    .or_else(|| journal(condition, yes, no))
            }
            _ => None,
        }
        .map(|part| (part, 1))
        .ok_or(TextOnly::Condition),
        Some(Node::Value(call)) => {
            let part = value(call)?;
            Ok(first_and_last(call.name, &part, &nodes[1..]).unwrap_or((part, 1)))
        }
    }
}

fn journal(condition: &Condition<'_>, yes: &[Node<'_>], no: &[Node<'_>]) -> Option<Part> {
    let Condition { left: Operand::Value(Call { name: "journalAbbreviation", options, .. }), compare: None } = condition else {
        return None;
    };
    let only = |nodes: &[Node<'_>], name| match nodes {
        [Node::Value(call)] if call.name == name => value(call).ok().map(|part| Part { kind: Kind::Journal, ..part }),
        _ => None,
    };
    let (yes, no) = (only(yes, "journalAbbreviation")?, only(no, "publicationTitle")?);
    (options.is_empty() && yes == no).then_some(yes)
}

fn authors_else_everybody(condition: &Condition<'_>, yes: &[Node<'_>], no: &[Node<'_>]) -> Option<Part> {
    let Condition { left: Operand::Value(Call { name: "authors", options, .. }), compare: None } = condition else {
        return None;
    };
    let only = |nodes: &[Node<'_>], who| {
        let (mut part, count) = values(nodes).ok()?;
        let Kind::People(people) = &mut part.kind else { return None };
        let found = std::mem::replace(&mut people.who, Who::AuthorsElseEverybody);
        (found == who && count == nodes.len()).then_some(part)
    };
    let (yes, no) = (only(yes, Who::Authors)?, only(no, Who::Everybody)?);
    (options.is_empty() && yes == no).then_some(yes)
}

/// `{{ authors max="1" }}{{ if authorsCount > 2 }}…{{ endif }}{{ if authorsCount > 1 }}{{ authors max="-1" prefix="-" }}{{ endif }}`
/// after its first call.
fn first_and_last(name: &str, first: &Part, rest: &[Node<'_>]) -> Option<(Part, usize)> {
    let (left_out, count) = left_out(name, rest);
    let Node::If(branches) = rest.get(count)? else { return None };
    let [(Some(condition), last)] = branches.as_slice() else { return None };
    let part = join(name, first, left_out, last)?;
    (more_than(name, "1", condition) && part.after.is_empty()).then_some((part, count + 2))
}

/// As [`first_and_last`], with a text after the names: `{{ if authorsCount > 1 }}…{{ else }}{{ authors max="1" … }}{{ endif }}`.
fn first_and_last_before_text(condition: &Condition<'_>, yes: &[Node<'_>], no: &[Node<'_>]) -> Option<Part> {
    let ([Node::Value(first), rest @ ..], [Node::Value(only)]) = (yes, no) else { return None };
    let (left_out, count) = left_out(first.name, rest);
    let part = join(first.name, &value(first).ok()?, left_out, &rest[count..])?;
    let mut alone = value(only).ok()?;
    let after = std::mem::take(&mut alone.after);
    (only.name == first.name && alone == value(first).ok()? && after == part.after && more_than(first.name, "1", condition))
        .then_some(part)
}

/// The text for the people between the first and the last one, and how many nodes it takes.
fn left_out<'a>(name: &str, nodes: &[Node<'a>]) -> (&'a str, usize) {
    if let Some(Node::If(branches)) = nodes.first()
        && let [(Some(condition), inside)] = branches.as_slice()
        && let [Node::Text(text)] = inside.as_slice()
        && more_than(name, "2", condition)
        && refusal(text).is_none()
    {
        return (text, 1);
    }
    ("", 0)
}

fn join(name: &str, first: &Part, left_out: &str, last: &[Node<'_>]) -> Option<Part> {
    let (between, call) = match last {
        [Node::Value(call)] => (None, call),
        [Node::Text(text), Node::Value(call)] if refusal(text).is_none() => (Some(*text), call),
        _ => return None,
    };
    let last = value(call).ok()?;
    let (Kind::People(one), Kind::People(other)) = (&first.kind, &last.kind) else { return None };
    let fits = call.name == name
        && one.which == Which::First
        && other.which == Which::Last
        && one.style == other.style
        && first.after.is_empty()
        && first.limit.is_none()
        && last.limit.is_none()
        && (between.is_none() || last.before.is_empty());
    let between = between.map_or(last.before, str::to_owned);
    let people = People { which: Which::FirstAndLast, between, left_out: left_out.to_owned(), ..one.clone() };
    fits.then(|| Part { kind: Kind::People(people), limit: None, before: first.before.clone(), after: last.after })
}

/// Whether the condition is `{name}Count > {count}`.
fn more_than(name: &str, count: &str, condition: &Condition<'_>) -> bool {
    matches!(
        condition,
        Condition { left: Operand::Value(call), compare: Some((">", Operand::Text(number))) }
            if *number == count && call.options.is_empty() && call.name.strip_suffix("Count") == Some(name)
    )
}

fn value(call: &Call<'_>) -> Result<Part, TextOnly> {
    let no = |option: &str| TextOnly::Option(option.to_owned());
    let mut part = Part::new(Kind::Folder);
    let (mut max, mut join) = (None, None);
    let (mut name, mut initialize) = (None, None);
    for (at, &(option, text)) in call.options.iter().enumerate() {
        if call.options[..at].iter().any(|(earlier, _)| *earlier == option) {
            return Err(no(option));
        }
        match option {
            "prefix" | "suffix" if text.contains(['/', '\\', FOLDER]) => return Err(no(option)),
            "prefix" => text.clone_into(&mut part.before),
            "suffix" => text.clone_into(&mut part.after),
            "truncate" => part.limit = text.parse().ok(),
            "max" => max = text.parse::<i32>().ok(),
            "join" => join = Some(text),
            "name" => name = Some(text),
            "initialize" => initialize = Some(text),
            "initialize-with" if text == "." => {}
            "name-part-separator" if text == " " => {}
            _ => return Err(no(option)),
        }
    }
    let who = match call.name {
        "authors" => Who::Authors,
        "editors" => Who::Editors,
        "creators" => Who::Everybody,
        "firstCreator" => {
            part.kind = Kind::ShortCreators;
            return Ok(part);
        }
        field => {
            part.kind = Kind::Field(field.to_owned());
            return Ok(part);
        }
    };
    let which = match max {
        None => Which::All,
        Some(1) => Which::First,
        Some(-1) => Which::Last,
        Some(_) => return Err(no("max")),
    };
    let style = match (name, initialize) {
        (None | Some("family" | "last"), None) => NameStyle::Last,
        (Some("given-family" | "full" | "first-last"), None) => NameStyle::Full,
        (Some("given-family" | "full" | "first-last"), Some("given" | "first")) => NameStyle::Initials,
        (_, None) => return Err(no("name")),
        (_, Some(_)) => return Err(no("initialize")),
    };
    let between = join.unwrap_or(People::usual_between(which)).to_owned();
    part.kind = Kind::People(People { who, which, style, between, left_out: String::new() });
    Ok(part)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::{DEFAULT_FILE_NAME, expand, mistake};
    use super::*;
    use crate::files::storage::DEFAULT_AGENT_FOLDER;
    use crate::files::zotmoov::{PatternMeta, PatternOptions, expand_pattern};

    const PAIR_OF_ZOTERO: &str = r#"{{ authors max="1" }}{{ if authorsCount > 2 }}-[…]{{ endif }}{{ if authorsCount > 1 }}{{ authors max="-1" prefix="-" }}{{ endif }}"#;

    fn paper(people: &[(&str, &str)]) -> PatternMeta {
        let creators: Vec<_> =
            people.iter().map(|(kind, name)| json!({ "creatorType": kind, "firstName": "Ann", "lastName": name })).collect();
        PatternMeta {
            item_type: "journalArticle".to_owned(),
            year: "2026".to_owned(),
            title: "Quiet rooms".to_owned(),
            creators_summary: people.first().map(|p| p.1.to_owned()).unwrap_or_default(),
            data: json!({ "creators": creators, "title": "Quiet rooms", "volume": "114" }),
            collection_path: Some(vec!["Physics".to_owned(), "Atoms".to_owned()]),
            ..Default::default()
        }
    }

    fn papers() -> Vec<PatternMeta> {
        let (a, e) = ("author", "editor");
        [
            &[][..],
            &[(a, "Smith")],
            &[(a, "Smith"), (a, "Jones")],
            &[(a, "Smith"), (a, "Lee"), (a, "Jones")],
            &[(e, "Kim")],
            &[(a, "Smith"), (e, "Kim"), (e, "Wu"), (e, "Roe")],
            &[(a, "-Odd"), (a, "Jo/nes")],
        ]
        .map(paper)
        .into()
    }

    fn part(template: &str) -> Part {
        let parts = read(template).unwrap_or_else(|why| panic!("{template}: {why:?}"));
        let [part] = parts.as_slice() else { panic!("{template}: {parts:?}") };
        part.get().clone()
    }

    #[test]
    fn templates_that_the_parts_show_are_written_back_as_they_were() {
        for (template, count) in [
            ("", 0),
            (DEFAULT_FILE_NAME, 3),
            (DEFAULT_AGENT_FOLDER, 4),
            ("AGENTS", 1),
            ("a/b", 3),
            ("{{year}}//{{  title truncate='5' }}\\x", 6),
            (r#"{{ creators max="1" }}/{{ year }}"#, 3),
            ("{{ volume }} ({{ issue }}) {{ DOI }}{{ citationKey }}{{ collectionPath prefix='c' }}{{ authorsCount }}", 8),
            (r#"{{ authors max="-1" name="full" initialize="first" }}"#, 1),
            (r#"{{ editors join=" + " name="given-family" suffix='"' }}"#, 1),
            (r#"{{ authors name="family" initialize-with="." name-part-separator=" " }}"#, 1),
            (PAIR_OF_ZOTERO, 1),
            (r#"{{ year }} {{ authors max="1" }}{{ if authorsCount > 1 }}-{{ authors max="-1" }}{{ endif }}"#, 3),
            (r#"{{ "{{ }}" }}a } b { {{ year }}"#, 3),
            ("100% {{ year }}", 2),
        ] {
            let parts = read(template).unwrap_or_else(|why| panic!("{template}: {why:?}"));
            assert_eq!(parts.len(), count, "{template}: {parts:?}");
            assert_eq!(write(&parts), template);
        }
    }

    #[test]
    fn templates_with_more_than_that_stay_text() {
        let option = |name: &str| TextOnly::Option(name.to_owned());
        for (template, why) in [
            ("{%a}/{%y}", TextOnly::Older),
            ("50%", TextOnly::Older),
            ("{{ if volume }}{{ volume }}{{ endif }}", TextOnly::Condition),
            ("{{ if authors }}{{ authors }}{{ else }}{{ editors }}{{ endif }}", TextOnly::Condition),
            (r#"{{ if authors }}{{ authors }}{{ else }}{{ creators max="1" }}{{ endif }}"#, TextOnly::Condition),
            (r#"{{ authors max="1" }}{{ if authorsCount > 3 }}{{ authors max="-1" prefix="-" }}{{ endif }}"#, TextOnly::Condition),
            (r#"{{ authors max="1" suffix=" " }}{{ if authorsCount > 1 }}{{ authors max="-1" }}{{ endif }}"#, TextOnly::Condition),
            (r#"{{ authors max="1" }}{{ if authorsCount > 1 }}{{ editors max="-1" }}{{ endif }}"#, TextOnly::Condition),
            (r#"{{ authors max="1" }}{{ if editorsCount > 1 }}{{ authors max="-1" }}{{ endif }}"#, TextOnly::Condition),
            (r#"{{ authors max="1" }}{{ if authorsCount > 1 }}/{{ authors max="-1" }}{{ endif }}"#, TextOnly::Condition),
            ("{{ if journalAbbreviation }}{{ journalAbbreviation }}{{ else }}{{ title }}{{ endif }}", TextOnly::Condition),
            (r#"{{ title match="a" }}"#, option("match")),
            (r#"{{ title replaceFrom="a" replaceTo="b" }}"#, option("replaceFrom")),
            (r#"{{ title start="2" }}"#, option("start")),
            (r#"{{ title case="upper" }}"#, option("case")),
            (r#"{{ itemType localize="true" }}"#, option("localize")),
            (r#"{{ authors max="3" }}"#, option("max")),
            (r#"{{ authors name="family-given" }}"#, option("name")),
            (r#"{{ authors name="full" initialize="full" }}"#, option("initialize")),
            (r#"{{ authors name="full" initialize="given" initialize-with="" }}"#, option("initialize-with")),
            (r#"{{ title prefix="/" }}"#, option("prefix")),
            (r#"{{ title suffix="a" suffix="b" }}"#, option("suffix")),
            (r#"{{ "a/b" }}"#, TextOnly::Other),
            ("{{ autor }}", TextOnly::Other),
            ("{{ title", TextOnly::Other),
            ("{{ endif }}", TextOnly::Other),
        ] {
            assert_eq!(read(template).map(|parts| write(&parts)), Err(why), "{template}");
        }
    }

    /// Every combination that the settings offer can be read again, and the text that it gives is the one it promises.
    #[test]
    fn changed_parts_can_be_read_again() {
        let mut people = Vec::new();
        for who in [Who::AuthorsElseEverybody, Who::Authors, Who::Editors, Who::Everybody] {
            for which in [Which::First, Which::Last, Which::FirstAndLast, Which::All] {
                for style in [NameStyle::Last, NameStyle::Initials, NameStyle::Full] {
                    for (between, left_out) in [(", ", ""), ("-", "-[…]"), ("{%", "\"")] {
                        let pair = which == Which::FirstAndLast;
                        // Only what the part uses is written.
                        let between = if pair || which == Which::All { between } else { People::usual_between(which) };
                        let left_out = if pair { left_out } else { "" }.to_owned();
                        people.push(Kind::People(People { who, which, style, between: between.to_owned(), left_out }));
                    }
                }
            }
        }
        people.extend([Kind::ShortCreators, Kind::Journal, Kind::Field("title".to_owned()), Kind::Field("collectionPath".to_owned())]);
        for kind in people {
            for (limit, before, after) in [(None, "", ""), (Some(9), "(", ")"), (None, "'", " - "), (Some(1), "{{", "%")] {
                let mut part = Part { kind: kind.clone(), limit: None, before: before.to_owned(), after: after.to_owned() };
                part.limit = limit.filter(|_| part.has_limit());
                let template = part.template();
                assert_eq!(mistake(&template), None, "{template}");
                assert_eq!(self::part(&template), part, "{template}");
            }
        }
        for text in ["a", "{", "}}", "{%", "50%", "{{ x }}", "\"%"] {
            let part = Part::new(Kind::Text(text.to_owned()));
            assert_eq!(self::part(&part.template()), part, "{text}");
        }
    }

    #[test]
    fn names_of_the_chosen_people() {
        let name = |which, after: &str, paper: &PatternMeta| {
            let mut people = People::new(which);
            people.left_out = if which == Which::FirstAndLast { "-[…]" } else { "" }.to_owned();
            let part = Part { after: after.to_owned(), ..Part::new(Kind::People(people)) };
            expand(&format!("{}x", part.template()), paper)
        };
        let papers = papers();
        for (which, expected) in [
            (Which::First, ["x", "Smith_x", "Smith_x", "Smith_x", "Kim_x", "Smith_x"]),
            (Which::Last, ["x", "Smith_x", "Jones_x", "Jones_x", "Kim_x", "Smith_x"]),
            (Which::FirstAndLast, ["x", "Smith_x", "Smith-Jones_x", "Smith-[…]-Jones_x", "Kim_x", "Smith_x"]),
            (Which::All, ["x", "Smith_x", "Smith, Jones_x", "Smith, Lee, Jones_x", "Kim_x", "Smith_x"]),
        ] {
            for (paper, expected) in papers.iter().zip(expected) {
                assert_eq!(name(which, "_", paper), expected, "{which:?}");
                assert_eq!(name(which, "", paper), expected.replace('_', ""), "{which:?}");
            }
        }
    }

    #[test]
    fn a_journal_without_a_short_name_has_its_whole_name() {
        let template = Part { after: " ".to_owned(), ..Part::new(Kind::Journal) }.template() + "x";
        let mut paper = paper(&[]);
        assert_eq!(expand(&template, &paper), "x");
        paper.data["publicationTitle"] = json!("Physical Review A");
        assert_eq!(expand(&template, &paper), "Physical Review A x");
        paper.data["journalAbbreviation"] = json!("Phys. Rev. A");
        assert_eq!(expand(&template, &paper), "Phys. Rev. A x");
    }

    #[test]
    fn a_change_leaves_the_other_parts_as_they_were() {
        let mut parts = read("{{year}}-{{  title }}").unwrap();
        parts[0].change(|year| year.after = " ".to_owned());
        assert_eq!(write(&parts), r#"{{ year suffix=" " }}-{{  title }}"#);
        parts[2].change(|title| title.limit = None);
        assert_eq!(write(&parts), r#"{{ year suffix=" " }}-{{  title }}"#, "nothing changed");
        parts.swap(0, 2);
        assert_eq!(write(&parts), r#"{{  title }}-{{ year suffix=" " }}"#);

        // A name does not begin with a folder.
        let mut parts = read("{{ year }}/{{ title }}").unwrap();
        parts.remove(0);
        assert_eq!(write(&parts), "{{ title }}");

        // A `{` that comes to stand before `{{` is still only a text.
        let mut parts = read("{{ year }}a{").unwrap();
        parts.swap(0, 1);
        assert_eq!(write(&parts), r#"{{ "a{" }}{{ year }}"#);
        assert_eq!(expand(&write(&parts), &paper(&[])), "a{2026");
    }

    #[test]
    fn separators_stay_in_their_places() {
        let moved = |template: &str, from, to| {
            let mut parts = read(template).unwrap();
            move_part(&mut parts, from, to);
            write(&parts)
        };
        let title_first =
            r#"{{ title truncate="100" suffix=" - " }}{{ firstCreator truncate="50" suffix=" - " }}{{ year }}"#;
        assert_eq!(moved(DEFAULT_FILE_NAME, 2, 0), title_first);
        assert_eq!(moved(title_first, 0, 2), DEFAULT_FILE_NAME);
        assert_eq!(moved(DEFAULT_FILE_NAME, 1, 1), DEFAULT_FILE_NAME);
        assert_eq!(moved(DEFAULT_FILE_NAME, 1, 3), DEFAULT_FILE_NAME, "there is no such place");
        // Brackets belong to their part, and folders are parts of their own.
        assert_eq!(
            moved(r#"{{ volume suffix=" " }}{{ pages prefix="(" suffix=")" }}{{ year }}"#, 1, 0),
            r#"{{ pages prefix="(" suffix=")" }}{{ volume suffix=" " }}{{ year }}"#
        );
        assert_eq!(moved("{{ creators }}/{{ year }}", 0, 2), "{{ year }}{{ creators }}");

        let added = |template: &str, kind| {
            let mut parts = read(template).unwrap();
            add_part(&mut parts, Part::new(kind), " - ");
            write(&parts)
        };
        let year = || Kind::Field("year".to_owned());
        assert_eq!(added("", year()), "{{ year }}");
        assert_eq!(added("{{ title }}", year()), r#"{{ title suffix=" - " }}{{ year }}"#);
        assert_eq!(added(r#"{{ issue suffix="_" }}{{ title }}"#, year()), r#"{{ issue suffix="_" }}{{ title suffix="_" }}{{ year }}"#);
        assert_eq!(added("{{ title }}/", year()), "{{ title }}/{{ year }}");
        assert_eq!(added("{{ title }}", Kind::Folder), "{{ title }}/");
    }

    #[test]
    fn texts_that_the_syntax_cannot_hold_are_refused() {
        for (text, why) in [
            (" - ", None),
            ("\"", None),
            ("'", None),
            ("a/b", Some(Refusal::Slash)),
            ("\\", Some(Refusal::Slash)),
            ("\"'", Some(Refusal::Quotes)),
        ] {
            assert_eq!(refusal(text), why, "{text}");
        }
    }

    /// Random templates are text only, or they come back unchanged. Written anew, they give the same names.
    #[test]
    fn random_templates_survive() {
        const PIECES: [&str; 30] = [
            "{{ year }}", "{{ title truncate=\"5\" }}", "{{ firstCreator suffix=\" - \" }}", "{{ authors max=\"1\" }}",
            "{{ authors max=\"-1\" prefix=\"-\" }}", "{{ if authorsCount > 1 }}", "{{ if authorsCount > 2 }}", "{{ if authors }}",
            "{{ else }}", "{{ endif }}", "{{ endif }}", "-[…]", "{{ creators max=\"1\" }}", "{{ creators }}", "{{ authors }}", "/",
            "\\", " ", "{", "}", "%", "{%a}", "{{ \"{\" }}", "{{ 'a/' }}", "{{", "}}", " - ", "{{ title case=\"upper\" }}", "λ",
            "{{ authors max=\"1\" suffix=\" \" }}",
        ];
        let papers = papers();
        let mut state = 11_u64;
        let mut next = |below: usize| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % below
        };
        let (mut shown, mut pairs) = (0, 0);
        for round in 0..12_000 {
            let template = if round % 4 == 0 {
                // Random pieces seldom make a whole condition.
                let (a, b) = (PIECES[next(4)], PIECES[next(PIECES.len())]);
                format!("{b}{PAIR_OF_ZOTERO}{a}")
            } else {
                (0..1 + next(7)).map(|_| PIECES[next(PIECES.len())]).collect()
            };
            let Ok(mut parts) = read(&template) else { continue };
            assert_eq!(mistake(&template).filter(|_| is_template(&template)), None, "{template}");
            shown += 1;
            pairs += usize::from(parts.iter().any(|p| matches!(&p.part.kind, Kind::People(p) if p.which == Which::FirstAndLast)));
            if !template.starts_with(['/', '\\']) {
                assert_eq!(write(&parts), template);
            }
            parts.iter_mut().for_each(|part| part.source = None);
            let anew = write(&parts);
            for paper in &papers[..6] {
                let folders = |template: &str| expand_pattern(template, paper, &PatternOptions::default());
                assert_eq!(folders(&anew), folders(&template), "{template} written as {anew}");
            }
        }
        assert!(shown > 3_000 && pairs > 500, "{shown} {pairs}");
    }
}

//! Note metadata (`Metadata` in the note editor) and citation text (`formatCitationItem`, `serializeCitationInnerHTML`).
//! The citation code follows the JavaScript closely, including where it would throw, because what it produces before
//! throwing ends up in the saved note.

use super::js;
use super::transform::find_item;
use super::NoteMeta;
use serde_json::Value;

impl NoteMeta {
    /// `Metadata.parseAttributes`: the root div's `data-*` attributes.
    pub fn from_attributes(attrs: &[(String, String)]) -> NoteMeta {
        let mut m = NoteMeta::default();
        for (k, v) in attrs {
            match k.as_str() {
                "data-schema-version" => {
                    if !v.is_empty() {
                        if let Some(n) = js::parse_int(v) {
                            m.schema_version = n;
                        }
                    }
                }
                "data-citation-items" => {
                    if !v.is_empty() {
                        if let Some(Value::Array(a)) = js::decode_object_str(v) {
                            m.citation_items = a;
                        }
                    }
                }
                _ => m.extra_attrs.push((k.clone(), v.clone())),
            }
        }
        m
    }

    /// The shape the note editor's `Metadata.toJSON` gives: `{schemaVersion, citationItems}`.
    pub fn to_json(&self) -> Value {
        serde_json::json!({ "schemaVersion": self.schema_version, "citationItems": self.citation_items })
    }

    pub fn from_json(v: &Value) -> NoteMeta {
        NoteMeta {
            schema_version: v["schemaVersion"].as_i64().unwrap_or(0),
            citation_items: v["citationItems"].as_array().cloned().unwrap_or_default(),
            extra_attrs: vec![],
        }
    }

    /// The `data-citation-items` attribute value, when the note has items.
    pub(crate) fn serialize_items(&self) -> Option<String> {
        (!self.citation_items.is_empty()).then(|| js::encode_uri_component(&js::stringify(&Value::Array(self.citation_items.clone()))))
    }
}

/// `fillCitationItemsWithData` on a deep copy of `citationItems`: Err where JS throws.
fn fill(meta: &NoteMeta, citation_items: &mut Value) -> Result<(), ()> {
    let Value::Array(list) = citation_items else { return Err(()) };
    for ci in list.iter_mut() {
        let uris = ci.get("uris").cloned();
        if let Some(i) = find_item(&meta.citation_items, uris.as_ref())? {
            if let Value::Object(o) = ci {
                match meta.citation_items[i].get("itemData") {
                    Some(d) => {
                        o.insert("itemData".into(), d.clone());
                    }
                    None => {
                        o.shift_remove("itemData");
                    }
                }
            }
        }
    }
    Ok(())
}

const ROMANESQUE: &[(u32, u32)] = &[
    (0x41, 0x5a), (0x61, 0x7a), (0x26, 0x26), (0xe01, 0xe5b), (0xc0, 0x17f), (0x370, 0x3ff), (0x400, 0x52f), (0x590, 0x5d4), (0x5d6, 0x5ff), (0x1f00, 0x1fff), (0x600, 0x6ff),
    (0x200c, 0x200e), (0x218, 0x21b), (0x202a, 0x202e),
];

fn romanesque(c: char) -> bool {
    let u = c as u32;
    u <= 0xffff && ROMANESQUE.iter().any(|(a, b)| u >= *a && u <= *b)
}

fn js_str(v: Option<&Value>) -> Option<String> {
    v.filter(|v| !v.is_null()).map(js::to_string)
}

fn truthy(v: Option<&Value>) -> bool {
    v.is_some_and(js::truthy)
}

/// `formatCitationItem`: None is JS `undefined`; Err where it throws.
pub fn format_citation_item(ci: &Value) -> Result<Option<String>, ()> {
    if ci.is_null() {
        return Err(());
    }
    let item_data = ci.get("itemData");
    let Some(d) = item_data.filter(|v| js::truthy(v)) else { return Ok(Some(String::new())) };
    let mut s: Option<String> = Some(String::new());
    let pick = |a: &Value| -> Result<Option<String>, ()> {
        if a.is_null() {
            return Err(());
        }
        let family = a.get("family");
        if truthy(family) { Ok(js_str(family)) } else { Ok(js_str(a.get("literal"))) }
    };
    if let Some(authors) = d.get("author").filter(|v| js::truthy(v)) {
        if let Value::Array(a) = authors {
            let und = |o: Option<String>| o.unwrap_or_else(|| "undefined".into());
            s = match a.len() {
                1 => pick(&a[0])?,
                2 => {
                    let (x, y) = (pick(&a[0])?, pick(&a[1])?);
                    Some(format!("{} and {}", und(x), und(y)))
                }
                n if n >= 3 => Some(format!("{} et al.", und(pick(&a[0])?))),
                _ => s,
            };
        }
    }
    if s.as_deref().is_none_or(str::is_empty) {
        if let Some(t) = d.get("title").filter(|v| js::truthy(v)) {
            s = Some(format!("\u{201c}{}\u{201d}", js::to_string(t)));
        }
    }
    if let Some(dp) = d.get("issued").filter(|v| js::truthy(v)).and_then(|i| i.get("date-parts")).filter(|v| js::truthy(v)) {
        let first = match dp {
            Value::Array(a) => a.first().cloned(),
            Value::String(t) => t.chars().next().map(|c| Value::String(c.to_string())),
            _ => None,
        };
        if let Some(first) = first.filter(js::truthy) {
            let year = match &first {
                Value::Array(a) => a.first().cloned(),
                Value::String(t) => t.chars().next().map(|c| Value::String(c.to_string())),
                _ => None,
            };
            if let Some(year) = year.filter(js::truthy) {
                let ys = js::to_string(&year);
                let loose_zero = match &year {
                    Value::String(t) => t == "0000",
                    _ => false,
                };
                if !loose_zero {
                    s = Some(format!("{}, {}", s.unwrap_or_else(|| "undefined".into()), ys));
                }
            }
        }
    }
    if let Some(loc) = ci.get("locator").filter(|v| js::truthy(v)) {
        let loc_s = js::to_string(loc);
        let label = match ci.get("label").filter(|v| js::truthy(v)) {
            Some(l) => js::to_string(l),
            None if loc_s.contains(['-', '\u{2013}', ',']) => "pp.".into(),
            None => "p.".into(),
        };
        s = Some(format!("{}, {} {}", s.unwrap_or_else(|| "undefined".into()), label, loc_s));
    }
    if let Some(p) = ci.get("prefix").filter(|v| js::truthy(v)) {
        let ps = js::to_string(p);
        let ends = ps.chars().last().is_some_and(|c| romanesque(c) || matches!(c, '.' | ';' | ':'));
        s = Some(format!("{}{}{}", ps, if ends { " " } else { "" }, s.unwrap_or_else(|| "undefined".into())));
    }
    if let Some(p) = ci.get("suffix").filter(|v| js::truthy(v)) {
        let ps = js::to_string(p);
        let starts = ps.chars().next().is_some_and(romanesque);
        s = Some(format!("{}{}{}", s.unwrap_or_else(|| "undefined".into()), if starts { " " } else { "" }, ps));
    }
    Ok(s)
}

pub enum Inner {
    Text(String),
    /// the `<span class="citation-item">` with its text
    Item(String),
}

/// `serializeCitationInnerHTML`: what is written inside a citation's `<span>`.
pub fn citation_inner(citation: &Value, meta: &NoteMeta) -> Vec<Inner> {
    let mut out = vec![Inner::Text("(".into())];
    let _ = (|| -> Result<(), ()> {
        let mut c = citation.clone();
        let items = c.get_mut("citationItems").ok_or(())?;
        fill(meta, items)?;
        let Value::Array(list) = items else { return Err(()) };
        let n = list.len();
        for (i, ci) in list.iter().enumerate() {
            if ci.get("itemData").is_some_and(js::truthy) {
                let t = format_citation_item(ci)?.ok_or(())?;
                out.push(Inner::Item(t));
                if i != n - 1 {
                    out.push(Inner::Text("; ".into()));
                }
            }
        }
        Ok(())
    })();
    out.push(Inner::Text(")".into()));
    out
}

/// The text shown for a citation node (`attrs` is its attrs object), `"(Smith 2020; Jones et al. 2019)"`.
pub fn citation_label(attrs: &Value, meta: &NoteMeta) -> String {
    let mut parts: Vec<String> = vec![];
    let _ = (|| -> Result<(), ()> {
        let mut c = attrs.get("citation").cloned().unwrap_or(Value::Null);
        let items = match c.get_mut("citationItems") {
            Some(i) if i.is_array() => i,
            _ => return Ok(()),
        };
        // items without data stay unlabelled when the lookup fails
        let _ = fill(meta, items);
        let Value::Array(list) = items else { return Ok(()) };
        for ci in list.iter() {
            if let Some(t) = format_citation_item(ci)? {
                if !t.is_empty() {
                    parts.push(t);
                }
            }
        }
        Ok(())
    })();
    if parts.is_empty() { "(citation)".into() } else { format!("({})", parts.join("; ")) }
}

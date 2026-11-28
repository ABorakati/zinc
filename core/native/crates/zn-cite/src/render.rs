//! Rendering `hayagriva` element trees to HTML, plain text, and RTF.

use std::fmt::Write;

use hayagriva::citationberg::{
    Display, FontStyle, FontVariant, FontWeight, TextDecoration, VerticalAlign,
};
use hayagriva::{BibliographyItem, Elem, ElemChild, ElemChildren, ElemMeta, Formatted, Formatting};

use crate::convert::{
    is_inline_marker, MARK_BOLD_CLOSE, MARK_BOLD_OPEN, MARK_ITALIC_CLOSE, MARK_ITALIC_OPEN,
    MARK_SC_CLOSE, MARK_SC_OPEN, MARK_SUB_CLOSE, MARK_SUB_OPEN, MARK_SUP_CLOSE, MARK_SUP_OPEN,
};

pub const RTF_HEADER: &str =
    "{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Times New Roman;}}\\f0\\fs24 ";

/// Per-item citation modifiers applied during rendering of `ElemMeta::Entry(idx)`.
#[derive(Debug, Clone, Default)]
pub struct CiteItemMod<'a> {
    pub prefix: Option<&'a str>,
    pub suffix: Option<&'a str>,
    pub suppress_author: bool,
}

// ---- HTML rendering ---------------------------------------------------------

pub fn render_citation_html(children: &ElemChildren, mods: &[CiteItemMod<'_>]) -> String {
    let mut out = String::new();
    write_children_html(&mut out, children, mods);
    out
}

pub fn render_bib_entry_html(item: &BibliographyItem) -> String {
    let mut out = String::from("<div class=\"csl-entry\">");
    if let Some(ref ff) = item.first_field {
        out.push_str("<div class=\"csl-left-margin\">");
        write_child_html(&mut out, ff, &[]);
        out.push_str("</div><div class=\"csl-right-inline\">");
        write_children_html(&mut out, &item.content, &[]);
        out.push_str("</div>");
    } else {
        write_children_html(&mut out, &item.content, &[]);
    }
    out.push_str("</div>");
    out
}

pub fn render_bib_body_html(items: &[BibliographyItem]) -> String {
    let mut out = String::from("<div class=\"csl-bib-body\">");
    for item in items {
        out.push_str("\n  ");
        out.push_str(&render_bib_entry_html(item));
    }
    out.push_str("\n</div>");
    out
}

fn write_children_html(out: &mut String, children: &ElemChildren, mods: &[CiteItemMod<'_>]) {
    for child in &children.0 {
        write_child_html(out, child, mods);
    }
}

fn write_child_html(out: &mut String, child: &ElemChild, mods: &[CiteItemMod<'_>]) {
    match child {
        ElemChild::Text(f) => write_formatted_html(out, f),
        ElemChild::Elem(e) => write_elem_html(out, e, mods),
        ElemChild::Markup(m) => push_html_escaped(out, m),
        ElemChild::Link { text, url } => {
            if is_safe_link_scheme(url) {
                out.push_str("<a href=\"");
                push_html_attr_escaped(out, url);
                out.push_str("\">");
                write_formatted_html(out, text);
                out.push_str("</a>");
            } else {
                write_formatted_html(out, text);
            }
        }
        ElemChild::Transparent { .. } => {}
    }
}

fn write_elem_html(out: &mut String, elem: &Elem, mods: &[CiteItemMod<'_>]) {
    let close_div = match elem.display {
        Some(Display::Block) => {
            out.push_str("<div class=\"csl-block\">");
            true
        }
        Some(Display::Indent) => {
            out.push_str("<div class=\"csl-indent\">");
            true
        }
        Some(Display::LeftMargin) => {
            out.push_str("<div class=\"csl-left-margin\">");
            true
        }
        Some(Display::RightInline) => {
            out.push_str("<div class=\"csl-right-inline\">");
            true
        }
        None => false,
    };

    if let Some(ElemMeta::Entry(idx)) = elem.meta {
        if let Some(m) = mods.get(idx) {
            if let Some(pref) = m.prefix.filter(|s| !s.is_empty()) {
                push_html_escaped(out, pref);
            }
            if m.suppress_author {
                let stripped = strip_first_names(&elem.children);
                write_children_html(out, &stripped, mods);
            } else {
                write_children_html(out, &elem.children, mods);
            }
            if let Some(suff) = m.suffix.filter(|s| !s.is_empty()) {
                push_html_escaped(out, suff);
            }
        } else {
            write_children_html(out, &elem.children, mods);
        }
    } else {
        write_children_html(out, &elem.children, mods);
    }

    if close_div {
        out.push_str("</div>");
    }
}

fn write_formatted_html(out: &mut String, f: &Formatted) {
    if f.text.is_empty() {
        return;
    }

    let fmt = f.formatting;
    let is_italic = fmt.font_style == FontStyle::Italic;
    let is_bold = fmt.font_weight == FontWeight::Bold;
    let is_sc = fmt.font_variant == FontVariant::SmallCaps;
    let is_underline = fmt.text_decoration == TextDecoration::Underline;
    let is_sup = fmt.vertical_align == VerticalAlign::Sup;
    let is_sub = fmt.vertical_align == VerticalAlign::Sub;

    if is_italic {
        out.push_str("<i>");
    }
    if is_bold {
        out.push_str("<b>");
    }
    if is_underline {
        out.push_str("<u>");
    }
    if is_sc {
        out.push_str("<span style=\"font-variant:small-caps;\">");
    }
    if is_sup {
        out.push_str("<sup>");
    }
    if is_sub {
        out.push_str("<sub>");
    }

    // Render text, expanding any inline HTML markers carried from CSL-JSON.
    for ch in f.text.chars() {
        match ch {
            MARK_ITALIC_OPEN => {
                if is_italic {
                    out.push_str("<span style=\"font-style:normal;\">");
                } else {
                    out.push_str("<i>");
                }
            }
            MARK_ITALIC_CLOSE => {
                if is_italic {
                    out.push_str("</span>");
                } else {
                    out.push_str("</i>");
                }
            }
            MARK_BOLD_OPEN => out.push_str("<b>"),
            MARK_BOLD_CLOSE => out.push_str("</b>"),
            MARK_SUP_OPEN => out.push_str("<sup>"),
            MARK_SUP_CLOSE => out.push_str("</sup>"),
            MARK_SUB_OPEN => out.push_str("<sub>"),
            MARK_SUB_CLOSE => out.push_str("</sub>"),
            MARK_SC_OPEN => out.push_str("<span style=\"font-variant:small-caps;\">"),
            MARK_SC_CLOSE => out.push_str("</span>"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }

    if is_sub {
        out.push_str("</sub>");
    }
    if is_sup {
        out.push_str("</sup>");
    }
    if is_sc {
        out.push_str("</span>");
    }
    if is_underline {
        out.push_str("</u>");
    }
    if is_bold {
        out.push_str("</b>");
    }
    if is_italic {
        out.push_str("</i>");
    }
}

fn push_html_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        if is_inline_marker(ch) {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

/// Only http, https, ftp and mailto URLs become anchors; anything else renders as plain text.
pub(crate) fn is_safe_link_scheme(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    ["http://", "https://", "ftp://", "mailto:"]
        .iter()
        .any(|p| lower.starts_with(p))
}

fn push_html_attr_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
}

// ---- Plain text rendering ---------------------------------------------------

pub fn render_citation_plain(children: &ElemChildren, mods: &[CiteItemMod<'_>]) -> String {
    let mut out = String::new();
    write_children_plain(&mut out, children, mods);
    out
}

pub fn render_child_plain(child: &ElemChild) -> String {
    let mut out = String::new();
    write_child_plain(&mut out, child, &[]);
    out
}

pub fn render_bib_entry_plain(item: &BibliographyItem) -> String {
    let mut out = String::new();
    if let Some(ref ff) = item.first_field {
        write_child_plain(&mut out, ff, &[]);
        let body = {
            let mut b = String::new();
            write_children_plain(&mut b, &item.content, &[]);
            b
        };
        if !out.is_empty()
            && !out.ends_with(char::is_whitespace)
            && !body.is_empty()
            && !body.starts_with(char::is_whitespace)
        {
            out.push(' ');
        }
        out.push_str(&body);
    } else {
        write_children_plain(&mut out, &item.content, &[]);
    }
    out.trim().to_owned()
}

pub fn render_bib_body_plain(items: &[BibliographyItem]) -> String {
    items
        .iter()
        .map(render_bib_entry_plain)
        .collect::<Vec<_>>()
        .join("\n")
}

fn write_children_plain(out: &mut String, children: &ElemChildren, mods: &[CiteItemMod<'_>]) {
    for child in &children.0 {
        write_child_plain(out, child, mods);
    }
}

fn write_child_plain(out: &mut String, child: &ElemChild, mods: &[CiteItemMod<'_>]) {
    match child {
        ElemChild::Text(f) => push_plain_clean(out, &f.text),
        ElemChild::Elem(e) => write_elem_plain(out, e, mods),
        ElemChild::Markup(m) => push_plain_clean(out, m),
        ElemChild::Link { text, .. } => push_plain_clean(out, &text.text),
        ElemChild::Transparent { .. } => {}
    }
}

fn write_elem_plain(out: &mut String, elem: &Elem, mods: &[CiteItemMod<'_>]) {
    if elem.display == Some(Display::Block) && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }

    if let Some(ElemMeta::Entry(idx)) = elem.meta {
        if let Some(m) = mods.get(idx) {
            if let Some(pref) = m.prefix.filter(|s| !s.is_empty()) {
                push_plain_clean(out, pref);
            }
            if m.suppress_author {
                let stripped = strip_first_names(&elem.children);
                write_children_plain(out, &stripped, mods);
            } else {
                write_children_plain(out, &elem.children, mods);
            }
            if let Some(suff) = m.suffix.filter(|s| !s.is_empty()) {
                push_plain_clean(out, suff);
            }
        } else {
            write_children_plain(out, &elem.children, mods);
        }
    } else {
        write_children_plain(out, &elem.children, mods);
    }

    if elem.display == Some(Display::Block) && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn push_plain_clean(out: &mut String, s: &str) {
    for ch in s.chars() {
        if !is_inline_marker(ch) {
            out.push(ch);
        }
    }
}

// ---- RTF rendering ----------------------------------------------------------

pub fn render_citation_rtf(children: &ElemChildren, mods: &[CiteItemMod<'_>]) -> String {
    let mut out = String::new();
    write_children_rtf(&mut out, children, mods);
    out
}

pub fn render_bib_body_rtf(items: &[BibliographyItem]) -> String {
    let mut out = String::from(RTF_HEADER);
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push_str("\\par\n");
        }
        write_bib_entry_rtf(&mut out, item);
    }
    out.push('}');
    out
}

fn write_bib_entry_rtf(out: &mut String, item: &BibliographyItem) {
    if let Some(ref ff) = item.first_field {
        let ff_plain = render_child_plain(ff);
        let body_plain = render_citation_plain(&item.content, &[]);
        write_child_rtf(out, ff, &[]);
        if !ff_plain.is_empty()
            && !ff_plain.ends_with(char::is_whitespace)
            && !body_plain.is_empty()
            && !body_plain.starts_with(char::is_whitespace)
        {
            out.push(' ');
        }
        write_children_rtf(out, &item.content, &[]);
    } else {
        write_children_rtf(out, &item.content, &[]);
    }
}

fn write_children_rtf(out: &mut String, children: &ElemChildren, mods: &[CiteItemMod<'_>]) {
    for child in &children.0 {
        write_child_rtf(out, child, mods);
    }
}

fn write_child_rtf(out: &mut String, child: &ElemChild, mods: &[CiteItemMod<'_>]) {
    match child {
        ElemChild::Text(f) => write_formatted_rtf(out, f),
        ElemChild::Elem(e) => write_elem_rtf(out, e, mods),
        ElemChild::Markup(m) => push_rtf_escaped(out, m),
        ElemChild::Link { text, .. } => write_formatted_rtf(out, text),
        ElemChild::Transparent { .. } => {}
    }
}

fn write_elem_rtf(out: &mut String, elem: &Elem, mods: &[CiteItemMod<'_>]) {
    if elem.display == Some(Display::Block) && !out.is_empty() {
        out.push_str("\\line ");
    }

    if let Some(ElemMeta::Entry(idx)) = elem.meta {
        if let Some(m) = mods.get(idx) {
            if let Some(pref) = m.prefix.filter(|s| !s.is_empty()) {
                push_rtf_escaped(out, pref);
            }
            if m.suppress_author {
                let stripped = strip_first_names(&elem.children);
                write_children_rtf(out, &stripped, mods);
            } else {
                write_children_rtf(out, &elem.children, mods);
            }
            if let Some(suff) = m.suffix.filter(|s| !s.is_empty()) {
                push_rtf_escaped(out, suff);
            }
        } else {
            write_children_rtf(out, &elem.children, mods);
        }
    } else {
        write_children_rtf(out, &elem.children, mods);
    }
}

fn write_formatted_rtf(out: &mut String, f: &Formatted) {
    if f.text.is_empty() {
        return;
    }
    let fmt = f.formatting;
    let is_italic = fmt.font_style == FontStyle::Italic;
    let is_bold = fmt.font_weight == FontWeight::Bold;
    let is_sc = fmt.font_variant == FontVariant::SmallCaps;
    let is_underline = fmt.text_decoration == TextDecoration::Underline;
    let is_sup = fmt.vertical_align == VerticalAlign::Sup;
    let is_sub = fmt.vertical_align == VerticalAlign::Sub;

    if is_italic {
        out.push_str("\\i ");
    }
    if is_bold {
        out.push_str("\\b ");
    }
    if is_underline {
        out.push_str("\\ul ");
    }
    if is_sc {
        out.push_str("\\scaps ");
    }
    if is_sup {
        out.push_str("\\super ");
    }
    if is_sub {
        out.push_str("\\sub ");
    }

    for ch in f.text.chars() {
        match ch {
            MARK_ITALIC_OPEN => {
                if is_italic {
                    out.push_str("\\i0 ");
                } else {
                    out.push_str("\\i ");
                }
            }
            MARK_ITALIC_CLOSE => {
                if is_italic {
                    out.push_str("\\i ");
                } else {
                    out.push_str("\\i0 ");
                }
            }
            MARK_BOLD_OPEN => out.push_str("\\b "),
            MARK_BOLD_CLOSE => out.push_str("\\b0 "),
            MARK_SUP_OPEN => out.push_str("\\super "),
            MARK_SUP_CLOSE => out.push_str("\\nosupersub "),
            MARK_SUB_OPEN => out.push_str("\\sub "),
            MARK_SUB_CLOSE => out.push_str("\\nosupersub "),
            MARK_SC_OPEN => out.push_str("\\scaps "),
            MARK_SC_CLOSE => out.push_str("\\scaps0 "),
            other => push_rtf_char(out, other),
        }
    }

    if is_sub || is_sup {
        out.push_str("\\nosupersub ");
    }
    if is_sc {
        out.push_str("\\scaps0 ");
    }
    if is_underline {
        out.push_str("\\ulnone ");
    }
    if is_bold {
        out.push_str("\\b0 ");
    }
    if is_italic {
        out.push_str("\\i0 ");
    }
}

fn push_rtf_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        if !is_inline_marker(ch) {
            push_rtf_char(out, ch);
        }
    }
}

fn push_rtf_char(out: &mut String, ch: char) {
    match ch {
        '\\' => out.push_str("\\\\"),
        '{' => out.push_str("\\{"),
        '}' => out.push_str("\\}"),
        '\n' => out.push_str("\\line "),
        '\r' => {}
        '\t' => out.push_str("\\tab "),
        c if (c as u32) > 127 => {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                let signed = *unit as i16;
                let _ = write!(out, "\\u{signed}?");
            }
        }
        c => out.push(c),
    }
}

// ---- suppress-author helper -------------------------------------------------

/// Remove the first `ElemMeta::Names` subtree (and any immediately following separator such as
/// `, `, `; `, `: `, or whitespace) from a rendered citation item's children.
fn strip_first_names(children: &ElemChildren) -> ElemChildren {
    let mut removed = false;
    let mut trim_next = false;
    let out = strip_names_inner(&children.0, &mut removed, &mut trim_next);
    ElemChildren(out)
}

fn strip_names_inner(
    children: &[ElemChild],
    removed: &mut bool,
    trim_next: &mut bool,
) -> Vec<ElemChild> {
    let mut out = Vec::with_capacity(children.len());
    for child in children {
        match child {
            ElemChild::Elem(e) if !*removed && e.meta == Some(ElemMeta::Names) => {
                *removed = true;
                *trim_next = true;
            }
            ElemChild::Elem(e) if !*removed || *trim_next => {
                let sub = strip_names_inner(&e.children.0, removed, trim_next);
                if !sub.is_empty() {
                    out.push(ElemChild::Elem(Elem {
                        children: ElemChildren(sub),
                        display: e.display,
                        meta: e.meta,
                    }));
                }
            }
            ElemChild::Text(t) if *trim_next => {
                let trimmed = trim_leading_author_sep(&t.text);
                if !trimmed.is_empty() {
                    *trim_next = false;
                    out.push(ElemChild::Text(Formatted {
                        text: trimmed.to_owned(),
                        formatting: t.formatting,
                    }));
                }
            }
            other => {
                if *trim_next {
                    *trim_next = false;
                }
                out.push(other.clone());
            }
        }
    }
    out
}

fn trim_leading_author_sep(s: &str) -> &str {
    s.trim_start_matches(|c: char| c == ',' || c == ';' || c == ':' || c.is_whitespace())
}

#[allow(dead_code)]
fn _formatting_is_default(f: &Formatting) -> bool {
    *f == Formatting::default()
}

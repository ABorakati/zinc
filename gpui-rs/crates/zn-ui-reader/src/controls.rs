//! Reader controls: scroll modes, spreads, fit, zoom/navigation keys, position
//! memory, page operations written into the PDF file, and printing.
//!
//! These are the behaviours of the old reader's View menu and keyboard handling
//! (`gpui-ui/src/reader/core/layout.ts`, `layoutui.tsx`, `pageops.ts`,
//! `Reader.tsx`), kept in pure functions so the reader view only wires them up.
//!
//! ## Scroll modes (View menu; default in Settings › Reader)
//! * vertical: one unit per row, rows stacked downwards (the default).
//! * horizontal: one unit per column, columns side by side, scrolled sideways.
//! * wrapped: as many units per row as fit the viewport width.
//! A unit is one page, or with spreads two facing pages: odd pairs pages 1+2,
//! 3+4, …; even keeps page 1 alone and pairs 2+3, 4+5, ….
//!
//! ## Page operations write the PDF FILE, as Zotero does
//! Rotate and Delete Pages edit the document itself, not just the view. A rotate
//! adds quarter turns clockwise to each page's `/Rotate`; a delete removes the
//! pages from the page tree. Both append an incremental update to the original
//! bytes (the original bytes are preserved verbatim, so fonts and images are
//! untouched), then replace the file atomically through a temporary file in the
//! same folder. The caller asks for confirmation and keeps a backup first.

use std::collections::HashSet;

#[cfg(not(target_arch = "wasm32"))]
use std::io::Write as _;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use hayro::hayro_syntax::object::{Array, Dict, Name, ObjRef, ObjectIdentifier};
use hayro::hayro_syntax::page::Rotation;
use hayro::hayro_syntax::Pdf;

// ------------------------------------------------------------------------------------------------
// 1. Scroll modes and spreads
// ------------------------------------------------------------------------------------------------

/// Page scroll mode, as in the old reader's View menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollMode {
    /// One page (or spread) per row, stacked downwards (the default).
    #[default]
    Vertical,
    /// One page (or spread) per column, columns side by side, scrolled sideways.
    Horizontal,
    /// As many pages (or spreads) per row as fit the viewport width.
    Wrapped,
}

impl ScrollMode {
    /// Parse a stored preference (`"vertical"` | `"horizontal"` | `"wrapped"`).
    pub fn from_pref(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "horizontal" => Self::Horizontal,
            "wrapped" => Self::Wrapped,
            _ => Self::Vertical,
        }
    }

    /// The preference value stored in `reader_sessions.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vertical => "vertical",
            Self::Horizontal => "horizontal",
            Self::Wrapped => "wrapped",
        }
    }

    /// Plain-language menu label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Vertical => "Vertical",
            Self::Horizontal => "Horizontal",
            Self::Wrapped => "Wrapped",
        }
    }

    /// Whether pages scroll sideways.
    pub fn is_horizontal(self) -> bool {
        matches!(self, Self::Horizontal)
    }
}

/// Page spreads, as in the old reader's View menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpreadMode {
    /// One page per unit.
    #[default]
    None,
    /// Pages 1+2, 3+4, … face each other; page 1 is on the right.
    Odd,
    /// Page 1 stands alone, then 2+3, 4+5, … face each other.
    Even,
}

impl SpreadMode {
    /// Parse a stored preference (`"none"` | `"odd"` | `"even"`).
    pub fn from_pref(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "odd" | "spread" => Self::Odd,
            "even" => Self::Even,
            _ => Self::None,
        }
    }

    /// The preference value stored in `reader_sessions.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Odd => "odd",
            Self::Even => "even",
        }
    }

    /// Plain-language menu label.
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Odd => "Odd",
            Self::Even => "Even",
        }
    }

    /// Whether two pages face each other.
    pub fn is_two_up(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// First page index (0-based) of every unit: one page, or two facing pages.
pub fn unit_starts(n: usize, spread: SpreadMode) -> Vec<usize> {
    let mut starts = Vec::with_capacity(n.div_ceil(2).max(1));
    match spread {
        SpreadMode::None => starts.extend(0..n),
        SpreadMode::Odd => {
            let mut i = 0;
            while i < n {
                starts.push(i);
                i += 2;
            }
        }
        SpreadMode::Even => {
            if n > 0 {
                starts.push(0);
            }
            let mut i = 1;
            while i < n {
                starts.push(i);
                i += 2;
            }
        }
    }
    starts
}

/// The unit (start, end) that contains page `page` (0-based).
pub fn unit_of(n: usize, spread: SpreadMode, page: usize) -> (usize, usize) {
    let starts = unit_starts(n, spread);
    if starts.is_empty() {
        return (0, 0);
    }
    let page = page.min(n.saturating_sub(1));
    let mut k = 0usize;
    while k + 1 < starts.len() && starts[k + 1] <= page {
        k += 1;
    }
    let end = starts.get(k + 1).copied().unwrap_or(n);
    (starts[k], end)
}

// ------------------------------------------------------------------------------------------------
// 2. Layout (positions of every page along the scroll axis)
// ------------------------------------------------------------------------------------------------

/// Where every page sits in the reader's virtualised page list.
#[derive(Debug, Clone, Default)]
pub struct ReaderLayout {
    pub scroll: ScrollMode,
    pub spread: SpreadMode,
    /// Display page indexes of each row (vertical / wrapped: a row of pages;
    /// horizontal: a column of pages), in reading order.
    pub rows: Vec<Vec<usize>>,
    /// Scroll-axis start of every row's content (the first one sits after the
    /// outer padding), then the layout's total length as a last entry. The scroll
    /// axis is vertical for vertical and wrapped scrolling, sideways for horizontal.
    pub starts: Vec<f32>,
    /// Scroll-axis extent of every row's content; padding and gaps excluded.
    pub extents: Vec<f32>,
    /// Sideways offset of every page inside its row (a spread's second page
    /// follows the first plus the spread gap).
    pub page_main: Vec<f32>,
    /// Vertical offset of every page inside its row, centring shorter pages
    /// against the tallest page (of the row; of the whole layout when scrolling sideways).
    pub page_cross: Vec<f32>,
    /// The layout's scroll-axis length, outer padding included at both ends.
    pub total: f32,
    /// Widest row (vertical / wrapped) or tallest column (horizontal).
    pub max_cross: f32,
}

/// Build the reader's page layout.
///
/// * `page_w` / `page_h` are the displayed page sizes in css px (zoom and page
///   rotation applied), by raw page index.
/// * `view_w` is the viewport width in css px (wrapped mode packs rows to it).
/// * `pad` surrounds the whole layout, `gap` separates rows, `spread_gap`
///   separates the two pages of a spread.
#[allow(clippy::too_many_arguments)]
pub fn build_layout(
    n: usize,
    scroll: ScrollMode,
    spread: SpreadMode,
    view_w: f32,
    pad: f32,
    gap: f32,
    spread_gap: f32,
    raw_page: impl Fn(usize) -> usize,
    page_w: impl Fn(usize) -> f32,
    page_h: impl Fn(usize) -> f32,
) -> ReaderLayout {
    let mut layout = ReaderLayout {
        scroll,
        spread,
        ..ReaderLayout::default()
    };
    if n == 0 {
        return layout;
    }
    let starts_unit = unit_starts(n, spread);
    let mut units: Vec<(usize, usize, f32)> = Vec::with_capacity(starts_unit.len());
    for (k, &a) in starts_unit.iter().enumerate() {
        let b = starts_unit.get(k + 1).copied().unwrap_or(n);
        let mut w = 0.0f32;
        for i in a..b {
            w += page_w(raw_page(i)) + if i > a { spread_gap } else { 0.0 };
        }
        units.push((a, b, w));
    }

    // Rows as runs of units: [first unit, end unit).
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if scroll == ScrollMode::Wrapped {
        let avail = (view_w - pad * 2.0).max(1.0);
        let mut a = 0usize;
        let mut cur = 0.0f32;
        for k in 0..units.len() {
            let add = (if k > a { gap } else { 0.0 }) + units[k].2;
            if k > a && cur + add > avail + 0.5 {
                runs.push((a, k));
                a = k;
                cur = units[k].2;
            } else {
                cur += add;
            }
        }
        runs.push((a, units.len()));
    } else {
        for k in 0..units.len() {
            runs.push((k, k + 1));
        }
    }

    let rows = runs.len();
    let horizontal = scroll == ScrollMode::Horizontal;
    layout.page_main = vec![0.0; n];
    layout.page_cross = vec![0.0; n];
    layout.starts = vec![0.0; rows + 1];
    layout.extents = vec![0.0; rows];

    // Pass 1: each row's pages along the row, and its width and tallest page.
    // `x` is the position along the row (always sideways); the scroll axis is
    // the row's height for vertical and wrapped scrolling, its width for
    // horizontal scrolling.
    let mut row_sizes: Vec<(f32, f32)> = Vec::with_capacity(rows);
    for &(ka, kb) in &runs {
        let mut x = 0.0f32;
        let mut tallest = 0.0f32;
        let mut row_pages: Vec<usize> = Vec::new();
        for k in ka..kb {
            let (ua, ub, _) = units[k];
            if k > ka {
                x += gap;
            }
            for i in ua..ub {
                if i > ua {
                    x += spread_gap;
                }
                let raw = raw_page(i);
                let w = page_w(raw).max(1.0);
                let h = page_h(raw).max(1.0);
                layout.page_main[i] = x;
                row_pages.push(i);
                x += w;
                tallest = tallest.max(h);
            }
        }
        row_sizes.push((x, tallest));
        layout.rows.push(row_pages);
    }

    // Cross axis: the widest row (vertical, wrapped) or the tallest column
    // (horizontal).
    layout.max_cross = row_sizes
        .iter()
        .map(|&(w, h)| if horizontal { h } else { w })
        .fold(0.0f32, f32::max);

    // Pass 2: stack the rows along the scroll axis and centre shorter pages
    // against the tallest page (of their row, or of the whole layout when
    // scrolling sideways, where every column shares one baseline).
    let mut main = pad;
    for (r, &(row_w, row_h)) in row_sizes.iter().enumerate() {
        let extent = if horizontal { row_w } else { row_h };
        let reference = if horizontal { layout.max_cross } else { row_h };
        for &i in &layout.rows[r] {
            let h = page_h(raw_page(i)).max(1.0);
            layout.page_cross[i] = ((reference - h) / 2.0).max(0.0);
        }
        layout.starts[r] = main;
        layout.extents[r] = extent;
        main += extent;
        if r + 1 < rows {
            main += gap;
        }
    }
    layout.total = main + pad;
    layout.starts[rows] = layout.total;
    layout
}

impl ReaderLayout {
    /// The row whose main-axis range contains `main` (clamped to the layout).
    pub fn row_at(&self, main: f32) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        let mut r = 0usize;
        while r + 1 < self.rows.len() && main >= self.starts[r + 1] {
            r += 1;
        }
        r
    }

    /// Main-axis distance of the row holding `page` (0 when missing).
    pub fn start_of_page(&self, page: usize) -> f32 {
        for (r, row) in self.rows.iter().enumerate() {
            if row.contains(&page) {
                return self.starts[r];
            }
        }
        0.0
    }
}

// ------------------------------------------------------------------------------------------------
// 3. Fit and navigation keys
// ------------------------------------------------------------------------------------------------

/// Zoom preset chosen from the toolbar or the View menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Every page fits the viewer width.
    Width,
    /// A whole page (or spread) is visible.
    Page,
    /// Actual size (100%).
    Actual,
}

/// A reader key, resolved from a keystroke for `on_key_down`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderKey {
    /// Scroll forward / back by 90% of the viewport (Space, Shift+Space, PageUp, PageDown).
    ScrollPages(isize),
    /// Scroll by a small step (arrows).
    ScrollStep(isize),
    /// First / last row (Home, End).
    FirstRow,
    LastRow,
    /// Next / previous page or spread (Alt+Up / Alt+Down, PgUp / PgDn fallback).
    StepPage(isize),
    /// Ctrl/Cmd with +, =, -, 0 (zoom in, zoom out, fit width).
    ZoomIn,
    ZoomOut,
    FitWidth,
    /// Ctrl/Cmd with [ or ] (all pages; Shift: the current page only).
    RotateDoc(i16),
    RotatePage(i16),
    /// Ctrl/Cmd+G, Ctrl/Cmd+Shift+G (next / previous page).
    NextPage,
    PreviousPage,
    /// Ctrl/Cmd+P.
    Print,
    /// Ctrl/Cmd+C (copy the selection).
    Copy,
}

/// Resolve a keystroke into a reader key, or `None` when it is not a reader key.
///
/// `mods` carries Ctrl or Cmd, Shift and Alt. The caller handles find and the
/// Reading View first, so this only covers navigation, zoom and page operations.
pub fn reader_key(key: &str, ctrl: bool, shift: bool, alt: bool) -> Option<ReaderKey> {
    let k = key.to_ascii_lowercase();
    if ctrl {
        return match k.as_str() {
            "=" | "+" | "plus" | "equals" => Some(ReaderKey::ZoomIn),
            "-" | "minus" | "_" => Some(ReaderKey::ZoomOut),
            "0" => Some(ReaderKey::FitWidth),
            "]" => Some(if shift {
                ReaderKey::RotatePage(90)
            } else {
                ReaderKey::RotateDoc(90)
            }),
            "[" => Some(if shift {
                ReaderKey::RotatePage(-90)
            } else {
                ReaderKey::RotateDoc(-90)
            }),
            "g" => Some(if shift {
                ReaderKey::PreviousPage
            } else {
                ReaderKey::NextPage
            }),
            "p" => Some(ReaderKey::Print),
            "c" => Some(ReaderKey::Copy),
            _ => None,
        };
    }
    if alt {
        return match k.as_str() {
            "up" => Some(ReaderKey::StepPage(-1)),
            "down" => Some(ReaderKey::StepPage(1)),
            _ => None,
        };
    }
    match k.as_str() {
        "+" | "=" | "plus" | "equals" => Some(ReaderKey::ZoomIn),
        "-" | "minus" | "_" => Some(ReaderKey::ZoomOut),
        "space" => Some(ReaderKey::ScrollPages(if shift { -1 } else { 1 })),
        "pagedown" => Some(ReaderKey::ScrollPages(1)),
        "pageup" => Some(ReaderKey::ScrollPages(-1)),
        "home" => Some(ReaderKey::FirstRow),
        "end" => Some(ReaderKey::LastRow),
        "down" => Some(ReaderKey::ScrollStep(1)),
        "up" => Some(ReaderKey::ScrollStep(-1)),
        "right" => Some(ReaderKey::ScrollStep(1)),
        "left" => Some(ReaderKey::ScrollStep(-1)),
        _ => None,
    }
}

// ------------------------------------------------------------------------------------------------
// 4. Page operations written into the PDF file
// ------------------------------------------------------------------------------------------------

/// The page's own rotation in degrees, from its `/Rotate` entry.
pub fn page_rotation_degrees(pdf: &Pdf, page_index: usize) -> u16 {
    match pdf.pages().get(page_index).map(|p| p.rotation()) {
        Some(Rotation::Horizontal) => 90,
        Some(Rotation::Flipped) => 180,
        Some(Rotation::FlippedHorizontal) => 270,
        _ => 0,
    }
}

/// Every page's own rotation in degrees, or `None` when the PDF cannot be read.
pub fn pdf_page_rotations(bytes: &[u8]) -> Option<Vec<u16>> {
    let pdf = Pdf::new(std::sync::Arc::new(bytes.to_vec())).ok()?;
    Some(
        (0..pdf.pages().len())
            .map(|i| page_rotation_degrees(&pdf, i))
            .collect(),
    )
}

/// The PDF's page count, or `None` when the file cannot be read.
pub fn pdf_page_count(bytes: &[u8]) -> Option<usize> {
    let pdf = Pdf::new(std::sync::Arc::new(bytes.to_vec())).ok()?;
    Some(pdf.pages().len())
}

fn root_identifier(pdf: &Pdf) -> ObjectIdentifier {
    pdf.xref().root_id()
}

/// Every page's indirect object reference, in display order.
fn page_refs(pdf: &Pdf) -> Result<Vec<ObjRef>, String> {
    let mut out = Vec::with_capacity(pdf.pages().len());
    for (i, page) in pdf.pages().iter().enumerate() {
        let id = page
            .raw()
            .obj_id()
            .ok_or_else(|| format!("page {} is not an indirect object", i + 1))?;
        out.push(id.into());
    }
    if out.is_empty() {
        return Err("the PDF has no pages".to_owned());
    }
    Ok(out)
}

/// One dictionary entry, key and serialized value, in document order.
type DictEntry = (String, String);

fn dict_entries(dict: &Dict<'_>) -> Vec<DictEntry> {
    dict.entries()
        .map(|(key, value)| (key.as_str().to_owned(), value.to_string()))
        .collect()
}

fn serialize_dict(entries: &[DictEntry]) -> String {
    let mut out = String::with_capacity(entries.len() * 24 + 4);
    out.push_str("<<");
    for (key, value) in entries {
        out.push('/');
        out.push_str(key);
        out.push(' ');
        out.push_str(value);
        out.push('\n');
    }
    out.push_str(">>");
    out
}

fn set_entry(entries: &mut Vec<DictEntry>, key: &str, value: Option<String>) {
    entries.retain(|(k, _)| k != key);
    if let Some(value) = value {
        entries.push((key.to_owned(), value));
    }
}

fn get_int(dict: &Dict<'_>, key: &[u8]) -> Option<i64> {
    dict.get::<i32>(key).map(i64::from)
}

/// The start offset of the file's last cross-reference section, from `startxref`.
fn last_startxref(bytes: &[u8]) -> Option<usize> {
    let needle = b"startxref";
    let mut i = bytes.len();
    let mut found = None;
    while i >= needle.len() {
        if &bytes[i - needle.len()..i] == needle {
            found = Some(i - needle.len());
            break;
        }
        i -= 1;
    }
    let tail = std::str::from_utf8(&bytes[found?..]).ok()?;
    let rest = tail.strip_prefix("startxref")?;
    rest.split_whitespace().next()?.parse::<usize>().ok()
}

/// Highest object number defined in `bytes` (`N G obj`), so the incremental
/// update's `/Size` always covers the whole file, even objects it leaves alone.
fn max_object_number(bytes: &[u8]) -> u32 {
    let mut max = 0u32;
    let mut last_number: Option<u32> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if let Ok(n) = std::str::from_utf8(&bytes[start..i])
                    .unwrap_or("")
                    .parse::<u32>()
                {
                    last_number = Some(n);
                }
            }
            b'%' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                // Skip literal strings, so "obj" inside them is never an object header.
                let mut depth = 1usize;
                i += 1;
                while i < bytes.len() && depth > 0 {
                    match bytes[i] {
                        b'\\' => i += 1,
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                last_number = None;
            }
            b'o' if bytes.len() >= i + 3 && &bytes[i..i + 3] == b"obj" => {
                if let Some(n) = last_number.take() {
                    max = max.max(n);
                }
                i += 3;
            }
            _ => {
                if !bytes[i].is_ascii_whitespace() {
                    last_number = None;
                }
                i += 1;
            }
        }
    }
    max
}

/// Append `objects` (object number, generation, serialized body) to `bytes` as
/// one incremental update whose `/Prev` points at the existing cross-reference
/// section. The original bytes stay verbatim, so fonts, images and everything
/// else are preserved exactly.
fn append_incremental_update(
    bytes: &[u8],
    root: ObjectIdentifier,
    objects: &[(u32, u16, String)],
) -> Result<Vec<u8>, String> {
    if objects.is_empty() {
        return Ok(bytes.to_vec());
    }
    let prev = last_startxref(bytes).ok_or_else(|| "the PDF has no startxref".to_owned())?;
    let size = max_object_number(bytes)
        .max(objects.iter().map(|(n, _, _)| *n).max().unwrap_or(0))
        .saturating_add(1)
        .max(1);

    let mut out = Vec::with_capacity(bytes.len() + objects.len() * 256 + 512);
    out.extend_from_slice(bytes);
    if !matches!(out.last(), Some(b'\n' | b'\r')) {
        out.push(b'\n');
    }

    let mut written: Vec<(u32, u16, usize)> = Vec::with_capacity(objects.len());
    for (num, generation, body) in objects {
        written.push((*num, *generation, out.len()));
        out.extend_from_slice(format!("{num} {generation} obj\n").as_bytes());
        out.extend_from_slice(body.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
    }
    written.sort_by_key(|(num, _, _)| *num);

    let xref_offset = out.len();
    out.extend_from_slice(b"xref\n");
    let mut i = 0usize;
    while i < written.len() {
        let mut j = i + 1;
        while j < written.len() && written[j].0 == written[j - 1].0 + 1 {
            j += 1;
        }
        out.extend_from_slice(format!("{} {}\n", written[i].0, j - i).as_bytes());
        for &(_, generation, offset) in &written[i..j] {
            out.extend_from_slice(format!("{offset:010} {generation:05} n \n").as_bytes());
        }
        i = j;
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {size} /Root {} {} R /Prev {prev} >>\nstartxref\n{xref_offset}\n%%EOF\n",
            root.obj_number, root.gen_number
        )
        .as_bytes(),
    );
    Ok(out)
}

/// Rotate `pages` (0-based display pages) by `turns` quarter turns clockwise
/// (negative: anticlockwise), written into the PDF file. The new bytes still
/// parse and carry the expected `/Rotate` on every page.
pub fn rotate_pages_in_pdf(bytes: &[u8], pages: &[usize], turns: i32) -> Result<Vec<u8>, String> {
    let turns = turns.rem_euclid(4);
    if turns == 0 {
        return Ok(bytes.to_vec());
    }
    let pdf = Pdf::new(std::sync::Arc::new(bytes.to_vec()))
        .map_err(|e| format!("the PDF cannot be read: {e:?}"))?;
    let refs = page_refs(&pdf)?;
    let mut targets: Vec<usize> = pages.iter().copied().filter(|&p| p < refs.len()).collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.is_empty() {
        return Ok(bytes.to_vec());
    }

    let mut objects: Vec<(u32, u16, String)> = Vec::with_capacity(targets.len());
    let mut expected: Vec<(usize, u16)> = Vec::with_capacity(targets.len());
    for &page_index in &targets {
        let r = refs[page_index];
        let dict = pdf
            .xref()
            .get::<Dict>(r.into())
            .ok_or_else(|| format!("page {} cannot be read", page_index + 1))?;
        let mut entries = dict_entries(&dict);
        let current = get_int(&dict, b"Rotate").unwrap_or(0).rem_euclid(360) as i32;
        let next = (current + turns * 90).rem_euclid(360);
        set_entry(
            &mut entries,
            "Rotate",
            if next == 0 {
                None
            } else {
                Some(next.to_string())
            },
        );
        objects.push((
            r.obj_number as u32,
            r.gen_number as u16,
            serialize_dict(&entries),
        ));
        expected.push((page_index, next as u16));
    }

    let root = root_identifier(&pdf);
    let out = append_incremental_update(bytes, root, &objects)?;
    let check = Pdf::new(std::sync::Arc::new(out.clone()))
        .map_err(|e| format!("the rotated PDF cannot be read back: {e:?}"))?;
    for &(page_index, want) in &expected {
        let got = page_rotation_degrees(&check, page_index);
        if got != want % 360 {
            return Err(format!("page {} did not keep its rotation", page_index + 1));
        }
    }
    Ok(out)
}

/// One `/Pages` node: its reference and children in document order.
struct PageNode {
    id: ObjRef,
    children: Vec<PageChild>,
}

enum PageChild {
    Node(PageNode),
    Page(ObjRef),
}

fn read_page_tree(pdf: &Pdf, node: ObjRef) -> Result<PageNode, String> {
    let dict = pdf
        .xref()
        .get::<Dict>(node.into())
        .ok_or_else(|| "a page tree node cannot be read".to_owned())?;
    let kids = dict
        .get::<Array>(b"Kids")
        .ok_or_else(|| "a page tree node has no /Kids".to_owned())?;
    let mut children = Vec::new();
    for kid in kids.raw_iter() {
        let r = kid
            .as_obj_ref()
            .ok_or_else(|| "the PDF has an inline page tree node".to_owned())?;
        let child = pdf
            .xref()
            .get::<Dict>(r.into())
            .ok_or_else(|| "a page tree child cannot be read".to_owned())?;
        let is_node = child
            .get::<Name>(b"Type")
            .is_some_and(|n| n.as_ref() == b"Pages");
        if is_node {
            children.push(PageChild::Node(read_page_tree(pdf, r)?));
        } else {
            children.push(PageChild::Page(r));
        }
    }
    Ok(PageNode { id: node, children })
}

/// Drop the removed pages from the tree; `None` when a node keeps no page.
fn prune_page_tree(node: PageNode, removed: &HashSet<ObjRef>) -> Option<(PageNode, i64)> {
    let mut children = Vec::new();
    let mut count = 0i64;
    for child in node.children {
        match child {
            PageChild::Page(r) => {
                if !removed.contains(&r) {
                    children.push(PageChild::Page(r));
                    count += 1;
                }
            }
            PageChild::Node(n) => {
                if let Some((n, sub)) = prune_page_tree(n, removed) {
                    children.push(PageChild::Node(n));
                    count += sub;
                }
            }
        }
    }
    if count == 0 {
        None
    } else {
        Some((
            PageNode {
                id: node.id,
                children,
            },
            count,
        ))
    }
}

/// Updated dictionaries for every surviving `/Pages` node, top to bottom.
fn page_tree_rewrites(node: &PageNode, out: &mut Vec<(u32, u16, String)>) {
    let kids: Vec<String> = node
        .children
        .iter()
        .map(|child| match child {
            PageChild::Page(r) => format!("{} {} R", r.obj_number, r.gen_number),
            PageChild::Node(n) => format!("{} {} R", n.id.obj_number, n.id.gen_number),
        })
        .collect();
    let count = node
        .children
        .iter()
        .map(|child| match child {
            PageChild::Node(n) => page_tree_count(n),
            PageChild::Page(_) => 1,
        })
        .sum::<i64>();
    out.push((
        node.id.obj_number as u32,
        node.id.gen_number as u16,
        format!(
            "<< /Type /Pages /Kids [ {} ] /Count {count} >>",
            kids.join(" ")
        ),
    ));
    for child in &node.children {
        if let PageChild::Node(n) = child {
            page_tree_rewrites(n, out);
        }
    }
}

fn page_tree_count(node: &PageNode) -> i64 {
    node.children
        .iter()
        .map(|child| match child {
            PageChild::Page(_) => 1,
            PageChild::Node(n) => page_tree_count(n),
        })
        .sum()
}

/// Delete `pages` (0-based display pages) from the PDF file. At least one page
/// must remain. Returns the old-page-index map (`None` for deleted pages) so the
/// caller can move annotations with their pages.
pub fn delete_pages_in_pdf(
    bytes: &[u8],
    pages: &[usize],
) -> Result<(Vec<u8>, Vec<Option<usize>>), String> {
    let pdf = Pdf::new(std::sync::Arc::new(bytes.to_vec()))
        .map_err(|e| format!("the PDF cannot be read: {e:?}"))?;
    let refs = page_refs(&pdf)?;
    let mut targets: Vec<usize> = pages.iter().copied().filter(|&p| p < refs.len()).collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.is_empty() {
        return Ok((bytes.to_vec(), (0..refs.len()).map(Some).collect()));
    }
    if targets.len() >= refs.len() {
        return Err("a PDF must keep at least one page".to_owned());
    }

    // Old page index -> new page index (None for deleted pages).
    let removed_indexes: HashSet<usize> = targets.iter().copied().collect();
    let mapping: Vec<Option<usize>> = (0..refs.len())
        .map(|i| {
            if removed_indexes.contains(&i) {
                None
            } else {
                Some(i - removed_indexes.iter().filter(|&&d| d < i).count())
            }
        })
        .collect();

    let removed_refs: HashSet<ObjRef> = targets.iter().map(|&p| refs[p]).collect();

    let catalog = pdf
        .xref()
        .get::<Dict>(root_identifier(&pdf))
        .ok_or_else(|| "the PDF catalog cannot be read".to_owned())?;
    let root_ref = catalog
        .get_ref(b"Pages")
        .ok_or_else(|| "the PDF catalog has no page tree".to_owned())?;
    let tree = read_page_tree(&pdf, root_ref)?;
    let (pruned, count) = prune_page_tree(tree, &removed_refs)
        .ok_or_else(|| "a PDF must keep at least one page".to_owned())?;
    if count as usize != refs.len() - removed_indexes.len() {
        return Err("the page tree does not match the page list".to_owned());
    }
    let mut objects = Vec::new();
    page_tree_rewrites(&pruned, &mut objects);

    let out = append_incremental_update(bytes, root_identifier(&pdf), &objects)?;
    let check = Pdf::new(std::sync::Arc::new(out.clone()))
        .map_err(|e| format!("the shortened PDF cannot be read back: {e:?}"))?;
    if check.pages().len() != refs.len() - removed_indexes.len() {
        return Err("the shortened PDF does not have the expected page count".to_owned());
    }
    Ok((out, mapping))
}

/// Write `bytes` over `path` through a temporary file in the same folder,
/// flushed to disk and renamed over the original, so a reader of the file sees
/// either the old or the new document, never half of one. A `<name>.zn-bak-*`
/// copy of the original is kept until the caller reports success.
#[cfg(not(target_arch = "wasm32"))]
pub struct FileSwap {
    path: std::path::PathBuf,
    backup: Option<std::path::PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileSwap {
    /// Replace the file at `path` with `bytes`.
    pub fn replace(path: &str, bytes: &[u8]) -> std::io::Result<Self> {
        let path = std::path::PathBuf::from(path);
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".to_owned());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let tmp = dir.join(format!(".{name}.{stamp}.zn-tmp"));
        let backup = dir.join(format!(".{name}.{stamp}.zn-bak"));

        let mut had_backup = false;
        if path.is_file() {
            std::fs::copy(&path, &backup)?;
            had_backup = true;
        }
        let write = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, &path)
        })();
        if write.is_err() {
            let _ = std::fs::remove_file(&tmp);
            if had_backup {
                let _ = std::fs::remove_file(&backup);
            }
            return Err(write.err().unwrap_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::Other, "the file could not be replaced")
            }));
        }
        Ok(Self {
            path,
            backup: had_backup.then_some(backup),
        })
    }

    /// The file the change was written to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the backup after the change is final.
    pub fn finish(self) {
        if let Some(backup) = self.backup {
            let _ = std::fs::remove_file(backup);
        }
    }

    /// Put the original back after a failure that must not keep the change.
    pub fn roll_back(self) -> std::io::Result<()> {
        match self.backup {
            Some(backup) => std::fs::rename(backup, &self.path),
            None => std::fs::remove_file(&self.path),
        }
    }
}

// ------------------------------------------------------------------------------------------------
// 5. Printing
// ------------------------------------------------------------------------------------------------

/// The command that opens the system print dialog (or prints through the system
/// viewer where the platform has no reusable dialog command).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintCommand {
    pub program: &'static str,
    pub args: Vec<String>,
    /// What the reader tells the person it did.
    pub description: &'static str,
}

impl PrintCommand {
    /// Build a `std::process::Command` configured to suppress any console window on Windows.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn to_command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(self.program);
        cmd.args(&self.args);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    /// Spawn this print command without blocking the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn spawn(&self) -> Result<(), String> {
        self.to_command()
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

/// The print command for `path`, or `None` for the sample document (which has
/// no file to print).
pub fn print_command(path: Option<&str>, is_demo: bool) -> Option<PrintCommand> {
    if is_demo {
        return None;
    }
    let path = path.filter(|p| !p.trim().is_empty())?;
    #[cfg(target_os = "windows")]
    {
        // The default PDF app's Print verb shows its own print dialog.
        // `-WindowStyle Hidden` avoids a PowerShell console flash when spawned
        // directly; callers should also prefer `PrintCommand::spawn()` which sets
        // `CREATE_NO_WINDOW` (`0x0800_0000`).
        let quoted = path.replace('\'', "''");
        Some(PrintCommand {
            program: "powershell",
            args: vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-WindowStyle".to_owned(),
                "Hidden".to_owned(),
                "-Command".to_owned(),
                format!("Start-Process -FilePath '{quoted}' -Verb Print"),
            ],
            description: "Opened the print dialog",
        })
    }
    #[cfg(target_os = "macos")]
    {
        Some(PrintCommand {
            program: "open",
            args: vec![path.to_owned()],
            description: "Opened the system viewer for printing",
        })
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        Some(PrintCommand {
            program: "xdg-open",
            args: vec![path.to_owned()],
            description: "Opened the system viewer for printing",
        })
    }
}

/// Context passed to the background worker that writes a page operation.
#[derive(Debug, Clone, Default)]
pub struct PageOpResult {
    pub bytes: Vec<u8>,
    pub mapping: Vec<Option<usize>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_modes_round_trip_through_their_stored_names() {
        for mode in [
            ScrollMode::Vertical,
            ScrollMode::Horizontal,
            ScrollMode::Wrapped,
        ] {
            assert_eq!(ScrollMode::from_pref(mode.as_str()), mode);
        }
        assert_eq!(ScrollMode::from_pref("nonsense"), ScrollMode::Vertical);
        assert_eq!(ScrollMode::from_pref("Horizontal"), ScrollMode::Horizontal);
        assert_eq!(ScrollMode::Horizontal.label(), "Horizontal");
        assert!(ScrollMode::Horizontal.is_horizontal());
        assert!(!ScrollMode::Wrapped.is_horizontal());
    }

    #[test]
    fn spread_modes_round_trip_through_their_stored_names() {
        for mode in [SpreadMode::None, SpreadMode::Odd, SpreadMode::Even] {
            assert_eq!(SpreadMode::from_pref(mode.as_str()), mode);
        }
        assert_eq!(SpreadMode::from_pref("even"), SpreadMode::Even);
        assert_eq!(SpreadMode::from_pref("nonsense"), SpreadMode::None);
        assert!(!SpreadMode::None.is_two_up());
        assert!(SpreadMode::Odd.is_two_up());
    }

    #[test]
    fn odd_and_even_spreads_group_pages_as_the_old_reader_did() {
        // Odd: 1+2, 3+4, … Even: page 1 alone, then 2+3, 4+5, …
        assert_eq!(unit_starts(5, SpreadMode::None), vec![0, 1, 2, 3, 4]);
        assert_eq!(unit_starts(5, SpreadMode::Odd), vec![0, 2, 4]);
        assert_eq!(unit_starts(5, SpreadMode::Even), vec![0, 1, 3]);
        assert_eq!(unit_of(5, SpreadMode::Odd, 1), (0, 2));
        assert_eq!(unit_of(5, SpreadMode::Odd, 2), (2, 4));
        assert_eq!(unit_of(5, SpreadMode::Even, 0), (0, 1));
        assert_eq!(unit_of(5, SpreadMode::Even, 1), (1, 3));
        assert_eq!(unit_of(5, SpreadMode::Even, 4), (3, 5));
    }

    #[test]
    fn vertical_layout_stacks_rows_with_padding_and_gaps() {
        // Three A4-letter pages at 1 css px per pt: 612×792.
        let layout = build_layout(
            3,
            ScrollMode::Vertical,
            SpreadMode::None,
            800.0,
            16.0,
            12.0,
            14.0,
            |p| p,
            |_| 612.0,
            |_| 792.0,
        );
        assert_eq!(layout.rows.len(), 3);
        // First row starts at the outer padding, each row is one page plus the gap.
        assert_eq!(layout.starts[0], 16.0);
        assert_eq!(layout.starts[1], 16.0 + 792.0 + 12.0);
        assert_eq!(layout.total, 16.0 + 3.0 * 792.0 + 2.0 * 12.0 + 16.0);
        assert_eq!(layout.max_cross, 612.0);
        assert_eq!(layout.page_main, vec![0.0, 0.0, 0.0]);
    }

    #[test]
    fn spread_layout_puts_two_pages_in_one_row() {
        let layout = build_layout(
            4,
            ScrollMode::Vertical,
            SpreadMode::Odd,
            800.0,
            16.0,
            12.0,
            14.0,
            |p| p,
            |_| 612.0,
            |_| 792.0,
        );
        assert_eq!(layout.rows.len(), 2);
        assert_eq!(layout.rows[0], vec![0, 1]);
        assert_eq!(layout.rows[1], vec![2, 3]);
        // The second page of the spread sits after the first plus the spread gap.
        assert_eq!(layout.page_main[1], 612.0 + 14.0);
        // Vertical scrolling: each row is as tall as its pages, 792 px.
        assert_eq!(layout.total, 16.0 + 792.0 + 12.0 + 792.0 + 16.0);
    }

    #[test]
    fn even_spread_keeps_the_first_page_alone() {
        let layout = build_layout(
            3,
            ScrollMode::Vertical,
            SpreadMode::Even,
            800.0,
            0.0,
            0.0,
            10.0,
            |p| p,
            |_| 600.0,
            |_| 800.0,
        );
        assert_eq!(layout.rows, vec![vec![0], vec![1, 2]]);
        assert_eq!(layout.page_main[2], 600.0 + 10.0);
    }

    #[test]
    fn wrapped_layout_packs_as_many_pages_per_row_as_fit() {
        // 3 pages of 300 css px and a 4th of 200 fit in 1000 px: 3 + 1.
        let widths = [300.0f32, 300.0, 300.0, 200.0];
        let layout = build_layout(
            4,
            ScrollMode::Wrapped,
            SpreadMode::None,
            1000.0,
            10.0,
            8.0,
            6.0,
            |p| p,
            |p| widths[p],
            |_| 400.0,
        );
        assert_eq!(layout.rows, vec![vec![0, 1, 2], vec![3]]);
        // Wrapped rows stack vertically: the first row is 400 px tall.
        assert_eq!(layout.starts[1], 10.0 + 400.0 + 8.0);
    }

    #[test]
    fn horizontal_layout_advances_columns_sideways() {
        let layout = build_layout(
            3,
            ScrollMode::Horizontal,
            SpreadMode::None,
            800.0,
            16.0,
            12.0,
            14.0,
            |p| p,
            |_| 400.0,
            |_| 500.0,
        );
        assert_eq!(layout.scroll, ScrollMode::Horizontal);
        assert_eq!(layout.starts[1], 16.0 + 400.0 + 12.0);
        assert_eq!(layout.max_cross, 500.0);
    }

    #[test]
    fn shorter_pages_are_centred_against_the_tallest_page() {
        let heights = [400.0f32, 800.0];
        let layout = build_layout(
            2,
            ScrollMode::Horizontal,
            SpreadMode::None,
            800.0,
            0.0,
            0.0,
            0.0,
            |p| p,
            |_| 300.0,
            |p| heights[p],
        );
        assert_eq!(layout.page_cross[0], 200.0);
        assert_eq!(layout.page_cross[1], 0.0);
    }

    #[test]
    fn reader_keys_cover_navigation_zoom_rotate_and_print() {
        assert_eq!(
            reader_key("pagedown", false, false, false),
            Some(ReaderKey::ScrollPages(1))
        );
        assert_eq!(
            reader_key("space", false, true, false),
            Some(ReaderKey::ScrollPages(-1))
        );
        assert_eq!(
            reader_key("home", false, false, false),
            Some(ReaderKey::FirstRow)
        );
        assert_eq!(
            reader_key("end", false, false, false),
            Some(ReaderKey::LastRow)
        );
        assert_eq!(
            reader_key("right", false, false, false),
            Some(ReaderKey::ScrollStep(1))
        );
        assert_eq!(
            reader_key("up", false, false, false),
            Some(ReaderKey::ScrollStep(-1))
        );
        assert_eq!(
            reader_key("down", false, false, true),
            Some(ReaderKey::StepPage(1))
        );
        assert_eq!(reader_key("=", true, false, false), Some(ReaderKey::ZoomIn));
        assert_eq!(reader_key("+", true, false, false), Some(ReaderKey::ZoomIn));
        assert_eq!(
            reader_key("-", true, false, false),
            Some(ReaderKey::ZoomOut)
        );
        assert_eq!(
            reader_key("0", true, false, false),
            Some(ReaderKey::FitWidth)
        );
        assert_eq!(
            reader_key("g", true, false, false),
            Some(ReaderKey::NextPage)
        );
        assert_eq!(
            reader_key("g", true, true, false),
            Some(ReaderKey::PreviousPage)
        );
        assert_eq!(
            reader_key("]", true, false, false),
            Some(ReaderKey::RotateDoc(90))
        );
        assert_eq!(
            reader_key("]", true, true, false),
            Some(ReaderKey::RotatePage(90))
        );
        assert_eq!(
            reader_key("[", true, true, false),
            Some(ReaderKey::RotatePage(-90))
        );
        assert_eq!(reader_key("p", true, false, false), Some(ReaderKey::Print));
        assert_eq!(reader_key("c", true, false, false), Some(ReaderKey::Copy));
        assert_eq!(reader_key("u", true, false, false), None);
        assert_eq!(reader_key("pagedown", true, false, false), None);
    }

    #[test]
    fn print_command_names_the_platform_dialog() {
        assert!(print_command(None, false).is_none());
        assert!(print_command(Some("C:\\docs\\paper.pdf"), true).is_none());
        let cmd = print_command(Some("C:\\docs\\paper.pdf"), false).expect("a print command");
        #[cfg(target_os = "windows")]
        {
            assert_eq!(cmd.program, "powershell");
            assert!(cmd.args.iter().any(|a| a.contains("Start-Process")));
            assert!(cmd.args.iter().any(|a| a.contains("-Verb Print")));
            assert!(cmd.args.iter().any(|a| a.contains("C:\\docs\\paper.pdf")));
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(cmd.program, "open");
            assert_eq!(cmd.args, vec!["C:\\docs\\paper.pdf".to_owned()]);
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            assert_eq!(cmd.program, "xdg-open");
            assert_eq!(cmd.args, vec!["C:\\docs\\paper.pdf".to_owned()]);
        }
        assert!(!cmd.description.is_empty());
    }
}

//! Pages that a plugin draws: file types such as DjVu that an installed extension opens
//! (`zn_wasm_runtime::document_format`).
//!
//! The reader's page functions ([`crate::pdf_engine::rasterize_page_bgra`],
//! [`crate::pdf_engine::pdf_page_sizes`], [`PdfDocumentData::words_of_pages`],
//! [`PdfDocumentData::extract_pdf_links`], ...) all take the document's bytes. Each asks
//! [`session_for`] first: for bytes a plugin opened, it answers through the plugin, and the rest of
//! the reader (highlights, notes, search, thumbnails, Reading View, Read Aloud) works unchanged on
//! the pages, words and outline that come back.
//!
//! Sessions are found by the allocation of the bytes, like the PDF password registry, so every
//! clone of a document's `Arc<Vec<u8>>` reaches the same plugin instances. A session is dropped once
//! nothing but the session itself holds those bytes.
//!
//! [`PdfDocumentData::words_of_pages`]: crate::pdf_engine::PdfDocumentData::words_of_pages
//! [`PdfDocumentData::extract_pdf_links`]: crate::pdf_engine::PdfDocumentData::extract_pdf_links

#[cfg(not(target_arch = "wasm32"))]
pub use native::*;
#[cfg(target_arch = "wasm32")]
pub use browser::*;

/// True if the first kilobyte holds a PDF header (`%PDF-` may follow some junk bytes). Such files
/// always go to the PDF engine, whatever a plugin claims.
pub fn looks_like_pdf(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    head.windows(5).any(|w| w == b"%PDF-")
}

/// Rotates a tightly packed RGBA image clockwise by `rotation` degrees (0, 90, 180 or 270),
/// returning the new width, height and pixels.
pub fn rotate_rgba(rgba: Vec<u8>, width: u32, height: u32, rotation: u16) -> (u32, u32, Vec<u8>) {
    let (w, h) = (width as usize, height as usize);
    let rot = rotation % 360;
    if rot == 0 || rgba.len() != w * h * 4 {
        return (width, height, rgba);
    }
    let mut out = vec![0u8; rgba.len()];
    let px = |x: usize, y: usize| (y * w + x) * 4;
    match rot {
        90 => {
            // Output is h wide and w tall: out(x, y) = in(y, h - 1 - x).
            for y in 0..w {
                for x in 0..h {
                    let s = px(y, h - 1 - x);
                    let d = (y * h + x) * 4;
                    out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
                }
            }
            (height, width, out)
        }
        180 => {
            for y in 0..h {
                for x in 0..w {
                    let s = px(w - 1 - x, h - 1 - y);
                    let d = px(x, y);
                    out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
                }
            }
            (width, height, out)
        }
        270 => {
            // out(x, y) = in(w - 1 - y, x).
            for y in 0..w {
                for x in 0..h {
                    let s = px(w - 1 - y, x);
                    let d = (y * h + x) * 4;
                    out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
                }
            }
            (height, width, out)
        }
        _ => (width, height, rgba),
    }
}

/// Scales a tightly packed RGBA image to `width` x `height` by nearest neighbour.
pub fn resize_rgba_nearest(rgba: &[u8], from_w: u32, from_h: u32, width: u32, height: u32) -> Vec<u8> {
    let (fw, fh) = (from_w.max(1) as usize, from_h.max(1) as usize);
    let (tw, th) = (width.max(1) as usize, height.max(1) as usize);
    let mut out = vec![255u8; tw * th * 4];
    if rgba.len() != fw * fh * 4 {
        return out;
    }
    for y in 0..th {
        let sy = (y * fh / th).min(fh - 1);
        for x in 0..tw {
            let sx = (x * fw / tw).min(fw - 1);
            let s = (sy * fw + sx) * 4;
            let d = (y * tw + x) * 4;
            out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashMap;
    use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, Weak};
    use std::time::Duration;

    use zn_wasm_runtime::document_format::{
        self as formats, DocumentFormatError, DocumentSession, LinkTarget,
    };

    use super::{looks_like_pdf, resize_rgba_nearest, rotate_rgba};
    use crate::pdf_engine::{
        clamp_scale, recolor_rgba_to_bgra, NativePdfLink, NormalizedRect, OutlineEntry,
        PageAppearance, PdfLinkTarget, TextWord,
    };

    /// How long a document opened at startup waits for the plugins to be found before it is
    /// treated as a file no plugin opens.
    const STARTUP_WAIT: Duration = Duration::from_secs(8);

    /// What opening a document through a plugin gave.
    pub type Opened = Result<DocumentSession, DocumentFormatError>;

    struct Entry {
        bytes: Weak<Vec<u8>>,
        opened: Arc<OnceLock<Opened>>,
    }

    static SESSIONS: LazyLock<Mutex<HashMap<usize, Entry>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    fn sessions() -> MutexGuard<'static, HashMap<usize, Entry>> {
        SESSIONS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drops entries whose bytes nobody else holds (an open session holds one reference itself).
    fn purge(map: &mut HashMap<usize, Entry>) {
        map.retain(|_, e| {
            let strong = e.bytes.strong_count();
            match e.opened.get() {
                Some(Ok(_)) => strong > 1,
                _ => strong > 0,
            }
        });
    }

    fn same_allocation(weak: &Weak<Vec<u8>>, bytes: &Arc<Vec<u8>>) -> bool {
        weak.strong_count() > 0 && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(bytes))
    }

    fn open_now(bytes: &Arc<Vec<u8>>) -> Opened {
        let head = &bytes[..bytes.len().min(formats::MAX_SIGNATURE_END)];
        let Some(registration) = formats::find_for_bytes(head) else {
            return Err(DocumentFormatError::Unavailable(
                "no installed extension opens this file type now".to_owned(),
            ));
        };
        let opened = DocumentSession::open(registration, Arc::clone(bytes));
        if let Err(err) = &opened {
            log::warn!("reader: a plugin could not open a document: {err}");
        }
        opened
    }

    /// The plugin session for `bytes`, opening it now if a plugin's signature matches them and
    /// none is open yet. `None` for PDFs and for bytes no plugin claims; `Some(Err)` when a plugin
    /// claims them but cannot open them (remembered for these bytes, not retried). Opening is slow
    /// the first time (the plugin is compiled): call this off the UI thread.
    pub fn claim(bytes: &Arc<Vec<u8>>) -> Option<Opened> {
        if bytes.is_empty() || looks_like_pdf(bytes) {
            return None;
        }
        let key = Arc::as_ptr(bytes) as usize;
        let cell = {
            let mut map = sessions();
            purge(&mut map);
            match map.get(&key) {
                Some(e) if same_allocation(&e.bytes, bytes) => Arc::clone(&e.opened),
                _ => {
                    let head = &bytes[..bytes.len().min(formats::MAX_SIGNATURE_END)];
                    formats::find_for_bytes(head)?;
                    let cell = Arc::new(OnceLock::new());
                    map.insert(
                        key,
                        Entry {
                            bytes: Arc::downgrade(bytes),
                            opened: Arc::clone(&cell),
                        },
                    );
                    cell
                }
            }
        };
        // Outside the lock: other documents stay usable while this one opens, and a second
        // caller for the same bytes waits for the first.
        Some(cell.get_or_init(|| open_now(bytes)).clone())
    }

    /// [`claim`], for a document being opened in the reader: at startup, when the plugins have
    /// not been found yet, waits for them first.
    pub fn claim_for_reader(bytes: &Arc<Vec<u8>>) -> Option<Opened> {
        if bytes.is_empty() || looks_like_pdf(bytes) {
            return None;
        }
        if let Some(opened) = claim(bytes) {
            return Some(opened);
        }
        if !formats::has_published() && formats::wait_until_published(STARTUP_WAIT) {
            return claim(bytes);
        }
        None
    }

    /// The open session for `bytes`, if a plugin opened them.
    pub fn session_for(bytes: &Arc<Vec<u8>>) -> Option<DocumentSession> {
        claim(bytes)?.ok()
    }

    /// The session for `bytes` if one is open already; never opens one.
    pub fn opened_session(bytes: &Arc<Vec<u8>>) -> Option<DocumentSession> {
        if bytes.is_empty() || looks_like_pdf(bytes) {
            return None;
        }
        let map = sessions();
        let entry = map.get(&(Arc::as_ptr(bytes) as usize))?;
        if !same_allocation(&entry.bytes, bytes) {
            return None;
        }
        entry.opened.get()?.as_ref().ok().cloned()
    }

    /// Page sizes in points, as the plugin reports them.
    pub fn page_sizes(session: &DocumentSession) -> Vec<(f32, f32)> {
        session
            .info()
            .pages
            .iter()
            .map(|p| (p.width.max(1.0), p.height.max(1.0)))
            .collect()
    }

    /// Draws a page like `rasterize_page_bgra` does for PDFs: `scale` device pixels per point,
    /// turned clockwise by `rotation`, recoloured for `appearance`, as BGRA.
    pub fn rasterize(
        session: &DocumentSession,
        page_index: usize,
        scale: f32,
        rotation: u16,
        appearance: PageAppearance,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let size = session.info().pages.get(page_index)?;
        let (pw, ph) = (size.width.max(1.0), size.height.max(1.0));
        let rot = rotation % 360;
        let (bw, bh) = if rot % 180 == 0 { (pw, ph) } else { (ph, pw) };
        let eff_scale = clamp_scale(bw, bh, scale);
        let fw = ((bw * eff_scale) as u32).max(1);
        let fh = ((bh * eff_scale) as u32).max(1);
        let (uw, uh) = if rot % 180 == 0 { (fw, fh) } else { (fh, fw) };

        let image = match session.render_page(page_index as u32, uw, uh) {
            Ok(image) => image,
            Err(err) => {
                log::warn!("reader: page {} could not be drawn: {err}", page_index + 1);
                return None;
            }
        };
        let rgba = if (image.width, image.height) == (uw, uh) {
            image.rgba
        } else {
            resize_rgba_nearest(&image.rgba, image.width, image.height, uw, uh)
        };
        let (w, h, mut buf) = rotate_rgba(rgba, uw, uh, rot);
        recolor_rgba_to_bgra(&mut buf, appearance);
        Some((w, h, buf))
    }

    fn to_text_words(words: Vec<formats::Word>) -> Vec<TextWord> {
        words
            .into_iter()
            .map(|w| TextWord {
                text: w.text,
                x: w.x,
                y: w.y,
                w: w.width,
                h: w.height,
                line: w.line,
            })
            .collect()
    }

    /// The words of `pages`, like `PdfDocumentData::words_of_pages`.
    pub fn words_of_pages(session: &DocumentSession, pages: &[usize]) -> Vec<(usize, Vec<TextWord>)> {
        let wanted: Vec<u32> = pages.iter().filter_map(|&p| u32::try_from(p).ok()).collect();
        match session.page_words(&wanted) {
            Ok(texts) => texts
                .into_iter()
                .map(|t| (t.page as usize, to_text_words(t.words)))
                .collect(),
            Err(err) => {
                log::warn!("reader: the text of a document could not be read: {err}");
                Vec::new()
            }
        }
    }

    /// The outline, in the reader's terms. Empty when the plugin has none or fails.
    pub fn outline(session: &DocumentSession) -> Vec<OutlineEntry> {
        match session.outline() {
            Ok(entries) => entries
                .into_iter()
                .map(|e| OutlineEntry {
                    title: e.title,
                    level: e.level as usize,
                    page: e.page as usize,
                    y_frac: e.y,
                })
                .collect(),
            Err(err) => {
                log::warn!("reader: the outline of a document could not be read: {err}");
                Vec::new()
            }
        }
    }

    /// The links of every page, like `PdfDocumentData::extract_pdf_links`.
    pub fn links_by_page(session: &DocumentSession) -> Vec<Vec<NativePdfLink>> {
        let count = session.page_count() as usize;
        let mut out = vec![Vec::new(); count];
        let pages: Vec<u32> = (0..count as u32).collect();
        let links = match session.page_links(&pages) {
            Ok(links) => links,
            Err(err) => {
                log::warn!("reader: the links of a document could not be read: {err}");
                return out;
            }
        };
        for link in links {
            let page_index = link.page as usize;
            let Some(slot) = out.get_mut(page_index) else {
                continue;
            };
            let target = match link.target {
                LinkTarget::Uri(uri) => PdfLinkTarget::Uri(uri),
                LinkTarget::Page(t) => PdfLinkTarget::Page {
                    page: t.page as usize,
                    y_frac: t.y,
                },
            };
            slot.push(NativePdfLink {
                page_index,
                rect: NormalizedRect {
                    x: link.x,
                    y: link.y,
                    w: link.width,
                    h: link.height,
                },
                target,
            });
        }
        out
    }
}

/// The browser edition runs no plugins: no bytes are ever claimed.
#[cfg(target_arch = "wasm32")]
mod browser {
    use std::sync::Arc;

    /// Never opens anything in the browser edition.
    pub fn opened_session(_bytes: &Arc<Vec<u8>>) -> Option<()> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32) -> Vec<u8> {
        // Each pixel stores its own (x, y) in red and green.
        let mut out = Vec::new();
        for y in 0..h {
            for x in 0..w {
                out.extend_from_slice(&[x as u8, y as u8, 0, 255]);
            }
        }
        out
    }

    fn at(rgba: &[u8], w: u32, x: u32, y: u32) -> (u8, u8) {
        let i = ((y * w + x) * 4) as usize;
        (rgba[i], rgba[i + 1])
    }

    #[test]
    fn rotation_turns_clockwise_like_pdf_pages() {
        let src = image(3, 2);
        let (w, h, out) = rotate_rgba(src.clone(), 3, 2, 90);
        assert_eq!((w, h), (2, 3));
        // The top-left pixel ends up top-right; the bottom-left one top-left.
        assert_eq!(at(&out, w, 1, 0), (0, 0));
        assert_eq!(at(&out, w, 0, 0), (0, 1));
        let (w, h, out) = rotate_rgba(src.clone(), 3, 2, 180);
        assert_eq!((w, h), (3, 2));
        assert_eq!(at(&out, w, 2, 1), (0, 0));
        let (w, h, out) = rotate_rgba(src, 3, 2, 270);
        assert_eq!((w, h), (2, 3));
        // The top-left pixel ends up bottom-left.
        assert_eq!(at(&out, w, 0, 2), (0, 0));
    }

    #[test]
    fn nearest_resize_keeps_corners() {
        let src = image(4, 4);
        let out = resize_rgba_nearest(&src, 4, 4, 2, 2);
        assert_eq!(at(&out, 2, 0, 0), (0, 0));
        assert_eq!(at(&out, 2, 1, 1), (2, 2));
    }

    /// Opens `plugin-api/samples/djvu-reader/tests/fixtures/sample.djvu` through the reader's
    /// usual entry points, with the DjVu sample plugin registered. Skipped when the plugin is not
    /// built (`cargo build --release --target wasm32-wasip2` in that folder, or
    /// `ZINC_DJVU_PLUGIN_WASM`).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn djvu_sample_opens_like_a_pdf() {
        use crate::pdf_engine::{
            pdf_page_sizes, rasterize_page_bgra, PageAppearance, PdfDocumentData, PdfLinkTarget,
        };
        use zn_wasm_runtime::document_format::{
            self as formats, format_cwasm_path, DocumentFormatManifestConfig,
            DocumentFormatRegistration,
        };

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../plugin-api/samples/djvu-reader");
        let wasm = std::env::var_os("ZINC_DJVU_PLUGIN_WASM")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join("target/wasm32-wasip2/release/zinc_djvu_reader.wasm"));
        let (Ok(manifest), Ok(sample)) = (
            std::fs::read_to_string(root.join("manifest.json")),
            std::fs::read(root.join("tests/fixtures/sample.djvu")),
        ) else {
            return;
        };
        if !wasm.is_file() {
            eprintln!("skipped: the DjVu sample plugin is not built");
            return;
        }
        let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        let tmp = std::env::temp_dir().join(format!("zn-reader-djvu-{}", std::process::id()));
        let registration = DocumentFormatRegistration {
            plugin_id: "djvu-reader-test@zinc.test".into(),
            plugin_name: "DjVu Reader".into(),
            config: DocumentFormatManifestConfig::parse_from_manifest(&manifest).unwrap().unwrap(),
            wasm_path: wasm,
            cwasm_path: format_cwasm_path(&tmp, "djvu-reader-test@zinc.test"),
        };
        let before: Vec<DocumentFormatRegistration> =
            formats::registered().iter().map(|f| (**f).clone()).collect();
        let mut with_djvu = before.clone();
        with_djvu.push(registration);
        formats::publish(with_djvu);

        let doc = PdfDocumentData::from_bytes(sample).expect("open the DjVu sample");
        assert!(doc.is_plugin_document());
        assert_eq!(doc.plugin_format_label().as_deref(), Some("DjVu"));
        assert_eq!(doc.page_count(), 3);
        assert_eq!(doc.page_dims[0], (612.0, 792.0));
        assert_eq!(doc.page_words[0][0].text, "Zinc");
        assert!(doc.page_texts[1].contains("quokka"));
        assert!(doc.annotations.is_empty());
        let outline: Vec<(&str, usize, usize)> =
            doc.outline.iter().map(|o| (o.title.as_str(), o.level, o.page)).collect();
        assert_eq!(outline, vec![("Introduction", 0, 0), ("Chapter two", 0, 1), ("Section 2.1", 1, 2)]);

        let found: Vec<usize> = doc.search_document("quokka").iter().map(|m| m.page).collect();
        assert_eq!(found, vec![1, 2]);
        let links = doc.extract_pdf_links();
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].len(), 2);
        assert_eq!(links[0][0].target, PdfLinkTarget::Uri("https://example.org/".into()));
        assert!(matches!(links[0][1].target, PdfLinkTarget::Page { page: 1, .. }));
        let words = doc.words_of_pages(&[2]);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].1[0].text, "Section");

        assert_eq!(pdf_page_sizes(&doc.bytes).map(|s| s.len()), Some(3));
        // Half size, turned a quarter: 396 x 306 pixels.
        let (w, h, bgra) =
            rasterize_page_bgra(&doc.bytes, 0, 0.5, 90, PageAppearance::Normal).expect("draw");
        assert_eq!((w, h), (396, 306));
        assert_eq!(bgra.len(), 396 * 306 * 4);
        assert!(!doc.extract_reading_sections("Sample").is_empty());

        let damaged = PdfDocumentData::from_bytes(b"AT&TFORM\0\0\0\x04DJVU".to_vec());
        let message = damaged.err().expect("a damaged DjVu file is refused");
        assert!(message.contains("damaged"), "{message}");

        formats::publish(before);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pdf_headers_are_found_after_junk() {
        assert!(looks_like_pdf(b"%PDF-1.7"));
        assert!(looks_like_pdf(b"\xEF\xBB\xBFjunk\n%PDF-1.4"));
        assert!(!looks_like_pdf(b"AT&TFORM\0\0\0\x10DJVU"));
    }
}

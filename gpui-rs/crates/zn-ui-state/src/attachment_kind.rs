//! Decides how an attachment is opened: in the PDF reader, in a web tab (saved pages and
//! e-books), in the simple image viewer, or with the computer's default app.
//!
//! The reader also opens the file types that installed plugins add (DjVu, ...): those count as
//! [`AttachmentKind::Pdf`] here, and [`plugin_document_format`] tells which plugin reads them.

use crate::ChildOrder;
use std::path::Path;
use std::sync::Arc;

use zn_db::db::items::ChildSummary;

pub use zn_wasm_runtime::document_format::DocumentFormatRegistration;

/// How an attachment should be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    /// Reader tab: a PDF, or a file type an enabled plugin opens in the reader.
    Pdf,
    /// Web tab: saved web page (HTML) or e-book (EPUB).
    Web,
    /// Image viewer tab (see [`image_mime_for`] for the formats).
    Image,
    /// Anything else (Word, Excel, text, archives, ...): the computer's default app.
    External,
}

fn is_reader_content_type(ct: Option<&str>) -> bool {
    let raw = ct.unwrap_or("");
    if zn_ui_theme::is_web_snapshot_content_type(raw) {
        return true;
    }
    let lower = raw.to_ascii_lowercase();
    lower.contains("pdf") || lower.contains("epub")
}

/// The main file of an item, which "Open PDF" opens: a PDF first, then a file type of a plugin, an e-book and a
/// saved web page. Of two files of one type, the one that is on this computer.
pub fn primary_attachment(children: &[ChildSummary]) -> Option<&ChildSummary> {
    let candidates = children.iter().filter_map(|c| Some((main_file_rank(c)?, c)));
    candidates.min_by_key(|(rank, _)| *rank).map(|(_, c)| c)
}

/// The key of the main file, for its label. `None` when no other file of the item could be the main one.
pub fn main_file_to_label(children: &[ChildSummary]) -> Option<&str> {
    let several = children.iter().filter(|c| main_file_rank(c).is_some()).nth(1).is_some();
    primary_attachment(children).filter(|_| several).map(|main| main.key.as_str())
}

/// The lowest rank is the main file. `None` for notes, web links and files that the reader does not open.
fn main_file_rank(c: &ChildSummary) -> Option<(u8, bool)> {
    if c.item_type != "attachment" || c.link_mode.as_deref() == Some("linked_url") {
        return None;
    }
    // A file type an installed extension opens in the reader (DjVu, ...).
    let from_plugin = plugin_document_format(c.content_type.as_deref().unwrap_or(""), Some(&c.title)).is_some();
    if !from_plugin && !is_reader_content_type(c.content_type.as_deref()) {
        return None;
    }
    let ct = c.content_type.as_deref().unwrap_or("").to_ascii_lowercase();
    let rank = if ct.contains("pdf") {
        0
    } else if from_plugin {
        1
    } else if ct.contains("epub") {
        2
    } else {
        3
    };
    Some((rank, !c.has_file))
}

/// The attachments of an item and then its notes, each in `order`. `children` are in the order they were added.
pub fn in_order(children: &[ChildSummary], order: ChildOrder) -> Vec<&ChildSummary> {
    let mut sorted: Vec<&ChildSummary> = children.iter().collect();
    if order == ChildOrder::ByTitle {
        sorted.sort_by_cached_key(|c| c.title.trim().to_lowercase());
    }
    sorted.sort_by_key(|c| c.item_type != "attachment");
    sorted
}

fn main_mime(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn extension_of(path: Option<&str>) -> Option<String> {
    path.map(str::trim)
        .filter(|p| !p.is_empty())
        .and_then(|p| Path::new(p).extension())
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
}

/// Image formats the simple viewer can show, as a MIME type, from the content type or (when that
/// says nothing useful) the file extension. `None` when the file is not a supported image.
pub fn image_mime_for(content_type: &str, path: Option<&str>) -> Option<&'static str> {
    let by_mime = match main_mime(content_type).as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" | "image/pjpeg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/tiff" | "image/tif" | "image/x-tiff" => Some("image/tiff"),
        "image/webp" => Some("image/webp"),
        "image/bmp" | "image/x-ms-bmp" => Some("image/bmp"),
        "image/svg+xml" | "image/svg" => Some("image/svg+xml"),
        _ => None,
    };
    if by_mime.is_some() {
        return by_mime;
    }
    match extension_of(path).as_deref() {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg" | "jpe" | "jfif") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("tif" | "tiff") => Some("image/tiff"),
        Some("webp") => Some("image/webp"),
        Some("bmp") => Some("image/bmp"),
        Some("svg") => Some("image/svg+xml"),
        _ => None,
    }
}

/// The enabled plugin that opens this attachment in the reader, judged by content type first,
/// then file extension. `None` for PDFs and for types no plugin claims.
pub fn plugin_document_format(
    content_type: &str,
    path: Option<&str>,
) -> Option<Arc<DocumentFormatRegistration>> {
    let mime = main_mime(content_type);
    if matches!(mime.as_str(), "application/pdf" | "application/x-pdf") {
        return None;
    }
    zn_wasm_runtime::document_format::find(&mime, path.map(str::trim).unwrap_or(""))
}

/// Plain-language name of an attachment's file type when it opens in the reader: "PDF", or the
/// name a plugin gives its format ("DjVu").
pub fn reader_type_label(content_type: &str, path: Option<&str>) -> String {
    plugin_document_format(content_type, path)
        .map(|f| f.config.label.clone())
        .unwrap_or_else(|| "PDF".to_owned())
}

/// Classify an attachment from its stored content type first, then its file extension.
///
/// An attachment with neither a content type nor an extension is treated as a PDF (the
/// historical default, used by the demo library).
pub fn classify_attachment(content_type: &str, path: Option<&str>) -> AttachmentKind {
    let mime = main_mime(content_type);
    match mime.as_str() {
        "application/pdf" | "application/x-pdf" => return AttachmentKind::Pdf,
        "text/html" | "application/xhtml+xml" | "application/epub+zip" | "application/epub"
        | "multipart/related" | "message/rfc822" | "application/x-mimearchive" => {
            return AttachmentKind::Web;
        }
        _ => {}
    }
    if plugin_document_format(content_type, path).is_some() {
        return AttachmentKind::Pdf;
    }
    if image_mime_for(content_type, None).is_some() {
        return AttachmentKind::Image;
    }
    if mime.starts_with("image/") {
        // An image format the viewer cannot decode (HEIC, RAW, ...): let another app show it.
        return AttachmentKind::External;
    }
    match extension_of(path).as_deref() {
        Some("pdf") => AttachmentKind::Pdf,
        Some("html" | "htm" | "xhtml" | "xht" | "mhtml" | "mht" | "epub") => AttachmentKind::Web,
        Some(_) => {
            if image_mime_for("", path).is_some() {
                AttachmentKind::Image
            } else {
                AttachmentKind::External
            }
        }
        None => {
            if mime.is_empty() {
                AttachmentKind::Pdf
            } else {
                AttachmentKind::External
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_by_content_type_then_extension() {
        use AttachmentKind::*;
        assert_eq!(classify_attachment("application/pdf", None), Pdf);
        assert_eq!(classify_attachment("", Some("C:\\a\\paper.PDF")), Pdf);
        assert_eq!(classify_attachment("text/html; charset=utf-8", None), Web);
        assert_eq!(classify_attachment("application/octet-stream", Some("b.epub")), Web);
        assert_eq!(classify_attachment("image/png", None), Image);
        assert_eq!(classify_attachment("", Some("scan.TIF")), Image);
        assert_eq!(classify_attachment("application/octet-stream", Some("fig.svg")), Image);
        assert_eq!(classify_attachment("image/heic", Some("a.heic")), External);
        assert_eq!(
            classify_attachment(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                Some("notes.docx")
            ),
            External
        );
        assert_eq!(classify_attachment("", Some("data.xlsx")), External);
        assert_eq!(classify_attachment("text/plain", None), External);
        assert_eq!(classify_attachment("", None), Pdf);
        assert_eq!(classify_attachment("image/vnd.djvu", Some("book.djvu")), External);
    }

    #[test]
    fn file_types_from_plugins_open_in_the_reader() {
        use zn_wasm_runtime::document_format::{self as formats, DocumentFormatManifestConfig};
        let config = DocumentFormatManifestConfig::parse_from_manifest(&serde_json::json!({
            "document_format": {
                "label": "Test pages",
                "extensions": ["zntestpages"],
                "mime_types": ["application/x-zinc-test-pages"]
            }
        }))
        .unwrap()
        .unwrap();
        let before = formats::registered();
        let mut with_test = before.iter().map(|f| (**f).clone()).collect::<Vec<_>>();
        with_test.push(DocumentFormatRegistration {
            plugin_id: "test-pages@zinc.test".into(),
            plugin_name: "Test Pages".into(),
            config,
            wasm_path: "/nowhere/plugin.wasm".into(),
            cwasm_path: "/nowhere/plugin.format.cwasm".into(),
        });
        formats::publish(with_test);

        use AttachmentKind::*;
        assert_eq!(classify_attachment("application/x-zinc-test-pages", None), Pdf);
        assert_eq!(classify_attachment("application/octet-stream", Some("/a/b.ZNTESTPAGES")), Pdf);
        assert_eq!(classify_attachment("", Some(r"C:\a\b.zntestpages")), Pdf);
        assert_eq!(reader_type_label("", Some("b.zntestpages")), "Test pages");
        assert_eq!(reader_type_label("application/pdf", Some("b.zntestpages")), "PDF");
        assert_eq!(classify_attachment("application/pdf", None), Pdf);

        formats::publish(before.iter().map(|f| (**f).clone()).collect());
        assert_eq!(classify_attachment("", Some("b.zntestpages")), External);
    }
}

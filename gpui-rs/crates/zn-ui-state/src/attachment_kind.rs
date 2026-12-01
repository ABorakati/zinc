//! Decides how an attachment is opened: in the PDF reader, in a web tab (saved pages and
//! e-books), in the simple image viewer, or with the computer's default app.

use std::path::Path;

/// How an attachment should be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    /// PDF reader tab.
    Pdf,
    /// Web tab: saved web page (HTML) or e-book (EPUB).
    Web,
    /// Image viewer tab (see [`image_mime_for`] for the formats).
    Image,
    /// Anything else (Word, Excel, text, archives, ...): the computer's default app.
    External,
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
    }
}

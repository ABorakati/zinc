//! Inline images: decodes `data:` URLs (and library attachments through a host
//! callback) into pictures GPUI can paint, once per image node.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, ImageFormat, RenderImage};
use serde_json::Value;

/// Host callback: the image bytes that an attachment key names.
pub type ImageResolver = Rc<dyn Fn(&str) -> Option<Vec<u8>>>;

/// Decoded pictures shared by every block of one editor.
pub type ImageStore = Rc<RefCell<Images>>;

const MAX_DECODED: usize = 128;

#[derive(Default)]
pub struct Images {
    resolver: Option<ImageResolver>,
    decoded: HashMap<usize, Decoded>,
}

struct Decoded {
    /// Keeps the allocation alive, so the address used as the key is never reused.
    _attrs: Arc<Value>,
    image: Option<Arc<RenderImage>>,
}

impl Images {
    pub fn set_resolver(&mut self, resolver: Option<ImageResolver>) {
        self.resolver = resolver;
        self.decoded.clear();
    }

    pub fn clear(&mut self) {
        self.decoded.clear();
    }

    /// The picture of an image node. `None` when the node has neither a
    /// `data:` source nor an attachment the host can supply.
    pub fn get(&mut self, attrs: &Arc<Value>, cx: &App) -> Option<Arc<RenderImage>> {
        let key = Arc::as_ptr(attrs) as usize;
        if let Some(d) = self.decoded.get(&key) {
            return d.image.clone();
        }
        let image = self
            .load(attrs)
            .and_then(|(format, bytes)| gpui::Image::from_bytes(format, bytes).to_image_data(cx.svg_renderer()).ok());
        if self.decoded.len() >= MAX_DECODED {
            self.decoded.clear();
        }
        self.decoded.insert(key, Decoded { _attrs: attrs.clone(), image: image.clone() });
        image
    }

    fn load(&self, attrs: &Value) -> Option<(ImageFormat, Vec<u8>)> {
        if let Some(src) = attrs.get("src").and_then(Value::as_str).filter(|s| s.starts_with("data:")) {
            return decode_data_url(src);
        }
        let key = attrs.get("attachmentKey").and_then(Value::as_str).filter(|k| !k.is_empty())?;
        let bytes = (self.resolver.as_ref()?)(key)?;
        let format = sniff(&bytes)?;
        Some((format, bytes))
    }
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    Some(out)
}

/// The image format from a file's first bytes.
pub fn sniff(b: &[u8]) -> Option<ImageFormat> {
    if b.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(ImageFormat::Png)
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if b.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else if b.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        let head = String::from_utf8_lossy(&b[..b.len().min(256)]).to_ascii_lowercase();
        head.contains("<svg").then_some(ImageFormat::Svg)
    }
}

/// `data:image/png;base64,...` to its format and bytes.
pub fn decode_data_url(src: &str) -> Option<(ImageFormat, Vec<u8>)> {
    let (meta, data) = src.strip_prefix("data:")?.split_once(',')?;
    if !meta.ends_with(";base64") {
        return None;
    }
    let bytes = base64_decode(data)?;
    let format = sniff(&bytes)?;
    Some((format, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes() {
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
        assert_eq!(base64_decode("TQ==").unwrap(), b"M");
        assert!(base64_decode("a$b").is_none());
    }

    #[test]
    fn data_urls_decode_by_content() {
        // "\x89PNG" + 2 bytes.
        let (format, bytes) = decode_data_url("data:image/png;base64,iVBORwEC").unwrap();
        assert_eq!(format, ImageFormat::Png);
        assert_eq!(bytes, [0x89, b'P', b'N', b'G', 1, 2]);
        assert!(decode_data_url("data:text/plain,hello").is_none());
        assert!(decode_data_url("https://example.org/a.png").is_none());
    }
}

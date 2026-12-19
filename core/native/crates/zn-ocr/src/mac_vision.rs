//! macOS native OCR backend using Apple Vision `VNRecognizeTextRequest`.
//!
//! Adapted from `anomalyco/darkline` (`crates/ocr/src/vision.rs`, Apache-2.0 / MIT).

use std::sync::OnceLock;

use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_core_foundation::{CFData, CGPoint};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSRange, NSString};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRectangleObservation,
    VNRequest, VNRequestTextRecognitionLevel,
};
use zn_base::error::{CoreError, CoreResult};

use crate::{OcrImageRef, OcrOptions, OcrWord, Quad2D, is_cjk, quad_to_norm_rect};

fn supported_languages() -> &'static [String] {
    static LANGS: OnceLock<Vec<String>> = OnceLock::new();
    LANGS.get_or_init(|| {
        autoreleasepool(|_| {
            let req = VNRecognizeTextRequest::new();
            req.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
            // SAFETY: `req` is a freshly initialized `VNRecognizeTextRequest` on the current
            // autorelease pool; querying its supported recognition languages is read-only.
            unsafe { req.supportedRecognitionLanguagesAndReturnError() }
                .map(|arr| arr.iter().map(|s| s.to_string()).collect())
                .unwrap_or_default()
        })
    })
}

fn match_language(tag: &str) -> Option<String> {
    let target = tag.to_ascii_lowercase();
    let langs = supported_languages();
    if let Some(exact) = langs.iter().find(|l| l.to_ascii_lowercase() == target) {
        return Some(exact.clone());
    }
    let alias = match target.as_str() {
        "zh" | "zh-cn" | "zh-sg" => "zh-hans",
        "zh-tw" | "zh-hk" => "zh-hant",
        _ => target.as_str(),
    };
    let primary = alias.split(['-', '_']).next().unwrap_or(alias);
    langs
        .iter()
        .find(|l| {
            let ll = l.to_ascii_lowercase();
            ll == alias
                || ll.starts_with(&format!("{alias}-"))
                || (!alias.contains('-') && ll.split('-').next() == Some(primary))
        })
        .cloned()
}

/// Returns `true` when Apple Vision reports at least one supported recognition language.
pub(crate) fn available() -> bool {
    !supported_languages().is_empty()
}

/// Run Apple Vision `VNRecognizeTextRequest` (revision 3, accurate level) on `image`.
///
/// Vision returns normalized coordinates with a bottom-left origin; all quads are flipped into
/// top-left clockwise pixel coordinates `[tl, tr, br, bl]`.
pub(crate) fn recognize(image: OcrImageRef<'_>, opts: &OcrOptions) -> CoreResult<Vec<OcrWord>> {
    let (w, h) = (image.width as usize, image.height as usize);
    let mut rgbx = Vec::with_capacity(w * h * 4);
    for y in 0..image.height {
        for x in 0..image.width {
            let [r, g, b] = image.rgb(x, y);
            rgbx.extend_from_slice(&[r, g, b, 255]);
        }
    }

    autoreleasepool(|_| {
        let data = CFData::from_bytes(&rgbx);
        let provider = CGDataProvider::with_cf_data(Some(&data))
            .ok_or_else(|| CoreError::Io("failed to create CGDataProvider".into()))?;
        let space = CGColorSpace::new_device_rgb()
            .ok_or_else(|| CoreError::Io("failed to create CGColorSpace".into()))?;
        // SAFETY: `rgbx` is copied/retained via `CFData` inside `provider`, has exact length
        // `w * h * 4` matching 8 bpc / 32 bpp / `w * 4` bytes per row, and `decode` is null.
        let cg = unsafe {
            CGImage::new(
                w,
                h,
                8,
                32,
                w * 4,
                Some(&space),
                CGBitmapInfo(CGImageAlphaInfo::NoneSkipLast.0),
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }
        .ok_or_else(|| CoreError::Io("CGImageCreate failed".into()))?;

        let req = VNRecognizeTextRequest::new();
        req.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        req.setUsesLanguageCorrection(true);

        let langs: Vec<String> = opts
            .languages
            .iter()
            .filter_map(|tag| match_language(tag))
            .collect();
        if langs.is_empty() {
            req.setAutomaticallyDetectsLanguage(true);
        } else {
            let ns: Vec<Retained<NSString>> = langs.iter().map(|l| NSString::from_str(l)).collect();
            req.setRecognitionLanguages(&NSArray::from_retained_slice(&ns));
        }
        // SAFETY: Revision 3 is the standard accurate multilingual text recognizer on macOS 13+.
        unsafe { req.setRevision(3) };

        // SAFETY: `cg` is a valid immutable `CGImage` alive for the entire synchronous request,
        // and the options dictionary is an empty valid `NSDictionary`.
        let handler = unsafe {
            VNImageRequestHandler::initWithCGImage_options(
                VNImageRequestHandler::alloc(),
                &cg,
                &NSDictionary::new(),
            )
        };
        let as_req: &VNRequest = &req;
        let reqs = NSArray::from_slice(&[as_req]);
        handler
            .performRequests_error(&reqs)
            .map_err(|err| CoreError::Io(format!("Apple Vision OCR error: {}", err.localizedDescription())))?;

        let Some(results) = req.results() else {
            return Ok(Vec::new());
        };

        let to_px = |p: CGPoint| [p.x * w as f64, (1.0 - p.y) * h as f64];
        let mut words = Vec::new();
        for (line_idx, obs) in results.iter().enumerate() {
            let Some(top) = obs.topCandidates(1).firstObject() else {
                continue;
            };
            let text = top.string().to_string();
            let total_u16 = text.encode_utf16().count().max(1);
            // SAFETY: Corner accessors on a completed `VNRecognizedTextObservation` returned by
            // `performRequests:error:` return initialized normalized `CGPoint`s.
            let line_quad: Quad2D = unsafe {
                [
                    to_px(obs.topLeft()),
                    to_px(obs.topRight()),
                    to_px(obs.bottomRight()),
                    to_px(obs.bottomLeft()),
                ]
            };
            let conf = top.confidence();

            for (word_text, u16_start, u16_len) in split_words(&text) {
                let pixel_quad = word_quad(&top, u16_start, u16_len, &to_px).unwrap_or_else(|| {
                    let t0 = u16_start as f64 / total_u16 as f64;
                    let t1 = (u16_start + u16_len) as f64 / total_u16 as f64;
                    sub_quad(line_quad, t0, t1)
                });
                words.push(OcrWord {
                    text: word_text,
                    pixel_quad,
                    norm_rect: quad_to_norm_rect(pixel_quad, image.width, image.height),
                    confidence: conf,
                    line_index: line_idx as u32,
                });
            }
        }
        Ok(words)
    })
}

fn word_quad(
    top: &VNRecognizedText,
    start: usize,
    len: usize,
    to_px: &impl Fn(CGPoint) -> [f64; 2],
) -> Option<Quad2D> {
    // SAFETY: `VNRecognizedText` implements `-boundingBoxForRange:error:` on macOS 10.15+,
    // returning `VNRectangleObservation *` (or setting `error` and returning nil) for a UTF-16
    // range within `top.string()`.
    let res: Result<Retained<VNRectangleObservation>, Retained<NSError>> =
        unsafe { objc2::msg_send![top, boundingBoxForRange: NSRange::new(start, len), error: _] };
    let rect_obs = res.ok()?;
    // SAFETY: `rect_obs` is a valid `VNRectangleObservation` returned by Vision.
    unsafe {
        Some([
            to_px(rect_obs.topLeft()),
            to_px(rect_obs.topRight()),
            to_px(rect_obs.bottomRight()),
            to_px(rect_obs.bottomLeft()),
        ])
    }
}

fn lerp(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn sub_quad(q: Quad2D, t0: f64, t1: f64) -> Quad2D {
    [
        lerp(q[0], q[1], t0),
        lerp(q[0], q[1], t1),
        lerp(q[3], q[2], t1),
        lerp(q[3], q[2], t0),
    ]
}

fn split_words(s: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_start = 0usize;
    let mut pos = 0usize;
    for ch in s.chars() {
        let n = ch.len_utf16();
        if ch.is_whitespace() || is_cjk(ch) {
            if !cur.is_empty() {
                let len = cur.encode_utf16().count();
                out.push((std::mem::take(&mut cur), cur_start, len));
            }
            if is_cjk(ch) && !ch.is_whitespace() {
                out.push((ch.to_string(), pos, n));
            }
        } else {
            if cur.is_empty() {
                cur_start = pos;
            }
            cur.push(ch);
        }
        pos += n;
    }
    if !cur.is_empty() {
        let len = cur.encode_utf16().count();
        out.push((cur, cur_start, len));
    }
    out
}

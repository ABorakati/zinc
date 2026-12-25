//! Pure-Rust and OS-native scanned PDF OCR engine, image preprocessing, and glyphless Type 3
//! searchable text layer builder for Zinc.
//!
//! Adapted from:
//! - `anomalyco/darkline` (`crates/ocr` and `crates/ops/src/edit/scan.rs`, Apache-2.0 / MIT)
//! - `storytold/pdfcraft` (`crates/ocr/src/preprocess.rs`, Apache-2.0 / MIT)

pub mod models;
pub mod paddle;
pub mod page;
pub mod preprocess;
pub mod text_layer;
pub mod untangle;

#[cfg(target_os = "macos")]
mod mac_vision;
#[cfg(target_os = "windows")]
mod win_ocr;

use serde::{Deserialize, Serialize};
use zn_base::error::{CoreError, CoreResult};

pub use paddle::{DetParams, PaddleOcrBackend, PaddleOcrModels, RtenPaddleBackend};
pub use page::{PageRaster, RecognisedPage, recognise_page};
pub use preprocess::{InverseTransform, Preprocessed, is_blank_page};
pub use text_layer::{Type3FontDef, Type3TextLayer, build_type3_ocr_layer};
pub use untangle::{format_reading_text, untangle_words};

/// Selectable OCR backend strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrBackendKind {
    /// Automatically chooses OS native (`WindowsMediaOcr` on Windows, `AppleVision` on macOS)
    /// when available, falling back to pure-Rust `PaddleRten` if models are loaded.
    #[default]
    Auto,
    WindowsMediaOcr,
    AppleVision,
    PaddleRten,
}

/// Optional pure-Rust preprocessing steps run before OCR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PreprocessOptions {
    pub auto_rotate: bool,
    pub deskew: bool,
    pub denoise: bool,
    pub binarize: bool,
}

impl PreprocessOptions {
    /// Returns `true` when at least one preprocessing step is enabled.
    pub fn any(&self) -> bool {
        self.auto_rotate || self.deskew || self.denoise || self.binarize
    }
}

/// Per-page OCR configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrOptions {
    pub backend: OcrBackendKind,
    /// Preferred BCP-47 language tags (e.g. `["en"]`). Empty uses user profile / auto default.
    pub languages: Vec<String>,
    /// Minimum word confidence in `[0.0, 1.0]` (default `0.45`).
    pub min_confidence: f32,
    /// Skip blank / near-blank pages without running heavy ML passes (default `true`).
    pub skip_blank: bool,
    /// Max detector side in pixels for `PaddleRten` (default `960`).
    pub detect_max_side: u32,
    pub preprocess: PreprocessOptions,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            backend: OcrBackendKind::Auto,
            languages: Vec::new(),
            min_confidence: 0.45,
            skip_blank: true,
            detect_max_side: 960,
            preprocess: PreprocessOptions::default(),
        }
    }
}

/// Top-left clockwise 4-corner quad in pixel or PDF point space:
/// `[top_left, top_right, bottom_right, bottom_left]`.
pub type Quad2D = [[f64; 2]; 4];

/// Single recognized word with original-image quad, normalized rect, confidence, and line index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrWord {
    pub text: String,
    /// Clockwise quad in original input image pixel coordinates `(0..width, 0..height)`.
    pub pixel_quad: Quad2D,
    /// Top-left normalized `[0.0, 1.0]` axis-aligned bounding box `[x, y, w, h]`.
    pub norm_rect: [f32; 4],
    pub confidence: f32,
    pub line_index: u32,
}

/// Recognized text and word geometry for one scanned page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrPageResult {
    pub backend_used: String,
    pub width: u32,
    pub height: u32,
    /// Full recognized page text in reading order (lines joined with `\n`, paragraphs with `\n\n`).
    pub text: String,
    pub words: Vec<OcrWord>,
    /// Detected skew angle in degrees if deskew ran.
    pub skew_degrees: f32,
}

/// RGBA8 or BGRA8 raster input view.
#[derive(Debug, Clone, Copy)]
pub enum RasterPixelFormat {
    Rgba8,
    Bgra8,
}

/// Borrowed raster bitmap for a single rendered PDF page.
#[derive(Debug, Clone, Copy)]
pub struct OcrImageRef<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub format: RasterPixelFormat,
    pub dpi: f32,
}

impl OcrImageRef<'_> {
    /// Read RGB bytes of pixel `(x, y)`, clamping to image bounds.
    #[inline]
    pub(crate) fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let cx = x.min(self.width.saturating_sub(1)) as usize;
        let cy = y.min(self.height.saturating_sub(1)) as usize;
        let offset = (cy * self.width as usize + cx) * 4;
        if offset + 3 >= self.data.len() {
            return [255, 255, 255];
        }
        match self.format {
            RasterPixelFormat::Rgba8 => [self.data[offset], self.data[offset + 1], self.data[offset + 2]],
            RasterPixelFormat::Bgra8 => [self.data[offset + 2], self.data[offset + 1], self.data[offset]],
        }
    }

    /// Read RGBA bytes of pixel `(x, y)`, clamping to image bounds.
    #[inline]
    pub fn rgba(&self, x: u32, y: u32) -> [u8; 4] {
        let cx = x.min(self.width.saturating_sub(1)) as usize;
        let cy = y.min(self.height.saturating_sub(1)) as usize;
        let offset = (cy * self.width as usize + cx) * 4;
        if offset + 3 >= self.data.len() {
            return [255, 255, 255, 255];
        }
        match self.format {
            RasterPixelFormat::Rgba8 => [
                self.data[offset],
                self.data[offset + 1],
                self.data[offset + 2],
                self.data[offset + 3],
            ],
            RasterPixelFormat::Bgra8 => [
                self.data[offset + 2],
                self.data[offset + 1],
                self.data[offset],
                self.data[offset + 3],
            ],
        }
    }
}

/// Convert a pixel-space quad into a clamped top-left normalized `[x, y, w, h]` rectangle.
pub(crate) fn quad_to_norm_rect(quad: Quad2D, width: u32, height: u32) -> [f32; 4] {
    if width == 0 || height == 0 {
        return [0.0; 4];
    }
    let wf = f64::from(width);
    let hf = f64::from(height);
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for [px, py] in quad {
        if px.is_finite() && py.is_finite() {
            x0 = x0.min(px);
            y0 = y0.min(py);
            x1 = x1.max(px);
            y1 = y1.max(py);
        }
    }
    if !x0.is_finite() {
        return [0.0; 4];
    }
    let nx0 = (x0 / wf).clamp(0.0, 1.0);
    let ny0 = (y0 / hf).clamp(0.0, 1.0);
    let nx1 = (x1 / wf).clamp(nx0, 1.0);
    let ny1 = (y1 / hf).clamp(ny0, 1.0);
    [nx0 as f32, ny0 as f32, (nx1 - nx0) as f32, (ny1 - ny0) as f32]
}

/// Check whether a Unicode scalar value belongs to a CJK / East Asian script written without
/// ASCII spaces between adjacent characters.
#[inline]
pub(crate) fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x3190..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
            | 0x3000..=0x303F
    )
}

/// Returns `true` when zero-download OS native OCR (`Windows.Media.Ocr` or Apple Vision) is
/// available on the current host.
pub fn has_native_os_ocr() -> bool {
    #[cfg(target_os = "windows")]
    {
        return win_ocr::available();
    }
    #[cfg(target_os = "macos")]
    {
        return mac_vision::available();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        false
    }
}

fn validate_image(image: OcrImageRef<'_>) -> CoreResult<()> {
    if image.width == 0 || image.height == 0 {
        return Err(CoreError::InvalidInput("OCR image dimensions must be non-zero".into()));
    }
    if image.width > preprocess::MAX_SIDE || image.height > preprocess::MAX_SIDE {
        return Err(CoreError::InvalidInput(format!(
            "OCR image side exceeds maximum ({}x{}, max {})",
            image.width,
            image.height,
            preprocess::MAX_SIDE
        )));
    }
    let pixels = (image.width as usize)
        .checked_mul(image.height as usize)
        .ok_or_else(|| CoreError::InvalidInput("OCR image pixel count overflow".into()))?;
    if pixels > preprocess::MAX_PIXELS {
        return Err(CoreError::InvalidInput(format!(
            "OCR image area exceeds maximum ({pixels} pixels, max {})",
            preprocess::MAX_PIXELS
        )));
    }
    let required = pixels
        .checked_mul(4)
        .ok_or_else(|| CoreError::InvalidInput("OCR image buffer size overflow".into()))?;
    if image.data.len() < required {
        return Err(CoreError::InvalidInput(format!(
            "OCR image buffer too short: got {} bytes, expected at least {required}",
            image.data.len()
        )));
    }
    Ok(())
}

/// Put words found on the preprocessed image into reading order, map them back to the input
/// image, and return their text. The order is decided before mapping back: on a skewed page the
/// end of a line lies lower or higher than its start by more than a line's height.
pub(crate) fn in_reading_order(
    words: &mut Vec<OcrWord>,
    min_confidence: f32,
    upright: (u32, u32),
    back: &InverseTransform,
    original: (u32, u32),
) -> String {
    untangle_words(words, min_confidence, upright.0, upright.1);
    let text = format_reading_text(words, upright.1);
    for word in words {
        word.pixel_quad = back.map_quad(word.pixel_quad);
        word.norm_rect = quad_to_norm_rect(word.pixel_quad, original.0, original.1);
    }
    text
}

/// Run OCR on a single rendered page bitmap, applying optional `preprocess` (`deskew`, `sauvola`,
/// etc.), mapping all word quads through the exact `f64` `InverseTransform` back into original
/// `image` coordinates, and running `untangle_words` to resolve horizontal overlaps & sort into
/// multi-column reading order.
pub fn recognize_page(
    image: OcrImageRef<'_>,
    opts: &OcrOptions,
    paddle_models: Option<&PaddleOcrModels>,
) -> CoreResult<OcrPageResult> {
    validate_image(image)?;

    if opts.skip_blank && is_blank_page(image) {
        return Ok(OcrPageResult {
            backend_used: "skipped_blank".to_string(),
            width: image.width,
            height: image.height,
            text: String::new(),
            words: Vec::new(),
            skew_degrees: 0.0,
        });
    }

    let prep = preprocess::preprocess(image, &opts.preprocess)?;
    let proc_ref = prep.image.as_ref(prep.dpi);

    let (backend_used, mut raw_words) = match opts.backend {
        OcrBackendKind::WindowsMediaOcr => run_windows(proc_ref, opts)?,
        OcrBackendKind::AppleVision => run_macos(proc_ref, opts)?,
        OcrBackendKind::PaddleRten => {
            let models = paddle_models.ok_or_else(|| {
                CoreError::InvalidInput("PaddleRten backend selected but no models were provided".into())
            })?;
            (models.backend_name().to_string(), paddle::recognize(models, proc_ref, opts)?)
        }
        OcrBackendKind::Auto => run_auto(proc_ref, opts, paddle_models)?,
    };

    let text = in_reading_order(
        &mut raw_words,
        opts.min_confidence,
        (prep.image.width, prep.image.height),
        &prep.inverse_transform,
        (image.width, image.height),
    );

    Ok(OcrPageResult {
        backend_used,
        width: image.width,
        height: image.height,
        text,
        words: raw_words,
        skew_degrees: prep.skew_degrees,
    })
}

fn run_windows(image: OcrImageRef<'_>, opts: &OcrOptions) -> CoreResult<(String, Vec<OcrWord>)> {
    #[cfg(target_os = "windows")]
    {
        let words = win_ocr::recognize(image, opts)?;
        Ok(("windows_media_ocr".to_string(), words))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (image, opts);
        Err(CoreError::Unsupported("Windows.Media.Ocr is only available on Windows".into()))
    }
}

fn run_macos(image: OcrImageRef<'_>, opts: &OcrOptions) -> CoreResult<(String, Vec<OcrWord>)> {
    #[cfg(target_os = "macos")]
    {
        let words = mac_vision::recognize(image, opts)?;
        Ok(("apple_vision".to_string(), words))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (image, opts);
        Err(CoreError::Unsupported("Apple Vision OCR is only available on macOS".into()))
    }
}

fn run_auto(
    image: OcrImageRef<'_>,
    opts: &OcrOptions,
    paddle_models: Option<&PaddleOcrModels>,
) -> CoreResult<(String, Vec<OcrWord>)> {
    #[cfg(target_os = "windows")]
    if win_ocr::available() {
        match win_ocr::recognize(image, opts) {
            Ok(words) => return Ok(("windows_media_ocr".to_string(), words)),
            Err(err) if paddle_models.is_none() => return Err(err),
            Err(_) => {}
        }
    }

    #[cfg(target_os = "macos")]
    if mac_vision::available() {
        match mac_vision::recognize(image, opts) {
            Ok(words) => return Ok(("apple_vision".to_string(), words)),
            Err(err) if paddle_models.is_none() => return Err(err),
            Err(_) => {}
        }
    }

    if let Some(models) = paddle_models {
        let words = paddle::recognize(models, image, opts)?;
        return Ok((models.backend_name().to_string(), words));
    }

    Err(CoreError::Unsupported(
        "no native OS OCR engine is available and no Paddle OCR models were loaded".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_blank_short_circuits_white_page_quickly() {
        let (w, h) = (600u32, 800u32);
        let data = vec![255u8; (w * h * 4) as usize];
        let img = OcrImageRef {
            data: &data,
            width: w,
            height: h,
            format: RasterPixelFormat::Rgba8,
            dpi: 150.0,
        };
        let opts = OcrOptions {
            skip_blank: true,
            ..Default::default()
        };
        #[cfg(not(target_arch = "wasm32"))]
        let t0 = std::time::Instant::now();
        let res = recognize_page(img, &opts, None).expect("blank page should short-circuit");
        #[cfg(not(target_arch = "wasm32"))]
        assert!(t0.elapsed().as_millis() < 50, "blank short-circuit took {:?}", t0.elapsed());
        assert_eq!(res.backend_used, "skipped_blank");
        assert!(res.text.is_empty());
        assert!(res.words.is_empty());
    }
}

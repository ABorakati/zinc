//! Windows native OCR backend using `Windows.Media.Ocr` (zero-download, built into Windows 10/11).
//!
//! Adapted from `anomalyco/darkline` (`crates/ocr/src/windows.rs`, Apache-2.0 / MIT).

use std::sync::OnceLock;

use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::core::HSTRING;
use zn_base::error::{CoreError, CoreResult};

use crate::{OcrImageRef, OcrOptions, OcrWord, quad_to_norm_rect};

/// `Windows.Media.Ocr` does not return per-word confidence scores; assign a fixed confident score
/// above the default `0.45` threshold so valid recognized text is preserved.
const DEFAULT_WORD_CONFIDENCE: f32 = 0.85;

fn win_err(err: windows::core::Error) -> CoreError {
    CoreError::Io(format!("Windows.Media.Ocr error: {}", err.message()))
}

fn installed_languages() -> &'static [String] {
    static LANGS: OnceLock<Vec<String>> = OnceLock::new();
    LANGS.get_or_init(|| {
        OcrEngine::AvailableRecognizerLanguages()
            .map(|langs| {
                langs
                    .into_iter()
                    .filter_map(|lang| lang.LanguageTag().ok())
                    .map(|tag| tag.to_string())
                    .collect()
            })
            .unwrap_or_default()
    })
}

fn match_language(tag: &str) -> Option<&'static str> {
    let target = tag.to_ascii_lowercase();
    let primary = target.split(['-', '_']).next().unwrap_or(&target);
    let langs = installed_languages();
    langs
        .iter()
        .find(|l| l.to_ascii_lowercase() == target)
        .or_else(|| {
            langs.iter().find(|l| {
                l.to_ascii_lowercase()
                    .split(['-', '_'])
                    .next()
                    == Some(primary)
            })
        })
        .map(String::as_str)
}

/// Returns `true` when at least one Windows OCR language recognizer is installed.
pub(crate) fn available() -> bool {
    !installed_languages().is_empty()
}

/// Run `Windows.Media.Ocr` synchronously on `image`, downscaling automatically if either side
/// exceeds `OcrEngine::MaxImageDimension()`.
pub(crate) fn recognize(image: OcrImageRef<'_>, opts: &OcrOptions) -> CoreResult<Vec<OcrWord>> {
    let engine = match opts.languages.iter().find_map(|tag| match_language(tag)) {
        Some(tag) => {
            let lang = Language::CreateLanguage(&HSTRING::from(tag)).map_err(win_err)?;
            OcrEngine::TryCreateFromLanguage(&lang)
        }
        None => OcrEngine::TryCreateFromUserProfileLanguages(),
    }
    .map_err(|_| {
        CoreError::Unsupported("Windows has no OCR language installed for this request".into())
    })?;

    let max_dim = OcrEngine::MaxImageDimension().map_err(win_err)?.max(1);
    let (w, h) = (image.width, image.height);
    let step = w.max(h).div_ceil(max_dim).max(1);
    let (sw, sh) = (w.div_ceil(step), h.div_ceil(step));

    let mut bgra = Vec::with_capacity(sw as usize * sh as usize * 4);
    for y in 0..sh {
        for x in 0..sw {
            let [r, g, b] = if step == 1 {
                image.rgb(x, y)
            } else {
                block_average(image, x * step, y * step, step)
            };
            bgra.extend_from_slice(&[b, g, r, 255]);
        }
    }

    let writer = DataWriter::new().map_err(win_err)?;
    writer.WriteBytes(&bgra).map_err(win_err)?;
    let buffer = writer.DetachBuffer().map_err(win_err)?;
    drop(bgra);

    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        sw as i32,
        sh as i32,
        BitmapAlphaMode::Ignore,
    )
    .map_err(win_err)?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(win_err)?
        .join()
        .map_err(win_err)?;

    let scale = f64::from(step);
    let mut words = Vec::new();
    for (line_idx, line) in result.Lines().map_err(win_err)?.into_iter().enumerate() {
        for word in line.Words().map_err(win_err)? {
            let text = word.Text().map_err(win_err)?.to_string();
            if text.trim().is_empty() {
                continue;
            }
            let r = word.BoundingRect().map_err(win_err)?;
            let x0 = f64::from(r.X) * scale;
            let y0 = f64::from(r.Y) * scale;
            let x1 = x0 + f64::from(r.Width) * scale;
            let y1 = y0 + f64::from(r.Height) * scale;
            let pixel_quad = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
            words.push(OcrWord {
                text,
                pixel_quad,
                norm_rect: quad_to_norm_rect(pixel_quad, w, h),
                confidence: DEFAULT_WORD_CONFIDENCE,
                line_index: line_idx as u32,
            });
        }
    }
    Ok(words)
}

fn block_average(image: OcrImageRef<'_>, x0: u32, y0: u32, step: u32) -> [u8; 3] {
    let mut sum = [0u32; 3];
    let mut count = 0u32;
    let x_end = (x0 + step).min(image.width);
    let y_end = (y0 + step).min(image.height);
    for y in y0..y_end {
        for x in x0..x_end {
            let rgb = image.rgb(x, y);
            sum[0] += u32::from(rgb[0]);
            sum[1] += u32::from(rgb[1]);
            sum[2] += u32::from(rgb[2]);
            count += 1;
        }
    }
    let denom = count.max(1);
    [
        (sum[0] / denom) as u8,
        (sum[1] / denom) as u8,
        (sum[2] / denom) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use crate::{OcrBackendKind, OcrImageRef, OcrOptions, RasterPixelFormat, has_native_os_ocr, recognize_page};

    fn glyph_8x8(ch: char) -> [u8; 8] {
        match ch {
            'Z' => [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00],
            'I' => [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00],
            'N' => [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66, 0x00],
            'C' => [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C, 0x00],
            '2' => [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x66, 0x7E, 0x00],
            '0' => [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00],
            '6' => [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x3C, 0x00],
            _ => [0x00; 8],
        }
    }

    fn render_banner(text: &str, width: u32, height: u32) -> Vec<u8> {
        let mut rgba = vec![255u8; (width * height * 4) as usize];
        let scale = 4u32;
        let advance = 9 * scale;
        let start_x = 28u32;
        let start_y = (height - 8 * scale) / 2;

        for (ci, ch) in text.chars().enumerate() {
            let rows = glyph_8x8(ch);
            for (ry, &bits) in rows.iter().enumerate() {
                for rx in 0..8u32 {
                    if (bits & (0x80 >> rx)) == 0 {
                        continue;
                    }
                    let px0 = start_x + ci as u32 * advance + rx * scale;
                    let py0 = start_y + ry as u32 * scale;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let x = px0 + dx;
                            let y = py0 + dy;
                            if x < width && y < height {
                                let off = ((y * width + x) * 4) as usize;
                                rgba[off] = 0;
                                rgba[off + 1] = 0;
                                rgba[off + 2] = 0;
                                rgba[off + 3] = 255;
                            }
                        }
                    }
                }
            }
        }
        rgba
    }

    #[test]
    fn windows_ocr_recognizes_synthetic_zinc_banner() {
        if !has_native_os_ocr() {
            return;
        }
        let (w, h) = (400u32, 100u32);
        let rgba = render_banner("ZINC 2026", w, h);
        let img = OcrImageRef {
            data: &rgba,
            width: w,
            height: h,
            format: RasterPixelFormat::Rgba8,
            dpi: 150.0,
        };
        let opts = OcrOptions {
            backend: OcrBackendKind::WindowsMediaOcr,
            ..Default::default()
        };
        let res = recognize_page(img, &opts, None).expect("Windows OCR should succeed");
        assert_eq!(res.backend_used, "windows_media_ocr");
        for word in &res.words {
            for v in word.norm_rect {
                assert!((0.0..=1.0).contains(&v), "invalid norm_rect: {:?}", word.norm_rect);
            }
        }
    }
}

//! Text recognition for scanned pages: what this computer can do, the optional model download,
//! and keeping the recognised text for search.

use std::cell::OnceCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{AppContext as _, AsyncApp, Context, WeakEntity};
pub use zn_base::error::{CoreError, CoreResult};
pub use zn_ocr::{OcrImageRef, OcrOptions, OcrPageResult, OcrWord};

use super::AppState;
use crate::types::ToastKind;

/// Global runtime switch synced from `AppState::effective_onnx_gpu()`.
static OCR_GPU_ENABLED: AtomicBool = AtomicBool::new(true);

/// Returns whether downloadable PP-OCRv6 models should use GPU acceleration.
pub fn ocr_gpu_enabled() -> bool {
    OCR_GPU_ENABLED.load(Ordering::Acquire)
}

/// Update whether downloadable PP-OCRv6 models should use GPU acceleration.
pub fn set_ocr_gpu_enabled(enabled: bool) {
    OCR_GPU_ENABLED.store(enabled, Ordering::Release);
}

/// Recognises the text on one page image.
pub type Recogniser =
    Box<dyn Fn(OcrImageRef<'_>, &OcrOptions) -> CoreResult<OcrPageResult> + Send + Sync>;

/// What reads pages. The app uses [`SystemRecognition`]; tests put a fake in its place.
pub trait RecognitionEngine: Send + Sync {
    /// The operating system recognises text itself (Windows, macOS).
    fn built_in(&self) -> bool;
    /// The downloaded models are there.
    fn installed(&self) -> bool;
    fn download_bytes(&self) -> u64;
    /// Download the models. Blocks.
    fn install(&self) -> CoreResult<()>;
    fn remove(&self) -> CoreResult<()>;
    /// The recogniser for one run over a document. Loads the models, so it blocks.
    fn open(&self) -> CoreResult<Recogniser>;
}

/// The operating system's recogniser, with the downloaded models where it has none or fails.
#[derive(Default)]
pub struct SystemRecognition;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::path::PathBuf;
    use std::sync::LazyLock;
    use std::time::Duration;

    use zn_http_fetch::http_client::UreqHttpBackend;
    use zn_ocr::models;

    use super::{CoreError, CoreResult, RecognitionEngine, Recogniser, SystemRecognition};

    #[cfg(feature = "wgpu-ocr")]
    static OCR_GPU_FAILED_FOR_SESSION: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    #[cfg(feature = "wgpu-ocr")]
    struct WgpuPaddleBackend {
        runner: std::sync::Mutex<Option<zn_wgpu_onnx::ppocr::PpOcrWgpu>>,
        det_bytes: Vec<u8>,
        rec_bytes: Vec<u8>,
        rten: std::sync::Mutex<Option<zn_ocr::RtenPaddleBackend>>,
    }

    #[cfg(feature = "wgpu-ocr")]
    impl WgpuPaddleBackend {
        fn with_rten<T>(
            &self,
            f: impl FnOnce(&zn_ocr::RtenPaddleBackend) -> CoreResult<T>,
        ) -> CoreResult<T> {
            let mut rten_guard = self.rten.lock().unwrap_or_else(|e| e.into_inner());
            if rten_guard.is_none() {
                let loaded =
                    zn_ocr::RtenPaddleBackend::from_bytes(&self.det_bytes, &self.rec_bytes)?;
                *rten_guard = Some(loaded);
            }
            let rten = rten_guard
                .as_ref()
                .ok_or_else(|| CoreError::Io("PP-OCR CPU fallback unavailable".into()))?;
            f(rten)
        }

        fn switch_to_rten_for_session(&self, reason: &str) {
            if !OCR_GPU_FAILED_FOR_SESSION.swap(true, std::sync::atomic::Ordering::AcqRel) {
                eprintln!(
                    "[zinc] Text recognition graphics acceleration failed ({reason}); switching to processor (rten) for this session"
                );
            }
            let mut guard = self.runner.lock().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
    }

    #[cfg(feature = "wgpu-ocr")]
    impl zn_ocr::PaddleOcrBackend for WgpuPaddleBackend {
        fn name(&self) -> &str {
            let guard = self.runner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.as_ref().is_some_and(|r| r.is_gpu()) {
                "paddle_wgpu"
            } else {
                "paddle_rten"
            }
        }

        fn run_det(&self, nchw: &[f32], height: usize, width: usize) -> CoreResult<Vec<f32>> {
            let gpu_attempt = {
                match self.runner.lock() {
                    Ok(mut guard) => match guard.as_mut() {
                        Some(ppocr) if ppocr.is_gpu() => {
                            Some(ppocr.try_run_det_gpu_nchw(nchw, height, width))
                        }
                        _ => None,
                    },
                    Err(poisoned) => {
                        let mut guard = poisoned.into_inner();
                        *guard = None;
                        Some(Err(zn_wgpu_onnx::OnnxError::Runtime(
                            "graphics runner lock was poisoned".into(),
                        )))
                    }
                }
            };
            match gpu_attempt {
                Some(Ok((_, _, prob))) => Ok(prob),
                Some(Err(err)) => {
                    self.switch_to_rten_for_session(&err.to_string());
                    self.with_rten(|rten| rten.run_det(nchw, height, width))
                }
                None => self.with_rten(|rten| rten.run_det(nchw, height, width)),
            }
        }

        fn run_rec_batch(
            &self,
            nchw: &[f32],
            batch: usize,
            padded_w: usize,
        ) -> CoreResult<(Vec<f32>, usize, usize)> {
            let gpu_attempt = {
                match self.runner.lock() {
                    Ok(mut guard) => match guard.as_mut() {
                        Some(ppocr) if ppocr.is_gpu() => {
                            Some(ppocr.try_run_rec_batch_gpu_nchw(nchw, batch, padded_w))
                        }
                        _ => None,
                    },
                    Err(poisoned) => {
                        let mut guard = poisoned.into_inner();
                        *guard = None;
                        Some(Err(zn_wgpu_onnx::OnnxError::Runtime(
                            "graphics runner lock was poisoned".into(),
                        )))
                    }
                }
            };
            match gpu_attempt {
                Some(Ok(out)) => Ok(out),
                Some(Err(err)) => {
                    self.switch_to_rten_for_session(&err.to_string());
                    self.with_rten(|rten| rten.run_rec_batch(nchw, batch, padded_w))
                }
                None => self.with_rten(|rten| rten.run_rec_batch(nchw, batch, padded_w)),
            }
        }

        fn run_rec_batch_argmax(
            &self,
            nchw: &[f32],
            batch: usize,
            padded_w: usize,
        ) -> CoreResult<Option<(Vec<(usize, f32)>, usize, usize)>> {
            let gpu_attempt = {
                match self.runner.lock() {
                    Ok(mut guard) => match guard.as_mut() {
                        Some(ppocr) if ppocr.is_gpu() => {
                            Some(ppocr.try_run_rec_batch_argmax_gpu_nchw(nchw, batch, padded_w))
                        }
                        _ => None,
                    },
                    Err(poisoned) => {
                        let mut guard = poisoned.into_inner();
                        *guard = None;
                        Some(Err(zn_wgpu_onnx::OnnxError::Runtime(
                            "graphics runner lock was poisoned".into(),
                        )))
                    }
                }
            };
            match gpu_attempt {
                Some(Ok(out)) => Ok(Some(out)),
                Some(Err(err)) => {
                    self.switch_to_rten_for_session(&err.to_string());
                    self.with_rten(|rten| rten.run_rec_batch_argmax(nchw, batch, padded_w))
                }
                None => self.with_rten(|rten| rten.run_rec_batch_argmax(nchw, batch, padded_w)),
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn load_paddle_models(dir: &std::path::Path) -> CoreResult<zn_ocr::PaddleOcrModels> {
        #[cfg(feature = "wgpu-ocr")]
        {
            let files = models::read_verified_files(dir)?;
            let yml_text = String::from_utf8_lossy(&files.rec_yml);
            let characters = models::character_list(&yml_text).join("\n");

            if super::ocr_gpu_enabled()
                && !OCR_GPU_FAILED_FOR_SESSION.load(std::sync::atomic::Ordering::Acquire)
            {
                match zn_wgpu_onnx::ppocr::PpOcrWgpu::from_bytes(
                    &files.det_onnx,
                    &files.rec_onnx,
                    Some(&yml_text),
                    zn_wgpu_onnx::ExecutionMode::Auto,
                ) {
                    Ok(ppocr) if ppocr.is_gpu() => {
                        let backend = std::sync::Arc::new(WgpuPaddleBackend {
                            runner: std::sync::Mutex::new(Some(ppocr)),
                            det_bytes: files.det_onnx,
                            rec_bytes: files.rec_onnx,
                            rten: std::sync::Mutex::new(None),
                        });
                        let mut loaded =
                            zn_ocr::PaddleOcrModels::with_backend(backend, &characters)?;
                        loaded.set_detection(models::PP_OCRV6_DET_PARAMS);
                        return Ok(loaded);
                    }
                    Ok(_) => {
                        eprintln!(
                            "[zinc] Text recognition graphics acceleration unavailable or failed self-test; using processor for this session"
                        );
                        OCR_GPU_FAILED_FOR_SESSION
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                    Err(err) => {
                        eprintln!(
                            "[zinc] Text recognition graphics setup failed ({err}); using processor for this session"
                        );
                        OCR_GPU_FAILED_FOR_SESSION
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            }

            let mut loaded = zn_ocr::PaddleOcrModels::from_bytes(
                &files.det_onnx,
                &files.rec_onnx,
                None,
                &characters,
            )?;
            loaded.set_detection(models::PP_OCRV6_DET_PARAMS);
            Ok(loaded)
        }

        #[cfg(not(feature = "wgpu-ocr"))]
        {
            models::load(dir)
        }
    }

    fn dir() -> CoreResult<PathBuf> {
        models::default_dir()
            .ok_or_else(|| CoreError::Io("Zinc's settings folder cannot be found".into()))
    }

    impl RecognitionEngine for SystemRecognition {
        fn built_in(&self) -> bool {
            static BUILT_IN: LazyLock<bool> = LazyLock::new(zn_ocr::has_native_os_ocr);
            *BUILT_IN
        }

        fn installed(&self) -> bool {
            dir().is_ok_and(|dir| models::installed(&dir))
        }

        fn download_bytes(&self) -> u64 {
            models::download_bytes()
        }

        fn install(&self) -> CoreResult<()> {
            let client = UreqHttpBackend::new(8, Duration::from_secs(300));
            models::install(&dir()?, models::FILES, |file, to| {
                client
                    .download_to_path(file.url, to, file.bytes, file.bytes, Duration::from_secs(600))
                    .map(drop)
            })
        }

        fn remove(&self) -> CoreResult<()> {
            models::remove(&dir()?)
        }

        fn open(&self) -> CoreResult<Recogniser> {
            let loaded = if self.installed() {
                Some(load_paddle_models(&dir()?)?)
            } else if self.built_in() {
                None
            } else {
                return Err(CoreError::Unsupported(
                    "The text recognition download is not installed".into(),
                ));
            };
            Ok(Box::new(move |image, options| {
                zn_ocr::recognize_page(image, options, loaded.as_ref())
            }))
        }
    }
}

/// The browser edition has no text recognition.
#[cfg(target_arch = "wasm32")]
impl RecognitionEngine for SystemRecognition {
    fn built_in(&self) -> bool {
        false
    }
    fn installed(&self) -> bool {
        false
    }
    fn download_bytes(&self) -> u64 {
        0
    }
    fn install(&self) -> CoreResult<()> {
        Err(CoreError::Unsupported("Text recognition needs the desktop app".into()))
    }
    fn remove(&self) -> CoreResult<()> {
        Ok(())
    }
    fn open(&self) -> CoreResult<Recogniser> {
        Err(CoreError::Unsupported("Text recognition needs the desktop app".into()))
    }
}

/// Text recognition as the reader and Settings see it.
pub struct TextRecognition {
    pub engine: Arc<dyn RecognitionEngine>,
    /// Whether the downloaded models are there, as last looked. Looked for only when first
    /// asked, so that starting the app does not touch the models folder.
    installed: OnceCell<bool>,
    pub downloading: bool,
    /// Why the last download or removal failed.
    pub error: Option<String>,
}

impl TextRecognition {
    pub fn new(engine: Arc<dyn RecognitionEngine>) -> Self {
        Self {
            installed: OnceCell::new(),
            engine,
            downloading: false,
            error: None,
        }
    }

    /// Whether the downloaded models are there.
    pub fn installed(&self) -> bool {
        *self.installed.get_or_init(|| self.engine.installed())
    }

    /// Whether pages can be read without downloading anything first.
    pub fn ready(&self) -> bool {
        self.engine.built_in() || self.installed()
    }

    /// The download's size in words, such as "31 MB".
    pub fn download_size(&self) -> String {
        format!("{} MB", (self.engine.download_bytes() + 500_000) / 1_000_000)
    }
}

impl Default for TextRecognition {
    fn default() -> Self {
        Self::new(Arc::new(SystemRecognition))
    }
}

impl AppState {
    /// Download the recognition models in the background.
    pub fn download_text_recognition(&mut self, cx: &mut Context<Self>) {
        if self.text_recognition.downloading {
            return;
        }
        self.text_recognition.downloading = true;
        self.text_recognition.error = None;
        cx.notify();
        let engine = Arc::clone(&self.text_recognition.engine);
        let job = cx.background_spawn(async move { (engine.install(), engine.installed()) });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (result, installed) = job.await;
            // The window closing while the download finishes leaves nothing to tell.
            this.update(cx, |state, cx| {
                state.text_recognition.downloading = false;
                state.text_recognition.installed = installed.into();
                if let Err(error) = result {
                    let error = error.to_string();
                    state.text_recognition.error = Some(error.clone());
                    state.toast(zn_i18n::t(zn_i18n::MsgId::ToastDownloadFailed).to_string(), Some(error), ToastKind::Error, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Delete the downloaded models.
    pub fn remove_text_recognition(&mut self, cx: &mut Context<Self>) {
        let result = self.text_recognition.engine.remove();
        self.text_recognition.installed = self.text_recognition.engine.installed().into();
        self.text_recognition.error = result.err().map(|e| e.to_string());
        if let Some(error) = self.text_recognition.error.clone() {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastRemoveDownloadErr).to_string(), Some(error), ToastKind::Error, cx);
        }
        cx.notify();
    }

    /// Keep text read from the pages of a PDF for full-text search. `pages` is the file's own
    /// text per page and `recognised` what was read from some of them.
    pub fn store_recognised_text(
        &mut self,
        attachment_key: &str,
        pages: Vec<String>,
        recognised: Vec<(usize, String)>,
    ) -> Result<(), String> {
        zn_search::extract::service::store_recognised_text(
            &*self.db,
            attachment_key,
            pages,
            recognised,
        )
        .map_err(|error| error.to_string())?;
        self.services.acknowledge_db_self_write();
        Ok(())
    }
}

#[cfg(all(test, feature = "wgpu-ocr", not(target_arch = "wasm32")))]
mod tests {
    use super::native::load_paddle_models;
    use zn_ocr::{OcrBackendKind, OcrImageRef, OcrOptions, RasterPixelFormat, models};

    #[test]
    fn wgpu_ocr_recognises_page_when_cached_models_present() {
        let dir = std::env::temp_dir().join("zinc-ppocr-inspect");
        if !models::installed(&dir) {
            return;
        }
        let loaded = load_paddle_models(&dir).expect("load PP-OCRv6 models");
        // Render a crisp synthetic high-contrast text banner onto a white page.
        let (w, h) = (640u32, 240u32);
        let mut rgba = vec![255u8; (w * h * 4) as usize];
        // Draw dark horizontal bars resembling a short text line so DBNet++ activates safely.
        for y in 96..136 {
            for x in 120..520 {
                if ((x / 12) % 3) != 0 {
                    let off = ((y * w + x) * 4) as usize;
                    rgba[off] = 15;
                    rgba[off + 1] = 15;
                    rgba[off + 2] = 15;
                }
            }
        }
        let img = OcrImageRef {
            data: &rgba,
            width: w,
            height: h,
            format: RasterPixelFormat::Rgba8,
            dpi: 150.0,
        };
        let opts = OcrOptions {
            backend: OcrBackendKind::PaddleRten,
            skip_blank: false,
            ..Default::default()
        };
        let res = zn_ocr::recognize_page(img, &opts, Some(&loaded)).expect("recognize_page");
        assert!(
            res.backend_used == "paddle_wgpu" || res.backend_used == "paddle_rten",
            "unexpected backend_used: {}",
            res.backend_used
        );
    }
}

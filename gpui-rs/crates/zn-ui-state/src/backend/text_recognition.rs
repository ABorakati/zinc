//! Text recognition for scanned pages: what this computer can do, the optional model download,
//! and keeping the recognised text for search.

use std::cell::OnceCell;
use std::sync::Arc;

use gpui::{AppContext as _, AsyncApp, Context, WeakEntity};
pub use zn_base::error::{CoreError, CoreResult};
pub use zn_ocr::{OcrImageRef, OcrOptions, OcrPageResult, OcrWord};

use super::AppState;
use crate::types::ToastKind;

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
                Some(models::load(&dir()?)?)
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
                    state.toast("Download failed", Some(error), ToastKind::Error, cx);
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
            self.toast("Could not remove the download", Some(error), ToastKind::Error, cx);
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

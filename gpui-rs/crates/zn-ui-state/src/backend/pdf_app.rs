//! "Open PDFs with" (Settings > Reader): Zinc's own reader, the computer's default app, or an app of the person's choice.

use gpui::Context;

use super::AppState;
#[cfg(not(target_arch = "wasm32"))]
use {
    super::get_attachment_with_base,
    crate::attachment_kind::{AttachmentKind, classify_attachment},
    crate::types::{PdfOpenWith, ToastKind},
    gpui::{AsyncApp, PathPromptOptions, SharedString, WeakEntity},
    std::path::Path,
    zn_ui_theme::platform::{app_name, check_app},
};

impl AppState {
    /// Open an attachment as the person wants: a PDF in the app of "Open PDFs with", anything else as
    /// [`Self::open_attachment_tab`] does. Whatever needs Zinc's reader, such as a jump to a page, uses that instead.
    pub fn open_attachment(&mut self, att_key: &str, title: &str, item_key: &str, cx: &mut Context<Self>) {
        if !self.open_pdf_elsewhere(att_key, item_key, cx) {
            self.open_attachment_tab(att_key, title, item_key, cx);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn open_pdf_elsewhere(&mut self, _: &str, _: &str, _: &mut Context<Self>) -> bool {
        false
    }

    /// Opens a PDF in another app if the setting asks for one. `false` leaves it to Zinc: also for a file that is gone,
    /// and when the other app does not start.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn open_pdf_elsewhere(&mut self, att_key: &str, item_key: &str, cx: &mut Context<Self>) -> bool {
        let app = match self.pdf_open_with {
            PdfOpenWith::Zinc => return false,
            PdfOpenWith::System => None,
            PdfOpenWith::App => match &self.pdf_app {
                Some(app) => Some(Path::new(app).to_path_buf()),
                None => return false,
            },
        };
        // Other apps cannot be told the page.
        if self.pending_reader_jump.as_ref().is_some_and(|(key, ..)| key == item_key)
            || self.pending_reader_evidence_jump.as_ref().is_some_and(|j| j.key == item_key)
        {
            return false;
        }
        let Some(path) = self.pdf_file(att_key) else {
            return false;
        };
        self.confirm_or_open_with(Path::new(&path), Some(att_key), app.as_deref(), cx)
            || self.pending_group_attachment_confirm.is_some()
    }

    /// The file of an attachment, if it is a PDF that exists.
    #[cfg(not(target_arch = "wasm32"))]
    fn pdf_file(&self, att_key: &str) -> Option<String> {
        let path = self.resolve_attachment_path(att_key).filter(|path| Path::new(path).exists())?;
        let row = get_attachment_with_base(self.db(), att_key, self.attachments_base_dir.as_deref()).ok().flatten();
        let content_type = row.and_then(|row| row.content_type).unwrap_or_default();
        (classify_attachment(&content_type, Some(&path)) == AttachmentKind::Pdf).then_some(path)
    }

    /// Whether PDFs open in another app than Zinc.
    pub fn opens_pdfs_elsewhere(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        match self.pdf_open_with {
            PdfOpenWith::Zinc => false,
            PdfOpenWith::System => true,
            PdfOpenWith::App => self.pdf_app.is_some(),
        }
    }

    /// Choose what opens PDFs. Without an app yet, this asks for one first.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_pdf_open_with(&mut self, with: PdfOpenWith, cx: &mut Context<Self>) {
        if with == PdfOpenWith::App && self.pdf_app.is_none() {
            self.choose_pdf_app(cx);
            return;
        }
        self.pdf_open_with = with;
        self.save_prefs_now();
        cx.notify();
    }

    /// Ask for the app that opens PDFs, then use it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn choose_pdf_app(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from("Choose the app that opens PDFs")),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            if let Some(app) = paths.first() {
                let _ = this.update(cx, |state, cx| state.use_pdf_app(app, cx));
            }
        })
        .detach();
    }

    /// Open PDFs in `app` from now on.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn use_pdf_app(&mut self, app: &Path, cx: &mut Context<Self>) {
        if let Err(why) = check_app(app) {
            self.toast("Choose another app", Some(why), ToastKind::Error, cx);
            return;
        }
        self.pdf_app = Some(app.to_string_lossy().into_owned());
        self.pdf_open_with = PdfOpenWith::App;
        self.save_prefs_now();
        self.toast(format!("PDFs now open in {}", app_name(app)), None, ToastKind::Success, cx);
    }
}

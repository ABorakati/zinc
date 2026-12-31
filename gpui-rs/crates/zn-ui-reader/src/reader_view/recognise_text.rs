//! Text recognition for scanned PDFs: finding the pages that are pictures without text, the bar
//! that offers to read them, the run, and putting the text into the file. Where the file must not
//! change, the text is kept for this session and for search.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hayro::hayro_interpret::InterpreterCache;
use zn_ocr::OcrOptions;
use zn_ocr::page::{
    RECOGNITION_DPI, RecognisedPage, is_scanned_page, open_for_recognition, own_page_texts,
    recognise_page,
};
use zn_pdf::scan::page_layout;
use zn_pdf_annot::{OcrPageLayerSpec, TextLayerRefusal, embed_ocr_text_layers, text_layer_refusal};
use zn_ui_state::backend::text_recognition::CoreError;
use zn_ui_theme::{ButtonVariant, button, spinner};

use super::*;
use crate::pdf_engine::{OPEN_WORD_PAGES, pdf_page_sizes_with_password};

/// Pages looked at before the bar's count is brought up to date.
const LOOK_BATCH: usize = 16;

#[derive(Default)]
pub(super) struct Recognition {
    /// Raw indexes of the pages that are pictures without their text: what the bar offers.
    scanned: Vec<usize>,
    /// Pages that are mostly a picture: read as well when the user asks from a menu.
    pictures: Vec<usize>,
    /// The bar was closed, or has done its work, for this document.
    pub(super) dismissed: bool,
    step: Step,
    /// Bumped for every look through a document, so that late results are dropped.
    looks: u64,
}

#[derive(Default)]
enum Step {
    #[default]
    Idle,
    /// The user asked; the bar says what will happen and waits for the go-ahead.
    Confirm { pages: Vec<usize>, unchanged: Option<Unchanged> },
    /// Fetching what reads the pages, then carrying on.
    Downloading { pages: Vec<usize> },
    Running { done: usize, total: usize, stop: StopOnDrop },
    /// Every page is read and the text is being put away.
    Saving { _stop: StopOnDrop },
}

/// Stops a run when it goes: on Cancel, and when the reader is closed.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Why the file is left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unchanged {
    Signed,
    Protected,
    ReadOnlyFile,
    ReadOnlyLibrary,
    WriteFailed,
}

impl Unchanged {
    fn why(self) -> gpui::SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::Signed => MsgId::ReaderOcrReasonSigned,
            Self::Protected => MsgId::ReaderOcrReasonProtected,
            Self::ReadOnlyFile => MsgId::ReaderOcrReasonReadOnlyFile,
            Self::ReadOnlyLibrary => MsgId::ReaderOcrReasonReadOnlyLib,
            Self::WriteFailed => MsgId::ReaderOcrReasonWriteFailed,
        })
    }
}

/// Why the file at `path`, holding `bytes`, must not be written to.
fn why_unchanged(bytes: &[u8], path: &str, password: Option<&str>) -> Option<Unchanged> {
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
        return Some(Unchanged::ReadOnlyFile);
    }
    text_layer_refusal(bytes, password).map(|refusal| match refusal {
        TextLayerRefusal::Signed => Unchanged::Signed,
        TextLayerRefusal::Protected => Unchanged::Protected,
    })
}

/// Put the text layers into the file and open it again. `Ok(Err(..))` leaves the file as it was.
fn write_layers(
    doc: &PdfDocumentData,
    path: &str,
    title: &str,
    layers: &[OcrPageLayerSpec],
) -> Result<Result<PdfDocumentData, Unchanged>, String> {
    let password = doc.password();
    let password = password.as_deref();
    // The file as it is now: annotations may have been saved into it since it was opened.
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(Err(Unchanged::WriteFailed));
    };
    if let Some(why) = why_unchanged(&bytes, path, password) {
        return Ok(Err(why));
    }
    let bytes = Arc::new(bytes);
    if *bytes != *doc.bytes
        && pdf_page_sizes_with_password(&bytes, password).as_ref() != Some(&doc.page_dims)
    {
        return Err(zn_ui_theme::tr(zn_i18n::MsgId::ReaderOcrFileChanged).to_string());
    }
    let Ok(updated) = embed_ocr_text_layers(&bytes, layers, password) else {
        return Ok(Err(Unchanged::WriteFailed));
    };
    let Ok(swap) = controls::FileSwap::replace(path, &updated) else {
        return Ok(Err(Unchanged::WriteFailed));
    };
    match PdfDocumentData::try_load(Some(path), title, password) {
        Ok(reloaded) => {
            swap.finish();
            Ok(Ok(reloaded))
        }
        Err(err) => {
            swap.roll_back()
                .map_err(|restore| format!("{err} The original could not be restored: {restore}"))?;
            Ok(Err(Unchanged::WriteFailed))
        }
    }
}

fn text_words(page: &RecognisedPage) -> Vec<TextWord> {
    page.words
        .iter()
        .map(|word| TextWord {
            text: word.text.clone(),
            x: word.norm_rect[0],
            y: word.norm_rect[1],
            w: word.norm_rect[2],
            h: word.norm_rect[3],
            line: word.line_index,
            vertical: false,
            style: Default::default(),
        })
        .collect()
}

impl ReaderView {
    /// Text is being read or saved.
    pub(super) fn recognising(&self) -> bool {
        !matches!(self.recognition.step, Step::Idle | Step::Confirm { .. })
    }

    /// There is something a menu can offer to read.
    pub(super) fn can_offer_recognition(&self) -> bool {
        matches!(self.recognition.step, Step::Idle)
            && !(self.recognition.scanned.is_empty() && self.recognition.pictures.is_empty())
    }

    /// Look through the document, in the background, for pages that are pictures without text.
    pub(super) fn look_for_scanned_pages(&mut self, cx: &mut Context<Self>) {
        self.recognition.looks += 1;
        let look = self.recognition.looks;
        self.recognition.scanned.clear();
        self.recognition.pictures.clear();
        let Some(doc) = self.doc.clone() else {
            return;
        };
        if doc.is_demo || doc.is_plugin_document() || self.file_path.is_none() {
            return;
        }
        // With the bar closed, the blank-page check (which draws the page) has no one to tell.
        let check_print = !self.recognition.dismissed;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            for start in (0..doc.page_count()).step_by(LOOK_BATCH) {
                let batch = Arc::clone(&doc);
                let (scanned, pictures) = cx
                    .background_executor()
                    .spawn(async move {
                        let (mut scanned, mut pictures) = (Vec::new(), Vec::new());
                        let Some(pdf) = crate::pdf_engine::parsed_pdf(&batch.bytes) else {
                            return (scanned, pictures);
                        };
                        let cache = InterpreterCache::new();
                        for (index, page) in pdf.pages().iter().enumerate().skip(start).take(LOOK_BATCH) {
                            let looked = catch_unwind(AssertUnwindSafe(|| {
                                let layout = page_layout(page, &cache);
                                let scan = if check_print {
                                    is_scanned_page(page, &layout)
                                } else {
                                    layout.is_scan()
                                };
                                (scan, layout.is_mostly_picture())
                            }));
                            let (scan, picture) = looked.unwrap_or_default();
                            if scan {
                                scanned.push(index);
                            }
                            if picture {
                                pictures.push(index);
                            }
                        }
                        (scanned, pictures)
                    })
                    .await;
                let wanted = this.update(cx, |view, cx| {
                    if view.recognition.looks != look {
                        return false;
                    }
                    if !(scanned.is_empty() && pictures.is_empty()) {
                        view.recognition.scanned.extend(scanned);
                        view.recognition.pictures.extend(pictures);
                        cx.notify();
                    }
                    true
                });
                if !matches!(wanted, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// The menu command: offer to read every page that is mostly a picture.
    pub(super) fn offer_recognition(&mut self, cx: &mut Context<Self>) {
        let mut pages: Vec<usize> = self
            .recognition
            .scanned
            .iter()
            .chain(&self.recognition.pictures)
            .copied()
            .collect();
        pages.sort_unstable();
        pages.dedup();
        self.ask_to_recognise(pages, cx);
    }

    /// Say what recognising `pages` will do, and wait for the go-ahead.
    fn ask_to_recognise(&mut self, pages: Vec<usize>, cx: &mut Context<Self>) {
        if pages.is_empty() || self.recognising() {
            return;
        }
        let (Some(doc), Some(path)) = (self.doc.clone(), self.file_path.clone()) else {
            return;
        };
        let locked = self.annotations_lock.is_some().then_some(Unchanged::ReadOnlyLibrary);
        let generation = self.doc_generation;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let unchanged = cx
                .background_executor()
                .spawn(async move {
                    locked.or_else(|| why_unchanged(&doc.bytes, &path, doc.password().as_deref()))
                })
                .await;
            // Nothing to tell when the reader has closed meanwhile.
            this.update(cx, |view, cx| {
                if view.doc_generation == generation && !view.recognising() {
                    view.recognition.step = Step::Confirm { pages, unchanged };
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn confirm_recognition(&mut self, cx: &mut Context<Self>) {
        let Step::Confirm { pages, .. } = std::mem::take(&mut self.recognition.step) else {
            return;
        };
        if self.state.read(cx).text_recognition.ready() {
            self.run_recognition(pages, cx);
        } else {
            self.recognition.step = Step::Downloading { pages };
            self.state
                .update(cx, |state, cx| state.download_text_recognition(cx));
        }
        cx.notify();
    }

    fn cancel_recognition(&mut self, cx: &mut Context<Self>) {
        // Dropping a running step stops the run.
        self.recognition.step = Step::Idle;
        cx.notify();
    }

    fn dismiss_recognition_bar(&mut self, cx: &mut Context<Self>) {
        self.recognition.dismissed = true;
        self.persist_session();
        cx.notify();
    }

    /// Carry on once the download the user asked for has ended.
    pub(super) fn recognition_state_changed(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.recognition.step, Step::Downloading { .. }) {
            return;
        }
        let (downloading, installed) = {
            let recognition = &self.state.read(cx).text_recognition;
            (recognition.downloading, recognition.installed())
        };
        if downloading {
            return;
        }
        if let Step::Downloading { pages } = std::mem::take(&mut self.recognition.step)
            && installed
        {
            self.run_recognition(pages, cx);
        }
    }

    /// Whether `stop` belongs to the run in progress.
    fn is_current_run(&self, stop: &Arc<AtomicBool>) -> bool {
        match &self.recognition.step {
            Step::Running { stop: current, .. } | Step::Saving { _stop: current } => {
                Arc::ptr_eq(&current.0, stop)
            }
            _ => false,
        }
    }

    fn recognition_failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.recognition.step = Step::Idle;
        self.state.update(cx, |state, cx| {
            state.toast(
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderOcrToastFailed),
                Some(error),
                ToastKind::Error,
                cx,
            );
        });
        cx.notify();
    }

    fn run_recognition(&mut self, pages: Vec<usize>, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else {
            return;
        };
        let engine = Arc::clone(&self.state.read(cx).text_recognition.engine);
        let stop = Arc::new(AtomicBool::new(false));
        self.recognition.step = Step::Running {
            done: 0,
            total: pages.len(),
            stop: StopOnDrop(Arc::clone(&stop)),
        };
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let opened = cx
                .background_executor()
                .spawn(async move {
                    let recogniser = engine.open()?;
                    let source = open_for_recognition(&doc.bytes, doc.password().as_deref())?;
                    Ok::<_, CoreError>(Arc::new((recogniser, source)))
                })
                .await;
            let fail = |error: String, cx: &mut AsyncApp| {
                this.update(cx, |view, cx| {
                    if view.is_current_run(&stop) {
                        view.recognition_failed(error, cx);
                    }
                })
                .ok();
            };
            let shared = match opened {
                Ok(shared) => shared,
                Err(err) => return fail(err.to_string(), cx),
            };
            let mut found = Vec::with_capacity(pages.len());
            for (read, &index) in pages.iter().enumerate() {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let alive = this.update(cx, |view, cx| {
                    if view.is_current_run(&stop)
                        && let Step::Running { done, .. } = &mut view.recognition.step
                    {
                        *done = read;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
                let run = Arc::clone(&shared);
                let page = cx
                    .background_executor()
                    .spawn(async move {
                        let (recogniser, source) = &*run;
                        let mut options = OcrOptions::default();
                        options.preprocess.deskew = true;
                        recognise_page(&source.pdf, index, RECOGNITION_DPI, &options, |image, options| {
                            recogniser(image, options)
                        })
                    })
                    .await;
                match page {
                    Ok(page) => found.push(page),
                    Err(err) => {
                        let err_s = err.to_string();
                        return fail(
                            zn_ui_theme::tf(
                                zn_i18n::MsgId::ReaderOcrPageError,
                                &[
                                    ("page", zn_i18n::Arg::Int((index + 1) as i64)),
                                    ("err", zn_i18n::Arg::Text(&err_s)),
                                ],
                            )
                            .to_string(),
                            cx,
                        );
                    }
                }
            }
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let clean = Arc::clone(&shared.1.bytes);
            this.update(cx, |view, cx| view.save_recognised(stop.clone(), found, clean, cx))
                .ok();
        })
        .detach();
    }

    /// Every page is read: put the text into the file, or keep it, and store it for search.
    fn save_recognised(
        &mut self,
        stop: Arc<AtomicBool>,
        found: Vec<RecognisedPage>,
        clean: Arc<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_current_run(&stop) {
            return;
        }
        let (Some(doc), Some(path)) = (self.doc.clone(), self.file_path.clone()) else {
            return;
        };
        let read: Vec<usize> = found.iter().map(|page| page.page_index).collect();
        let words: Vec<(usize, Vec<TextWord>)> = found
            .iter()
            .filter(|page| !page.words.is_empty())
            .map(|page| (page.page_index, text_words(page)))
            .collect();
        if words.is_empty() {
            self.recognition.step = Step::Idle;
            self.recognition.dismissed = true;
            self.persist_session();
            self.state.update(cx, |state, cx| {
                state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderOcrToastNoText),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            cx.notify();
            return;
        }
        let texts: Vec<(usize, String)> = found
            .iter()
            .filter(|page| !page.text.trim().is_empty())
            .map(|page| (page.page_index, page.text.clone()))
            .collect();
        let layers: Vec<OcrPageLayerSpec> = found.into_iter().filter_map(|page| page.layer).collect();
        // Moved, not dropped: dropping it would stop the run.
        if let Step::Running { stop, .. } = std::mem::take(&mut self.recognition.step) {
            self.recognition.step = Step::Saving { _stop: stop };
        }
        cx.notify();

        let locked = self.annotations_lock.is_some().then_some(Unchanged::ReadOnlyLibrary);
        let title = self.title.clone();
        let state = self.state.clone();
        let attachment = self.attachment_key.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            // One writer of the file at a time.
            loop {
                match this.update(cx, |view, _| !std::mem::replace(&mut view.file_write_busy, true)) {
                    Ok(true) => break,
                    Ok(false) => cx.background_executor().timer(Duration::from_millis(50)).await,
                    Err(_) => return,
                }
            }
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if stop.load(Ordering::Relaxed) {
                        return Ok(None);
                    }
                    let own = own_page_texts(&doc.bytes, &clean, doc.password().as_deref(), &read)
                        .map_err(|err| err.to_string())?;
                    let written = match locked {
                        Some(why) => Err(why),
                        None => write_layers(&doc, &path, &title, &layers)?,
                    };
                    let (mut next, unchanged) = match written {
                        Ok(reloaded) => (reloaded, None),
                        Err(why) => (doc.with_words(words), Some(why)),
                    };
                    // Past the first pages, words are only there once asked for, and the
                    // selection needs them.
                    let later: Vec<usize> = read.iter().copied().filter(|&p| p >= OPEN_WORD_PAGES).collect();
                    next.load_words(&later);
                    Ok::<_, String>(Some((Arc::new(next), unchanged, own)))
                })
                .await;
            let (next, unchanged, own) = match outcome {
                Ok(Some(done)) => done,
                other => {
                    this.update(cx, |view, cx| {
                        view.file_write_busy = false;
                        if let Err(error) = other {
                            view.recognition_failed(error, cx);
                        }
                    })
                    .ok();
                    return;
                }
            };
            // Stored even if the reader has just closed: the file may already hold the text.
            let stored = state.update(cx, |state, _| {
                state.store_recognised_text(&attachment, own, texts)
            });
            this.update(cx, |view, cx| {
                view.file_write_busy = false;
                view.recognition.step = Step::Idle;
                view.recognition.dismissed = true;
                view.adopt_recognised(next, unchanged.is_none(), cx);
                view.state.update(cx, |state, cx| {
                    let detail = match unchanged {
                        None => zn_i18n::t(zn_i18n::MsgId::ReaderOcrToastInPdf).to_string(),
                        Some(why) => zn_i18n::tf(
                            zn_i18n::MsgId::ReaderOcrToastSessionOnly,
                            &[("why", zn_i18n::Arg::Text(&why.why()))],
                        ),
                    };
                    state.toast(
                        zn_ui_theme::tr(zn_i18n::MsgId::ReaderOcrToastDone),
                        Some(detail),
                        ToastKind::Success,
                        cx,
                    );
                    if let Err(error) = stored {
                        state.toast(
                            zn_ui_theme::tr(zn_i18n::MsgId::ReaderOcrToastSearchNotUpdated),
                            Some(error),
                            ToastKind::Error,
                            cx,
                        );
                    }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Show the document with its new text: same pages, same place.
    fn adopt_recognised(&mut self, doc: Arc<PdfDocumentData>, written: bool, cx: &mut Context<Self>) {
        self.clear_selection(cx);
        self.doc = Some(doc);
        self.doc_generation = self.doc_generation.wrapping_add(1);
        self.analysis_ready = true;
        if written {
            self.refresh_tile_doc_registration();
            self.clear_all_caches_for_document_reload();
        }
        self.find_ui.index = find_results::FindIndex::default();
        if !self.find_query.trim().is_empty() {
            let query = self.find_query.clone();
            self.run_find(query, cx);
        }
        // Its sentences were made from the old words.
        if self.read_aloud.is_some() {
            self.close_read_aloud(cx);
        }
        self.persist_session();
        self.reanalyse_document(cx);
        self.look_for_scanned_pages(cx);
    }

    /// The bar's sentence, `None` while there is no bar.
    fn recognition_message(&self, cx: &App) -> Option<String> {
        if self.loading || self.doc.as_ref().is_none_or(|doc| doc.is_demo) {
            return None;
        }
        let recognition = &self.state.read(cx).text_recognition;
        Some(match &self.recognition.step {
            Step::Idle => match self.recognition.scanned.len() {
                _ if self.recognition.dismissed => return None,
                0 => return None,
                count => zn_i18n::tp(
                    zn_i18n::MsgId::ReaderOcrPagesNoText,
                    count as i64,
                    &[("count", zn_i18n::Arg::Int(count as i64))],
                ),
            },
            Step::Confirm { unchanged, .. } => {
                let what = match unchanged {
                    None => zn_i18n::t(zn_i18n::MsgId::ReaderOcrConfirmLayer).to_string(),
                    Some(why) => zn_i18n::tf(
                        zn_i18n::MsgId::ReaderOcrConfirmReadOnly,
                        &[("why", zn_i18n::Arg::Text(&why.why()))],
                    ),
                };
                if recognition.ready() {
                    what
                } else {
                    zn_i18n::tf(
                        zn_i18n::MsgId::ReaderOcrConfirmDownload,
                        &[
                            ("size", zn_i18n::Arg::Ltr(&recognition.download_size())),
                            ("what", zn_i18n::Arg::Text(&what)),
                        ],
                    )
                }
            }
            Step::Downloading { .. } => zn_i18n::tf(
                zn_i18n::MsgId::ReaderOcrDownloading,
                &[("size", zn_i18n::Arg::Ltr(&recognition.download_size()))],
            ),
            Step::Running { done, total, .. } => zn_i18n::tf(
                zn_i18n::MsgId::ReaderOcrRunningPage,
                &[
                    ("page", zn_i18n::Arg::Int((done + 1) as i64)),
                    ("total", zn_i18n::Arg::Int(*total as i64)),
                ],
            ),
            Step::Saving { .. } => zn_i18n::t(zn_i18n::MsgId::ReaderOcrSaving).to_string(),
        })
    }

    /// The bar under the toolbar.
    pub(super) fn render_recognition_bar(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let message = self.recognition_message(cx)?;
        let action = |id: &'static str, label: SharedString, variant: ButtonVariant| {
            button(id, label, None, variant, 26., theme).debug_selector(move || id.into())
        };
        let cancel = |cx: &mut Context<Self>| {
            action(
                "reader-recognise-cancel",
                zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
                ButtonVariant::Outline,
            )
            .on_click(cx.listener(|this, _, _, cx| this.cancel_recognition(cx)))
        };
        let busy = matches!(
            self.recognition.step,
            Step::Downloading { .. } | Step::Running { .. } | Step::Saving { .. }
        );
        let mut bar = div()
            .id("reader-recognise-bar")
            .debug_selector(|| "reader-recognise-bar".into())
            .flex()
            .flex_none()
            .flex_row()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.topbar)
            .child(if busy {
                spinner(14., theme.muted_foreground).into_any_element()
            } else {
                icon("file-text", 14., theme.muted_foreground).into_any_element()
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(180.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .child(message),
            );
        match &self.recognition.step {
            Step::Idle => {
                bar = bar
                    .child(
                        action(
                            "reader-recognise-start",
                            zn_ui_theme::tr(zn_i18n::MsgId::ReaderRecogniseTextLower),
                            ButtonVariant::Outline,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ask_to_recognise(this.recognition.scanned.clone(), cx);
                        })),
                    )
                    .child(
                        icon_button("reader-recognise-dismiss", "x", 26., 13., false, false, theme)
                            .debug_selector(|| "reader-recognise-dismiss".into())
                            .on_click(cx.listener(|this, _, _, cx| this.dismiss_recognition_bar(cx))),
                    );
            }
            Step::Confirm { .. } => {
                let go = zn_ui_theme::tr(if self.state.read(cx).text_recognition.ready() {
                    zn_i18n::MsgId::ReaderRecogniseTextLower
                } else {
                    zn_i18n::MsgId::ReaderOcrDownloadAndRecognise
                });
                bar = bar.child(cancel(cx)).child(
                    action("reader-recognise-confirm", go, ButtonVariant::Primary)
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_recognition(cx))),
                );
            }
            Step::Downloading { .. } | Step::Running { .. } => bar = bar.child(cancel(cx)),
            Step::Saving { .. } => {}
        }
        Some(bar)
    }

    /// Test hook: the bar's sentence, and the pages offered and found.
    #[doc(hidden)]
    pub fn recognition_for_test(&self, cx: &App) -> (Option<String>, Vec<usize>, Vec<usize>) {
        (
            self.recognition_message(cx),
            self.recognition.scanned.clone(),
            self.recognition.pictures.clone(),
        )
    }

    /// Test hook: the open document.
    #[doc(hidden)]
    pub fn document_for_test(&self) -> Option<&PdfDocumentData> {
        self.doc.as_deref()
    }

    /// Test hook: the menu command.
    #[doc(hidden)]
    pub fn offer_recognition_for_test(&mut self, cx: &mut Context<Self>) {
        self.offer_recognition(cx);
    }

    /// Test hook: the bar's go-ahead, without running the executor as a click does.
    #[doc(hidden)]
    pub fn confirm_recognition_for_test(&mut self, cx: &mut Context<Self>) {
        self.confirm_recognition(cx);
    }

    /// Test hook: the bar's Cancel, without running the executor.
    #[doc(hidden)]
    pub fn cancel_recognition_for_test(&mut self, cx: &mut Context<Self>) {
        self.cancel_recognition(cx);
    }
}

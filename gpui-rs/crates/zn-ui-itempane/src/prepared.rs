//! Previews of the papers above and below the selected one, made ahead so that the next one is there at once.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui::{Context, Task};
use zn_ui_reader::pdf_engine::{page_from_png, page_to_png, rasterize_page_from_path};
use zn_ui_state::backend::resolve_hinted_attachment_path;
use zn_ui_state::{AttachmentKind, ItemSummary, PreparePreviews, classify_attachment};

use crate::ItemPaneView;
use crate::previews::{
    HEADER_MINIMAL_THRESHOLD_H, HEADER_PREVIEW_W_PX, HeaderPdfLayout, PdfDoc, PreviewState, RENDER_OVERSAMPLE, load_preview,
};

/// How many papers above, and how many below the selected one have their preview made ahead.
const PAPERS_EACH_WAY: usize = 32;
/// The most pages of one paper.
const MAX_PAGES: usize = 4;
/// The selected paper comes first: the work on the others starts this much later.
const START_AFTER: Duration = Duration::from_millis(300);

/// The first pages of one PDF, as the preview at the top of the pane shows them.
pub(crate) struct PreparedPdf {
    pub(crate) doc: Arc<PdfDoc>,
    pub(crate) size: u64,
    pub(crate) modified: Option<SystemTime>,
    /// The pages as PNG: about a fifth of the memory of the drawn pages.
    pages: Vec<Vec<u8>>,
}

struct Prepared {
    /// Pages in a row when it was made.
    columns: usize,
    /// `None`: there is no PDF to show.
    pdf: Option<PreparedPdf>,
}

/// A paper whose preview is still to be made.
struct Paper {
    att_key: String,
    content_type: String,
    /// The path as the library stores it.
    stored_path: Option<String>,
}

/// What the work in the background needs to know.
struct Plan {
    papers: Vec<Paper>,
    db_path: String,
    base_dir: Option<String>,
    columns: usize,
    stage_w: f32,
    viewport_h: f32,
    /// Asked before each paper, if the work stops on battery.
    on_battery: Option<fn() -> bool>,
}

/// What the running or finished work was started for.
#[derive(PartialEq)]
struct Reason {
    item: String,
    columns: usize,
    items_revision: u64,
    when: PreparePreviews,
}

#[derive(Default)]
pub(crate) struct PreparedPreviews {
    by_attachment: HashMap<String, Prepared>,
    reason: Option<Reason>,
    work: Option<Task<()>>,
    /// The pane was drawn while the selection still moved.
    pub(crate) wanted: bool,
}

impl PreparedPreviews {
    /// Another paper was selected: stop. The papers made so far stay.
    pub(crate) fn stop(&mut self) {
        self.work = None;
        self.reason = None;
    }

    pub(crate) fn get(&self, att_key: &str) -> Option<&PreparedPdf> {
        self.by_attachment.get(att_key)?.pdf.as_ref()
    }

    /// The file of an attachment is another one now.
    pub(crate) fn forget(&mut self, att_key: &str) {
        self.by_attachment.remove(att_key);
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> =
            self.by_attachment.iter().filter(|(_, p)| p.pdf.is_some()).map(|(key, _)| key.clone()).collect();
        keys.sort_unstable();
        keys
    }
}

impl PreparedPdf {
    pub(crate) fn drawn_pages(&self) -> impl Iterator<Item = (usize, Arc<gpui::RenderImage>)> + '_ {
        self.pages.iter().enumerate().filter_map(|(i, png)| Some((i, page_from_png(png)?)))
    }
}

/// The places around `selected` in a list of `len`, the nearest first and the one below before the one above.
fn places_around(selected: usize, len: usize) -> impl Iterator<Item = usize> {
    (1..=PAPERS_EACH_WAY)
        .flat_map(move |d| [selected.checked_add(d), selected.checked_sub(d)])
        .flatten()
        .filter(move |i| *i < len)
}

/// The attachment that the top of the pane most likely shows for an item, with its type and stored path.
fn attachment_of(item: &ItemSummary) -> Option<(&str, &str, Option<&str>)> {
    match &item.primary_attachment {
        Some(main) => Some((&main.key, &main.content_type, main.path.as_deref())),
        None => (item.item_type == "attachment").then_some((&item.key, "", None)),
    }
}

/// Whether the contents of a file are still in the cloud: reading it would download it.
fn is_online_only(path: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt as _;
        const SF_DATALESS: u32 = 0x4000_0000;
        std::fs::metadata(path).is_ok_and(|meta| meta.st_flags() & SF_DATALESS != 0)
    }
    #[cfg(not(target_os = "macos"))]
    zn_db::files::storage::is_online_only(path)
}

/// Finds and reads one PDF, and draws the pages that are in view before any scrolling. Runs in the background.
fn prepare(plan: &Plan, paper: &Paper) -> Option<PreparedPdf> {
    let path = resolve_hinted_attachment_path(
        &plan.db_path,
        plan.base_dir.as_deref(),
        &paper.att_key,
        paper.stored_path.as_deref(),
    )?;
    if classify_attachment(&paper.content_type, Some(&path)) != AttachmentKind::Pdf || is_online_only(&path) {
        return None;
    }
    let PreviewState::Pdf { doc, size, modified } = load_preview(Some(path), AttachmentKind::Pdf) else {
        return None;
    };
    let layout = HeaderPdfLayout::new(&doc.sizes, plan.columns, plan.stage_w, plan.viewport_h);
    let in_view = layout.pages_of(layout.strict_visible(0.0));
    let pages = in_view.take(MAX_PAGES).map_while(|i| page_as_png(&doc.path, i, doc.sizes.get(i)?.0)).collect();
    Some(PreparedPdf { doc, size, modified, pages })
}

fn page_as_png(path: &Path, page: usize, width_pt: f32) -> Option<Vec<u8>> {
    let scale = HEADER_PREVIEW_W_PX as f32 * RENDER_OVERSAMPLE / width_pt.max(1.0);
    let image = std::panic::catch_unwind(|| {
        rasterize_page_from_path(path, page, scale, 0, zn_ui_reader::PageAppearance::Normal)
    });
    page_to_png(&*image.ok()??)
}

impl ItemPaneView {
    /// Makes the previews of the papers around the selected one, one after the other, once the selected paper had time
    /// to be drawn. Does nothing if that was started already.
    pub(crate) fn prepare_papers_around(&mut self, cx: &mut Context<Self>) {
        if self.only_section.is_some() {
            return;
        }
        if self.header_height < HEADER_MINIMAL_THRESHOLD_H {
            // The top of the pane is only the title.
            self.attachment_previews.prepared.stop();
            self.attachment_previews.prepared.wanted = false;
            return;
        }
        let Some(item) = self.last_item_key.clone() else {
            return;
        };
        let columns = self.header_preview_columns(cx);
        let settled = self.selection_settled;
        let state = self.state.read(cx);
        let reason = Reason { item, columns, items_revision: state.items_revision, when: state.prepare_previews };
        let prepared = &mut self.attachment_previews.prepared;
        prepared.wanted = !settled;
        if !settled || prepared.reason.as_ref() == Some(&reason) {
            return;
        }
        prepared.reason = Some(reason);
        prepared.work = Some(cx.spawn(async move |this, cx| {
            // At the start, the rest of the list comes first.
            loop {
                cx.background_executor().timer(START_AFTER).await;
                match this.update(cx, |view, cx| view.state.read(cx).is_loading_list()) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(_) => return,
                }
            }
            let Ok(Some(mut plan)) = this.update(cx, |view, cx| view.papers_to_prepare(cx)) else {
                return;
            };
            let mut papers = std::mem::take(&mut plan.papers).into_iter();
            let plan = Arc::new(plan);
            loop {
                if let Some(on_battery) = plan.on_battery
                    && cx.background_executor().spawn(async move { on_battery() }).await
                {
                    // Nothing adds to them any more, so do not keep their memory either.
                    let _ = this.update(cx, |view, _| view.attachment_previews.prepared.by_attachment = HashMap::new());
                    return;
                }
                let Some(paper) = papers.next() else {
                    return;
                };
                let for_work = Arc::clone(&plan);
                let (att_key, pdf) = cx
                    .background_executor()
                    .spawn_with_priority(gpui::Priority::Low, async move {
                        let pdf = prepare(&for_work, &paper);
                        (paper.att_key, pdf)
                    })
                    .await;
                let columns = plan.columns;
                let kept = this.update(cx, |view, _| {
                    view.attachment_previews.prepared.by_attachment.insert(att_key, Prepared { columns, pdf });
                });
                if kept.is_err() {
                    return;
                }
            }
        }));
    }

    /// The papers around the selected one without a preview, the nearest first. Also forgets the papers that are too
    /// far away now. Reads no files: that is for the background.
    fn papers_to_prepare(&mut self, cx: &mut Context<Self>) -> Option<Plan> {
        let columns = self.header_preview_columns(cx);
        let state = self.state.read(cx);
        let selected = self.last_item_key.as_deref()?;
        let place = state.items.iter().position(|item| item.key == selected)?;
        let shown = attachment_of(&state.items[place]).map(|(key, ..)| key);
        let around: Vec<(&str, &str, Option<&str>)> =
            places_around(place, state.items.len()).filter_map(|i| attachment_of(state.items.get(i)?)).collect();
        let near: HashSet<&str> = around.iter().map(|(key, ..)| *key).chain(shown).collect();
        let prepared = &mut self.attachment_previews.prepared.by_attachment;
        prepared.retain(|key, _| near.contains(key.as_str()));
        let papers = around
            .into_iter()
            .filter(|(key, ..)| Some(*key) != shown && prepared.get(*key).is_none_or(|p| p.columns < columns))
            .map(|(key, content_type, stored_path)| Paper {
                att_key: key.to_owned(),
                content_type: content_type.to_owned(),
                stored_path: stored_path.map(str::to_owned),
            })
            .collect();
        Some(Plan {
            papers,
            db_path: state.db_path.clone(),
            base_dir: state.attachments_base_dir.clone(),
            columns,
            stage_w: self.attachment_previews.header_stage_w(),
            viewport_h: self.header_preview_viewport_h(),
            on_battery: (state.prepare_previews == PreparePreviews::PluggedIn).then_some(state.on_battery),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::places_around;

    #[test]
    fn the_nearest_papers_come_first() {
        let places: Vec<usize> = places_around(2, 6).collect();
        assert_eq!(places, [3, 1, 4, 0, 5]);
        assert_eq!(places_around(500, 1000).count(), 64);
        assert_eq!(places_around(0, 1).count(), 0);
    }
}

//! Previews of the papers above and below the selected one, made ahead so that the next one is there at once.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui::{Context, Task};
use zn_ui_reader::pdf_engine::{page_from_png, page_to_png, rasterize_page_from_path};
use zn_ui_state::{AttachmentKind, ItemSummary, PreparePreviews, classify_attachment};

use crate::ItemPaneView;
use crate::previews::{
    HEADER_PREVIEW_W_PX, HeaderPdfLayout, PdfDoc, PreviewState, RENDER_OVERSAMPLE, load_preview,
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

/// The attachment that the top of the pane most likely shows for an item, with its type and name.
fn attachment_of(item: &ItemSummary) -> Option<(&str, &str)> {
    match &item.primary_attachment {
        Some(main) => Some((&main.key, &main.content_type)),
        None => (item.item_type == "attachment").then_some((&item.key, "")),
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

/// Reads one PDF and draws the pages that are in view before any scrolling. Runs in the background.
fn prepare(path: String, columns: usize, stage_w: f32, viewport_h: f32) -> Option<PreparedPdf> {
    if is_online_only(&path) {
        return None;
    }
    let PreviewState::Pdf { doc, size, modified } = load_preview(Some(path), AttachmentKind::Pdf) else {
        return None;
    };
    let layout = HeaderPdfLayout::new(&doc.sizes, columns, stage_w, viewport_h);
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
            cx.background_executor().timer(START_AFTER).await;
            while let Ok(Some((key, path, columns, stage_w, viewport_h))) =
                this.update(cx, |view, cx| view.next_to_prepare(cx))
            {
                // Also without a PDF, so that the window can draw between two papers.
                let pdf = cx
                    .background_executor()
                    .spawn_with_priority(gpui::Priority::Low, async move {
                        prepare(path?, columns, stage_w, viewport_h)
                    })
                    .await;
                let kept = this.update(cx, |view, _| {
                    view.attachment_previews.prepared.by_attachment.insert(key, Prepared { columns, pdf });
                });
                if kept.is_err() {
                    return;
                }
            }
        }));
    }

    /// The nearest paper without a preview: its attachment, the path of the file, and the size of the preview. Also
    /// forgets the papers that are too far away now. `None` when all are made, or on battery.
    #[allow(clippy::type_complexity, reason = "used in one place")]
    fn next_to_prepare(&mut self, cx: &mut Context<Self>) -> Option<(String, Option<String>, usize, f32, f32)> {
        let columns = self.header_preview_columns(cx);
        let state = self.state.read(cx);
        if state.prepare_previews == PreparePreviews::PluggedIn && (state.on_battery)() {
            return None;
        }
        let selected = self.last_item_key.as_deref()?;
        let place = state.items.iter().position(|item| item.key == selected)?;
        let around: Vec<(&str, &str, &str)> = std::iter::once(place)
            .chain(places_around(place, state.items.len()))
            .filter_map(|i| state.items.get(i))
            .filter_map(|item| attachment_of(item).map(|(key, kind)| (key, kind, item.title.as_str())))
            .collect();
        let shown = attachment_of(&state.items[place]).map(|(key, _)| key);
        let near: HashSet<&str> = around.iter().map(|(key, _, _)| *key).collect();
        let prepared = &mut self.attachment_previews.prepared.by_attachment;
        prepared.retain(|key, _| near.contains(key.as_str()));
        let (key, content_type, title) = around
            .into_iter()
            .find(|(key, _, _)| Some(*key) != shown && prepared.get(*key).is_none_or(|p| p.columns < columns))?;
        let path = state.resolve_attachment_path_and_url(key).0;
        let hint = path.as_deref().unwrap_or(title);
        let path = path.clone().filter(|_| classify_attachment(content_type, Some(hint)) == AttachmentKind::Pdf);
        let previews = &self.attachment_previews;
        Some((key.to_owned(), path, columns, previews.header_stage_w(), self.header_preview_viewport_h()))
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

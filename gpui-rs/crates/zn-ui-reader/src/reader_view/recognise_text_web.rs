//! The browser edition has no text recognition: nothing is offered, so there is nothing to do.

use super::*;

#[derive(Default)]
pub(super) struct Recognition {
    pub(super) dismissed: bool,
}

impl ReaderView {
    pub(super) fn recognising(&self) -> bool {
        false
    }

    pub(super) fn can_offer_recognition(&self) -> bool {
        false
    }

    pub(super) fn look_for_scanned_pages(&mut self, _: &mut Context<Self>) {}

    pub(super) fn offer_recognition(&mut self, _: &mut Context<Self>) {}

    pub(super) fn recognition_state_changed(&mut self, _: &mut Context<Self>) {}

    pub(super) fn render_recognition_bar(
        &self,
        _: &ThemeTokens,
        _: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        None
    }
}

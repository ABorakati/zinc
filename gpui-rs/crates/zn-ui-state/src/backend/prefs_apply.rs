//! Applying saved preferences that depend on the operating system, such as the "System" theme.

use gpui::{App, Context, WindowAppearance};
use zn_ui_theme::{ThemeMode, ThemeTokens};

use super::AppState;

/// Makes `tokens` the theme and draws every window again: a view that keeps its last drawing would
/// otherwise stay in the old colours.
pub(super) fn set_theme(tokens: ThemeTokens, cx: &mut App) {
    cx.set_global(tokens);
    cx.refresh_windows();
}

impl AppState {
    /// Records whether the operating system is using a dark appearance. When the theme is set to
    /// "System", the whole app restyles at once; with "Light" or "Dark" nothing changes.
    pub fn set_system_dark(&mut self, dark: bool, cx: &mut Context<Self>) {
        if self.system_dark == dark {
            return;
        }
        self.system_dark = dark;
        if matches!(self.theme_mode, ThemeMode::System) {
            let tokens = self.build_theme_tokens();
            set_theme(tokens, cx);
            cx.notify();
        }
    }

    /// Same as [`Self::set_system_dark`], taking the window's reported appearance.
    pub fn set_system_appearance(&mut self, appearance: WindowAppearance, cx: &mut Context<Self>) {
        let dark = matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        self.set_system_dark(dark, cx);
    }
}

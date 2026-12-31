//! The install prompt: what a plugin package asks for, grouped by risk, before anything of it runs
//! (`gpui-ui/src/wasmplugins/ui/install.tsx`, `plugin-host/src/permissions/risk.ts`).
//!
//! Low and medium risk permissions start ticked and each can be unticked; high risk ones start
//! unticked and must be ticked by hand. Optional permissions are listed but never granted here: the
//! plugin asks for them when it needs them. A permission left unticked is refused, and the features
//! that need it will not work.
//!
//! The same prompt approves the permissions an update added (`PluginInstallPlan::needs_approval`).
//! While it is open, the dialogs, menus and toasts of other plugins wait.

use std::collections::BTreeSet;

use super::OverlayHostView;
use gpui::prelude::*;
use gpui::MouseDownEvent;
use gpui::{
    div, px, ClickEvent, Context, FontWeight, IntoElement, MouseButton, ParentElement, Styled,
    Window,
};
use zn_i18n::{Arg, MsgId};
use zn_plugin_sup::RiskTier;
use zn_ui_state::PluginInstallPlan;
use zn_ui_theme::{
    ButtonVariant, LogicalStyled, ThemeTokens, button, icon, tf, toggle_switch, tr,
};

/// What the prompt shows and what the user ticked, kept while it is open.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginInstallPrompt {
    pub plan: PluginInstallPlan,
    /// The required ids the user allowed so far.
    pub checked: BTreeSet<String>,
    /// `true` when this approves an installed plugin's new permissions instead of installing.
    pub review_only: bool,
}

impl PluginInstallPrompt {
    /// A fresh install, or an update of an installed plugin: the low and medium required ids start
    /// ticked (the old `initialGrants`).
    pub fn from_plan(plan: PluginInstallPlan) -> Self {
        let mut checked = BTreeSet::new();
        for group in &plan.groups {
            for item in &group.items {
                if item.optional {
                    continue;
                }
                if group.tier == RiskTier::High {
                    continue;
                }
                if plan.required.iter().any(|id| id == &item.id) {
                    checked.insert(item.id.clone());
                }
            }
        }
        Self {
            plan,
            checked,
            review_only: false,
        }
    }

    /// The plugin manager's "Review permissions…": the permissions an update added, for a plugin that
    /// is installed and off until they are approved.
    pub fn review(plan: PluginInstallPlan) -> Self {
        let mut prompt = Self::from_plan(plan);
        prompt.review_only = true;
        prompt
    }

    /// Ticks or unticks one permission. An optional or high-risk permission that the prompt did not
    /// list as required cannot be added here.
    pub fn toggle(&mut self, id: &str, on: bool) {
        if !self.plan.required.iter().any(|p| p == id) {
            return;
        }
        if on {
            self.checked.insert(id.to_owned());
        } else {
            self.checked.remove(id);
        }
    }

    /// The ids the user allowed (a subset of the required ones; `None` from the host approves all).
    pub fn approved(&self) -> Vec<String> {
        self.checked.iter().cloned().collect()
    }

    /// The button that finishes the prompt: Install, Update, Downgrade, Reinstall or Allow.
    pub fn verb(&self) -> gpui::SharedString {
        if self.review_only {
            return tr(MsgId::CommonAllow);
        }
        match self.plan.action {
            zn_plugin_sup::InstallAction::Install => tr(MsgId::CommonInstall),
            zn_plugin_sup::InstallAction::Upgrade => tr(MsgId::CommonUpdate),
            zn_plugin_sup::InstallAction::Downgrade => tr(MsgId::CommonDowngrade),
            zn_plugin_sup::InstallAction::Reinstall => tr(MsgId::CommonReinstall),
        }
    }

    /// `{name} {previous} → {version} by {author}`, as the prompt shows it.
    pub fn heading(&self) -> String {
        let base = match &self.plan.previous_version {
            Some(prev) => format!("{} {prev} → {}", self.plan.name, self.plan.version),
            None => format!("{} {}", self.plan.name, self.plan.version),
        };
        if let Some(author) = self.plan.author.as_deref().map(str::trim) {
            if !author.is_empty() {
                return zn_ui_theme::tf(
                    MsgId::PluginPermByAuthor,
                    &[("name", Arg::Text(&base)), ("author", Arg::Text(author))],
                )
                .to_string();
            }
        }
        base
    }

    /// Whether the prompt lists any permission at all.
    pub fn asks_for_anything(&self) -> bool {
        self.plan.groups.iter().any(|g| !g.items.is_empty())
    }

    /// What the prompt says no permission is needed: an update that adds nothing, or a package that
    /// asks for nothing.
    pub fn empty_permissions_text(&self) -> gpui::SharedString {
        if self.plan.previous_version.is_some() {
            tr(MsgId::PluginNoNewPermissions)
        } else {
            tr(MsgId::PluginNoPermissions)
        }
    }
}

/// What the user reads for a permission id: `net.hosts:api.crossref.org` becomes
/// "Connect to api.crossref.org", `library.erase` "Permanently delete items in your library".
pub fn permission_label(id: &str) -> String {
    if let Some(host) = id.strip_prefix(zn_plugin_sup::NET_PREFIX) {
        return match host {
            "*" => tr(MsgId::PluginPermNetAny).to_string(),
            host => tf(MsgId::PluginPermNetHost, &[("host", Arg::Ltr(host))]).to_string(),
        };
    }
    capability_label_localized(id).unwrap_or_else(|| id.to_owned())
}

fn capability_label_localized(id: &str) -> Option<String> {
    let msg = match id {
        "library.read" => Some(MsgId::PluginPermLibraryRead),
        "library.write" => Some(MsgId::PluginPermLibraryWrite),
        "library.trash" => Some(MsgId::PluginPermLibraryTrash),
        "library.erase" => Some(MsgId::PluginPermLibraryErase),
        "library.files.read" | "attachments.read" => Some(MsgId::PluginPermFilesRead),
        "library.files.write" => Some(MsgId::PluginPermFilesWrite),
        "library.files.paths" => Some(MsgId::PluginPermFilesPaths),
        "library.files.open" => Some(MsgId::PluginPermFilesOpen),
        "clipboard.read" => Some(MsgId::PluginPermClipboardRead),
        "clipboard.write" => Some(MsgId::PluginPermClipboardWrite),
        "shell.open-url" | "shell.open" => Some(MsgId::PluginPermShellOpenUrl),
        "shell.open-file" => Some(MsgId::PluginPermShellOpenFile),
        "shell.reveal" => Some(MsgId::PluginPermShellReveal),
        "ui.webview" => Some(MsgId::PluginPermWebview),
        "mcp.expose" => Some(MsgId::PluginPermMcpExpose),
        _ => None,
    };
    if let Some(m) = msg {
        return Some(tr(m).to_string());
    }
    capability_label(id)
}

/// What a capability lets a plugin do: the ids of `plugin-api/manifest.schema.json` and the
/// extra names the host accepts for some of them.
fn capability_label(id: &str) -> Option<String> {
    let msg = match id {
        "library.read" => MsgId::PluginCapLibraryRead,
        // The host also lets this one delete for good.
        "library.write" => MsgId::PluginCapLibraryWrite,
        "library.trash" => MsgId::PluginCapLibraryTrash,
        "library.erase" => MsgId::PluginCapLibraryErase,
        "library.files.read" | "attachments.read" => MsgId::PluginCapFilesRead,
        "library.files.write" => MsgId::PluginCapFilesWrite,
        "library.files.paths" => MsgId::PluginCapFilesPaths,
        "library.files.open" => MsgId::PluginCapFilesOpen,
        "library.fulltext.read" | "fulltext.read" => MsgId::PluginCapFulltextRead,
        "library.fulltext.write" => MsgId::PluginCapFulltextWrite,
        "library.cite" | "cite.format" => MsgId::PluginCapCite,
        "library.cite.styles" => MsgId::PluginCapCiteStyles,
        "library.translate" | "translate.run" => MsgId::PluginCapTranslate,
        "library.sync" => MsgId::PluginCapSync,
        "clipboard.read" => MsgId::PluginCapClipboardRead,
        "clipboard.write" => MsgId::PluginCapClipboardWrite,
        "shell.open-url" | "shell.open" => MsgId::PluginCapShellOpenUrl,
        "shell.open-file" => MsgId::PluginCapShellOpenFile,
        "shell.reveal" => MsgId::PluginCapShellReveal,
        "plugins.read" => MsgId::PluginCapPluginsRead,
        "prefs.app-read" => MsgId::PluginCapPrefsRead,
        "secrets.use" => MsgId::PluginCapSecretsUse,
        "ui.webview" => MsgId::PluginCapUiWebview,
        "ui.windows" => MsgId::PluginCapUiWindows,
        "ui.theme" => MsgId::PluginCapUiTheme,
        "ui.drop" => MsgId::PluginCapUiDrop,
        "ui.navigate" => MsgId::PluginCapUiNavigate,
        "reader.read" => MsgId::PluginCapReaderRead,
        "reader.control" => MsgId::PluginCapReaderControl,
        "reader.ui" => MsgId::PluginCapReaderUi,
        "reader.themes" => MsgId::PluginCapReaderThemes,
        "annotations.read" => MsgId::PluginCapAnnotRead,
        "annotations.write" => MsgId::PluginCapAnnotWrite,
        "note-editor.read" => MsgId::PluginCapNoteRead,
        "note-editor.write" => MsgId::PluginCapNoteWrite,
        "note-editor.control" => MsgId::PluginCapNoteControl,
        "note-editor.ui" => MsgId::PluginCapNoteUi,
        "mcp.expose" => MsgId::PluginCapMcpExpose,
        _ => return None,
    };
    Some(tr(msg).to_string())
}

/// The plain text of a manifest permission reason. A reason without a space is a Fluent id, which
/// cannot be resolved before the plugin is installed, so it is not shown.
pub fn reason_text(reason: Option<&str>) -> Option<String> {
    reason
        .map(str::trim)
        .filter(|r| r.contains(' ') && !r.is_empty())
        .map(str::to_owned)
}

/// The heading of a risk group.
pub fn tier_label(tier: RiskTier) -> gpui::SharedString {
    match tier {
        RiskTier::None => tr(MsgId::PluginRiskNone),
        RiskTier::Low => tr(MsgId::PluginRiskLow),
        RiskTier::Medium => tr(MsgId::PluginRiskMedium),
        RiskTier::High => tr(MsgId::PluginRiskHigh),
    }
}

/// The icon of a risk group.
pub fn tier_icon(tier: RiskTier) -> &'static str {
    match tier {
        RiskTier::None | RiskTier::Low => "shield-check",
        RiskTier::Medium => "shield",
        RiskTier::High => "shield-alert",
    }
}

impl OverlayHostView {
    /// Shows the prompt. What plugins show waits until it is gone.
    pub(crate) fn ask_plugin_permissions(
        &mut self,
        prompt: PluginInstallPrompt,
        cx: &mut Context<Self>,
    ) {
        self.plugin_install = Some(prompt);
        self.needs_dialog_focus = true;
        self.state
            .update(cx, |st, cx| st.set_plugin_permissions_shown(true, cx));
    }

    /// Takes the prompt off the screen.
    pub(crate) fn take_plugin_install(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<PluginInstallPrompt> {
        self.state
            .update(cx, |st, cx| st.set_plugin_permissions_shown(false, cx));
        self.plugin_install.take()
    }

    /// Renders the install prompt over the app: the plugin's name, version and author, its
    /// permissions grouped by risk, a tick for each required one, the optional ones listed, and
    /// Cancel / the verb.
    pub(crate) fn render_plugin_install_prompt(
        &self,
        prompt: &PluginInstallPrompt,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let plan = &prompt.plan;
        let mut body = div().flex().flex_col().gap(px(12.)).w_full();

        body = body
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(icon("puzzle", 18., theme.primary_deep))
                    .child(
                        div()
                            .text_size(px(15. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.popover_foreground)
                            .child(prompt.heading()),
                    ),
            )
            .child(
                div()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(plan.description.clone().unwrap_or_default()),
            );

        if !prompt.asks_for_anything() {
            body = body.child(
                div()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(prompt.empty_permissions_text()),
            );
        } else {
            body = body.child(
                div()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.popover_foreground)
                    .child(if plan.previous_version.is_some() {
                        tr(MsgId::PluginPermNewVersionAsks)
                    } else {
                        tr(MsgId::PluginPermItAsks)
                    }),
            );
            for (group_index, group) in plan.groups.iter().enumerate() {
                if group.items.is_empty() {
                    continue;
                }
                let mut group_box = div().flex().flex_col().gap(px(6.)).w_full();
                let high = group.tier == RiskTier::High;
                group_box = group_box.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(
                            tier_icon(group.tier),
                            14.,
                            if high {
                                theme.destructive
                            } else {
                                theme.muted_foreground
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if high {
                                    theme.destructive
                                } else {
                                    theme.muted_foreground
                                })
                                .child(tier_label(group.tier)),
                        ),
                );
                for (item_index, item) in group.items.iter().enumerate() {
                    let mut row = div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .w_full()
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.background)
                        .p(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_row_dir(theme.dir)
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(13. * theme.scale))
                                        .text_color(theme.popover_foreground)
                                        .text_start(theme.dir)
                                        .child(permission_label(&item.id)),
                                )
                                // Immutable literal capability id so no language pack can disguise
                                // what permission is being granted.
                                .child(
                                    div()
                                        .font_family(theme.font_mono.clone())
                                        .text_size(px(10.5 * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .whitespace_nowrap()
                                        .child(item.id.clone()),
                                ),
                        );
                    if let Some(reason) = reason_text(item.reason.as_deref()) {
                        row = row.child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(reason),
                        );
                    }
                    if !item.optional {
                        let id = item.id.clone();
                        let label = permission_label(&id);
                        let checked = prompt.checked.contains(&id);
                        row = row.child(
                            toggle_switch(
                                ("plugin-install-permission", group_index * 16 + item_index),
                                checked,
                                theme,
                            )
                            .aria_label(label)
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                                    let id = id.clone();
                                    if let Some(prompt) = this.plugin_install.as_mut() {
                                        let on = !prompt.checked.contains(&id);
                                        prompt.toggle(&id, on);
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                },
                            )),
                        );
                    } else {
                        row = row.child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginAskedLater)),
                        );
                    }
                    group_box = group_box.child(row);
                }
                body = body.child(group_box);
            }
            body = body.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(tr(MsgId::ChromePluginUntickedRefused)),
            );
        }

        body = body.child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .flex_wrap()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "plugin-install-cancel",
                        tr(MsgId::SecurityCancel),
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                            this.take_plugin_install(cx);
                            cx.notify();
                        },
                    )),
                )
                .child(
                    button(
                        "plugin-install-confirm",
                        prompt.verb(),
                        None,
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                            let Some(prompt) = this.take_plugin_install(cx) else {
                                return;
                            };
                            let source = prompt.plan.source.clone();
                            let approved = prompt.approved();
                            let review = prompt.review_only;
                            this.state.update(cx, |st, cx| {
                                let result = if review {
                                    st.approve_plugin_permissions(&prompt.plan.id, &approved, cx)
                                } else {
                                    st.approve_plugin_install(&source, &approved, cx).map(|_| ())
                                };
                                if let Err(err) = result {
                                    st.toast(
                                        tr(MsgId::PluginPermSetupErr),
                                        Some(err),
                                        zn_ui_state::ToastKind::Error,
                                        cx,
                                    );
                                }
                            });
                            cx.notify();
                        },
                    )),
                ),
        );

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .px(px(12.))
            .py(px(12.))
            .child(
                div()
                    .id("plugin-install-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(gpui::rgba(0x00000044))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(
                            |this, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>| {
                                this.take_plugin_install(cx);
                                cx.notify();
                            },
                        ),
                    ),
            )
            .child(
                div()
                    .id("plugin-install-card")
                    .track_focus(&self.dialog_focus_handle)
                    .tab_group()
                    .role(gpui::Role::AlertDialog)
                    .aria_label(prompt.heading())
                    .on_key_down(cx.listener(Self::on_dialog_key_down))
                    .occlude()
                    .relative()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(crate::grow(theme.scale, 500.)))
                    .max_h(px(560.))
                    .overflow_y_scroll()
                    .rounded(px(theme.radius_panel))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .p(px(20.))
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zn_plugin_sup::{InstallAction, PromptGroup, PromptItem};

    fn plan(action: InstallAction, previous: Option<&str>, version: &str) -> PluginInstallPlan {
        PluginInstallPlan {
            id: "demo@zinc.test".into(),
            name: "Demo".into(),
            version: version.into(),
            previous_version: previous.map(str::to_owned),
            action,
            description: Some("A package".into()),
            author: Some("Someone".into()),
            source: std::path::PathBuf::from("C:/tmp/demo"),
            needs_approval: true,
            required: vec!["library.read".into(), "library.delete".into()],
            optional: vec!["ui.buttons".into()],
            removed: Vec::new(),
            groups: vec![
                PromptGroup {
                    tier: RiskTier::Low,
                    items: vec![PromptItem {
                        id: "library.read".into(),
                        tier: RiskTier::Low,
                        reason: None,
                        optional: false,
                    }],
                },
                PromptGroup {
                    tier: RiskTier::High,
                    items: vec![PromptItem {
                        id: "library.delete".into(),
                        tier: RiskTier::High,
                        reason: Some("Deletes the whole library".into()),
                        optional: false,
                    }],
                },
                PromptGroup {
                    tier: RiskTier::Low,
                    items: vec![PromptItem {
                        id: "ui.buttons".into(),
                        tier: RiskTier::Low,
                        reason: None,
                        optional: true,
                    }],
                },
            ],
            default_granted: vec!["library.read".into()],
        }
    }

    #[gpui::test]
    fn other_plugins_wait_while_the_prompt_is_open(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let state = cx.new(|_| zn_ui_state::AppState::open(None, true).expect("demo library"));
        let (overlay, vcx) = cx.add_window_view(|_, cx| OverlayHostView::new(state.clone(), cx));
        let waits = |vcx: &mut gpui::VisualTestContext| {
            state.read_with(vcx, |st, _| st.holds_plugin_ui())
        };
        for review in [false, true] {
            assert!(!waits(vcx));
            overlay.update(vcx, |view, cx| {
                let plan = plan(InstallAction::Install, None, "1.0.0");
                let prompt = if review {
                    PluginInstallPrompt::review(plan)
                } else {
                    PluginInstallPrompt::from_plan(plan)
                };
                view.ask_plugin_permissions(prompt, cx);
            });
            assert!(waits(vcx));
            let escape = gpui::Keystroke::parse("escape").expect("a key");
            overlay.update_in(vcx, |view, window, cx| {
                assert!(view.handle_dialog_key(&escape, window, cx));
            });
            assert!(!waits(vcx), "they appear when the prompt is gone");
        }
    }

    #[test]
    fn low_and_medium_are_ticked_and_high_is_not() {
        let prompt = PluginInstallPrompt::from_plan(plan(InstallAction::Install, None, "1.0.0"));
        assert_eq!(prompt.approved(), vec!["library.read".to_owned()]);
        assert!(!prompt.checked.contains("library.delete"));
        assert!(
            !prompt.checked.contains("ui.buttons"),
            "an optional id is never ticked"
        );
        assert_eq!(prompt.verb(), "Install");
        assert_eq!(prompt.heading(), "Demo 1.0.0 by Someone");
    }

    #[test]
    fn the_user_can_tick_a_high_permission_and_untick_a_low_one() {
        let mut prompt =
            PluginInstallPrompt::from_plan(plan(InstallAction::Install, None, "1.0.0"));
        prompt.toggle("library.delete", true);
        prompt.toggle("library.read", false);
        assert_eq!(prompt.approved(), vec!["library.delete".to_owned()]);
        prompt.toggle("ui.buttons", true);
        assert!(
            !prompt.checked.contains("ui.buttons"),
            "an optional id stays out of the prompt"
        );
    }

    #[test]
    fn an_update_says_it_asks_for_new_permissions() {
        let prompt =
            PluginInstallPrompt::from_plan(plan(InstallAction::Upgrade, Some("0.9.0"), "1.0.0"));
        assert_eq!(prompt.verb(), "Update");
        assert_eq!(prompt.heading(), "Demo 0.9.0 → 1.0.0 by Someone");
        assert!(prompt.asks_for_anything());
    }

    #[test]
    fn a_package_that_asks_for_nothing_says_so() {
        let mut empty = plan(InstallAction::Install, None, "1.0.0");
        empty.required.clear();
        empty.optional.clear();
        empty.groups.clear();
        let prompt = PluginInstallPrompt::from_plan(empty);
        assert!(!prompt.asks_for_anything());
        assert_eq!(
            prompt.empty_permissions_text(),
            "It asks for no permissions."
        );
    }

    #[test]
    fn a_permission_reads_as_a_sentence() {
        assert_eq!(
            permission_label("net.hosts:api.crossref.org"),
            "Connect to api.crossref.org"
        );
        assert_eq!(permission_label("net.hosts:*"), "Connect to any website");
        assert_eq!(
            permission_label("library.erase"),
            "Permanently delete items in your library"
        );
        for id in zn_plugin_sup::known_capabilities() {
            assert!(capability_label(id).is_some(), "`{id}` would show as an id");
        }
        assert_eq!(
            reason_text(Some("Notes are saved to disk")).as_deref(),
            Some("Notes are saved to disk")
        );
        assert_eq!(
            reason_text(Some("plugin.permission.reason.1")),
            None,
            "a Fluent id is not shown before the plugin is installed"
        );
        assert_eq!(reason_text(None), None);
        assert_eq!(tier_label(RiskTier::High), "High risk");
        assert_eq!(
            json!(tier_icon(RiskTier::Low)),
            json!("shield-check"),
            "the low-risk group says it is the safe one"
        );
    }
}

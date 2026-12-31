//! Settings > Integrations > Zotero port & background service.
//!
//! Shows live status for Zinc's Zotero-compatible local ports (`127.0.0.1:23119` for the
//! Browser Connector, Better BibTeX, and Zotero 10 Local API; `127.0.0.1:23116` for the
//! LibreOffice Zotero plugin and WordCraft) and lets the user configure port toggles,
//! close behavior (quit, background daemon, or system tray), and start-at-login.

use gpui::{
    ClipboardItem, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use zn_engine_ctl::zotero_compat::on_demand::EngineStart;
use zn_engine_ctl::zotero_compat::{BackgroundServiceMode, ZoteroPortState};
use zn_engine_ctl::{DEFAULT_CONNECTOR_PORT, DEFAULT_WORD_PROCESSOR_PORT};
use zn_i18n::MsgId;
use zn_ui_state::{AppState, ServiceStatus};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, divider, icon, toggle_switch, tr, tr_args};

use crate::controls::{BadgeTone, segmented, setting_row_block, status_badge};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

/// Sample Zotero 10 Local API endpoint served on port 23119 when enabled.
pub(crate) const ZOTERO_LOCAL_API_ITEMS_URL: &str = "http://127.0.0.1:23119/api/users/0/items";

/// Which Zotero-compatible local port a status row represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ZoteroPortKind {
    /// Port 23119: Browser Connector, Better BibTeX & Local API.
    Http,
    /// Port 23116: LibreOffice Zotero plugin & WordCraft.
    WordProcessor,
}

/// Visual status badge and optional busy-port guidance for a Zotero port row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PortStatusPresentation {
    pub badge_label: SharedString,
    pub badge_tone: BadgeTone,
    pub busy_note: Option<SharedString>,
}

/// Map a port kind and live [`ZoteroPortState`] to its badge label, tone, and optional busy note.
pub(crate) fn port_status_presentation(
    kind: ZoteroPortKind,
    state: ZoteroPortState,
) -> PortStatusPresentation {
    match (kind, state) {
        (ZoteroPortKind::Http, ZoteroPortState::Active) => PortStatusPresentation {
            badge_label: tr_args(MsgId::SettingsPortActiveOn, &[("port", "23119")]),
            badge_tone: BadgeTone::Success,
            busy_note: None,
        },
        (ZoteroPortKind::Http, ZoteroPortState::BusyByOther) => PortStatusPresentation {
            badge_label: tr_args(MsgId::SettingsPortBusyBadge, &[("port", "23119")]),
            badge_tone: BadgeTone::Warning,
            busy_note: Some(tr(MsgId::SettingsPort23119BusyHint)),
        },
        (ZoteroPortKind::Http, ZoteroPortState::Disabled) => PortStatusPresentation {
            badge_label: tr(MsgId::CommonOff),
            badge_tone: BadgeTone::Muted,
            busy_note: None,
        },
        (ZoteroPortKind::Http, ZoteroPortState::Offline) => PortStatusPresentation {
            badge_label: tr(MsgId::DocScanStarting),
            badge_tone: BadgeTone::Muted,
            busy_note: None,
        },
        (ZoteroPortKind::WordProcessor, ZoteroPortState::Active) => PortStatusPresentation {
            badge_label: tr(MsgId::FirstRunLoActive),
            badge_tone: BadgeTone::Success,
            busy_note: None,
        },
        (ZoteroPortKind::WordProcessor, ZoteroPortState::BusyByOther) => PortStatusPresentation {
            badge_label: tr_args(MsgId::SettingsPortBusyBadge, &[("port", "23116")]),
            badge_tone: BadgeTone::Warning,
            busy_note: Some(tr(MsgId::SettingsPort23116BusyHint)),
        },
        (ZoteroPortKind::WordProcessor, ZoteroPortState::Disabled) => PortStatusPresentation {
            badge_label: tr(MsgId::CommonOff),
            badge_tone: BadgeTone::Muted,
            busy_note: None,
        },
        (ZoteroPortKind::WordProcessor, ZoteroPortState::Offline) => PortStatusPresentation {
            badge_label: tr(MsgId::DocScanStarting),
            badge_tone: BadgeTone::Muted,
            busy_note: None,
        },
    }
}

/// Plain-language caption explaining each "When Zinc closes" background service mode.
/// `engine` is how apps get the citation engine while Zinc is closed, and `watching` whether
/// documents are watched: "Quit completely" is not the whole truth then.
pub(crate) fn background_mode_description(
    mode: BackgroundServiceMode,
    engine: EngineStart,
    watching: bool,
) -> SharedString {
    match mode {
        BackgroundServiceMode::Off => match engine {
            // On macOS closing the window leaves the app itself running.
            EngineStart::Off | EngineStart::OnRequest if watching && !cfg!(target_os = "macos") => {
                tr(MsgId::SettingsPortCloseEngineWatched)
            }
            EngineStart::Off => tr(MsgId::SettingsPortCloseStopsAll),
            EngineStart::OnRequest => tr(MsgId::SettingsPortCloseStopsOnDemand),
            EngineStart::AtLogin => tr(MsgId::SettingsPortCloseKeepsEngine),
        },
        BackgroundServiceMode::HeadlessDaemon => tr(MsgId::SettingsPortCloseHeadless),
        BackgroundServiceMode::SystemTray => tr(MsgId::SettingsPortCloseTray),
    }
}

/// Explains the switch that lets apps start the citation engine, and why it is off by default
/// next to Zotero.
pub(crate) fn engine_on_demand_description(
    start: EngineStart,
    zotero_here: bool,
    watching: bool,
) -> String {
    let mut text = match start {
        EngineStart::AtLogin => tr(MsgId::SettingsPortEngineAtLoginDesc).to_string(),
        EngineStart::Off | EngineStart::OnRequest => {
            tr(MsgId::SettingsPortEngineOnRequestDesc).to_string()
        }
    };
    if watching && start != EngineStart::AtLogin {
        text.push_str(tr(MsgId::SettingsPortEngineWatchingExtra).as_ref());
    }
    if zotero_here {
        text.push_str(tr(MsgId::SettingsPortEngineZoteroExtra).as_ref());
    }
    text
}

/// Live LibreOffice & WordCraft status badge for the `integrations.word` row.
pub(crate) fn word_processor_integration_badge(state: ZoteroPortState) -> (SharedString, BadgeTone) {
    match state {
        ZoteroPortState::Active => (tr(MsgId::SettingsPortWordReady), BadgeTone::Success),
        ZoteroPortState::BusyByOther => (tr(MsgId::SettingsPort23116BusyCap), BadgeTone::Warning),
        ZoteroPortState::Disabled => (tr(MsgId::SettingsPort23116Off), BadgeTone::Muted),
        ZoteroPortState::Offline => (tr(MsgId::SettingsPort23116Starting), BadgeTone::Muted),
    }
}

/// Summary `(description, badge_label, badge_tone)` for the Browser Connector row in
/// Settings > Integrations > Integration status.
pub(crate) fn connector_service_row_summary(svc: &ServiceStatus) -> (String, String, BadgeTone) {
    let default_s = DEFAULT_CONNECTOR_PORT.to_string();
    if svc.connector_running && svc.connector_port > 0 {
        let port_s = svc.connector_port.to_string();
        if svc.connector_port == DEFAULT_CONNECTOR_PORT {
            (
                tr_args(
                    MsgId::SettingsPortListeningZotero,
                    &[("port", default_s.as_str())],
                )
                .to_string(),
                tr_args(MsgId::SettingsPortActiveOn, &[("port", default_s.as_str())]).to_string(),
                BadgeTone::Success,
            )
        } else if svc.zotero_port_state == ZoteroPortState::BusyByOther {
            (
                tr_args(
                    MsgId::SettingsPortBusyFallback,
                    &[
                        ("default_port", default_s.as_str()),
                        ("port", port_s.as_str()),
                    ],
                )
                .to_string(),
                tr_args(MsgId::SettingsPortFallbackBadge, &[("port", port_s.as_str())]).to_string(),
                BadgeTone::Warning,
            )
        } else {
            (
                tr_args(MsgId::SettingsPortListeningAddr, &[("port", port_s.as_str())]).to_string(),
                tr_args(MsgId::SettingsPortActiveOn, &[("port", port_s.as_str())]).to_string(),
                BadgeTone::Success,
            )
        }
    } else if svc.connector_running {
        (
            tr(MsgId::SettingsPortLocalActive).to_string(),
            tr(MsgId::ChatStatusConnected).to_string(),
            BadgeTone::Success,
        )
    } else if svc.zotero_port_state == ZoteroPortState::Disabled {
        (
            tr_args(
                MsgId::SettingsPortZoteroHttpOff,
                &[("port", default_s.as_str())],
            )
            .to_string(),
            tr(MsgId::CommonOff).to_string(),
            BadgeTone::Muted,
        )
    } else {
        (
            tr(MsgId::SettingsPortLocalPaused).to_string(),
            tr(MsgId::StatusOffline).to_string(),
            BadgeTone::Muted,
        )
    }
}

/// Summary `(description, badge_label, badge_tone)` for the Word Processor Port row in
/// Settings > Integrations > Integration status.
pub(crate) fn word_processor_service_row_summary(
    svc: &ServiceStatus,
) -> (String, String, BadgeTone) {
    let default_s = DEFAULT_WORD_PROCESSOR_PORT.to_string();
    match svc.word_processor_port_state {
        ZoteroPortState::Active => {
            let port = if svc.word_processor_port > 0 {
                svc.word_processor_port
            } else {
                DEFAULT_WORD_PROCESSOR_PORT
            };
            let port_s = port.to_string();
            (
                tr_args(MsgId::SettingsPortListeningWord, &[("port", port_s.as_str())]).to_string(),
                tr_args(MsgId::SettingsPortActiveOn, &[("port", port_s.as_str())]).to_string(),
                BadgeTone::Success,
            )
        }
        ZoteroPortState::BusyByOther => {
            let desc = if svc.word_processor_port > 0
                && svc.word_processor_port != DEFAULT_WORD_PROCESSOR_PORT
            {
                let port_s = svc.word_processor_port.to_string();
                tr_args(
                    MsgId::SettingsPortBusyFallback,
                    &[
                        ("default_port", default_s.as_str()),
                        ("port", port_s.as_str()),
                    ],
                )
                .to_string()
            } else {
                tr_args(
                    MsgId::SettingsPortInUseOther,
                    &[("port", default_s.as_str())],
                )
                .to_string()
            };
            (
                desc,
                tr_args(MsgId::SettingsPortBusyBadge, &[("port", default_s.as_str())]).to_string(),
                BadgeTone::Warning,
            )
        }
        ZoteroPortState::Disabled => (
            tr_args(MsgId::SettingsPortWordOff, &[("port", default_s.as_str())]).to_string(),
            tr(MsgId::CommonOff).to_string(),
            BadgeTone::Muted,
        ),
        ZoteroPortState::Offline => (
            tr(MsgId::SettingsPortStartingWord).to_string(),
            tr(MsgId::DocScanStarting).to_string(),
            BadgeTone::Muted,
        ),
    }
}

fn render_port_status_row(
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    badge_label: impl Into<SharedString>,
    badge_tone: BadgeTone,
    busy_note: Option<SharedString>,
    theme: &ThemeTokens,
) -> Div {
    let mut row = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .px(px(10.))
        .py(px(8.))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(title.into()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(subtitle.into()),
                        ),
                )
                .child(status_badge(badge_label.into(), badge_tone, theme)),
        );

    if let Some(note) = busy_note {
        row = row.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(6.))
                .rounded(px(theme.radius_sm))
                .bg(theme.warning)
                .px(px(8.))
                .py(px(6.))
                .child(
                    div()
                        .pt(px(2.))
                        .child(icon("alert-triangle", 12., theme.warning_foreground)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11. * theme.scale))
                        .line_height(px(15. * theme.scale))
                        .text_color(theme.warning_foreground)
                        .child(note),
                ),
        );
    }

    row
}

fn render_toggle_row(
    label: impl Into<SharedString>,
    description: impl Into<SharedString>,
    control: impl IntoElement,
    theme: &ThemeTokens,
) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(16.))
        .gap_y(px(8.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(160.))
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(label.into()),
                )
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .line_height(px(16. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(description.into()),
                ),
        )
        .child(div().flex().flex_none().items_center().child(control))
}

/// The programs that got "Always Allow" for changing the library, each with a way to end that.
#[cfg(not(target_arch = "wasm32"))]
fn allowed_programs(
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &Context<SettingsView>,
) -> Option<Div> {
    let programs = state.read(cx).local_api_programs.clone();
    let muted = |text: String| {
        div()
            .text_size(px(11.5 * theme.scale))
            .line_height(px(16. * theme.scale))
            .text_color(theme.muted_foreground)
            .child(text)
    };
    let heading = div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(12.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(tr(MsgId::SettingsPortAllowedProgramsTitle)),
        )
        .child(muted(if programs.is_empty() {
            tr(MsgId::SettingsPortAllowedProgramsEmpty).to_string()
        } else {
            tr(MsgId::SettingsPortAllowedProgramsDesc).to_string()
        }));
    let rows = programs.into_iter().enumerate().map(|(ix, program)| {
        let state = state.clone();
        let day = program.allowed_at.split('T').next().unwrap_or_default();
        let details = match &program.origin {
            Some(origin) => zn_i18n::tf(
                MsgId::SettingsPortAllowedOnOrigin,
                &[
                    ("day", zn_i18n::Arg::Ltr(day)),
                    ("origin", zn_i18n::Arg::Ltr(origin)),
                ],
            ),
            None => zn_i18n::tf(
                MsgId::SettingsPortAllowedOn,
                &[("day", zn_i18n::Arg::Ltr(day))],
            ),
        };
        let remove_aria = zn_i18n::tf(
            MsgId::SettingsPortRemoveProgramAria,
            &[("program", zn_i18n::Arg::Text(&program.program))],
        );
        div()
            .debug_selector(move || format!("local-api-program-{ix}"))
            .flex()
            .items_center()
            .gap(px(10.))
            .w_full()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.card)
            .px(px(10.))
            .py(px(7.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(program.program.clone()),
                    )
                    .child(muted(details).truncate()),
            )
            .child(
                button(
                    ("settings-local-api-remove", ix),
                    tr(MsgId::SettingsPortRemoveProgramBtn),
                    None,
                    ButtonVariant::Outline,
                    24.,
                    theme,
                )
                .aria_label(remove_aria)
                .debug_selector(move || format!("local-api-remove-{ix}"))
                .on_click(move |_, _, cx| {
                    state.update(cx, |s, cx| s.remove_local_api_program(&program.id, cx));
                }),
            )
    });
    Some(div().flex().flex_col().gap(px(6.)).w_full().child(heading).children(rows))
}

/// Other programs do not reach the library in a browser.
#[cfg(target_arch = "wasm32")]
fn allowed_programs(
    _: &Entity<AppState>,
    _: &ThemeTokens,
    _: &Context<SettingsView>,
) -> Option<Div> {
    None
}

/// Render Settings > Integrations > Zotero port & background service.
pub(crate) fn render_zotero_port_row(
    state: &Entity<AppState>,
    meta: &'static SettingMeta,
    last: bool,
    svc: &ServiceStatus,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let http_pres = if cfg!(target_arch = "wasm32") {
        PortStatusPresentation {
            badge_label: tr(MsgId::SettingsStatusDesktopOnly),
            badge_tone: BadgeTone::Muted,
            busy_note: None,
        }
    } else {
        port_status_presentation(ZoteroPortKind::Http, svc.zotero_port_state)
    };
    let wp_pres = if cfg!(target_arch = "wasm32") {
        PortStatusPresentation {
            badge_label: tr(MsgId::SettingsStatusDesktopOnly),
            badge_tone: BadgeTone::Muted,
            busy_note: None,
        }
    } else {
        port_status_presentation(ZoteroPortKind::WordProcessor, svc.word_processor_port_state)
    };

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.background)
        .p(px(12.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(icon("plug", 15., theme.primary))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsZoteroPortLiveStatus)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsZoteroPortDesc),
                                ),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(render_port_status_row(
                    tr(MsgId::SettingsPortZoteroHttpTitle),
                    tr(MsgId::SettingsPortZoteroHttpSub),
                    http_pres.badge_label,
                    http_pres.badge_tone,
                    http_pres.busy_note,
                    theme,
                ))
                .child(render_port_status_row(
                    tr(MsgId::SettingsPortWordTitle),
                    tr(MsgId::SettingsPortWordSub),
                    wp_pres.badge_label,
                    wp_pres.badge_tone,
                    wp_pres.busy_note,
                    theme,
                )),
        );

    if cfg!(target_arch = "wasm32") {
        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(6.))
                .rounded(px(theme.radius_md))
                .bg(theme.muted)
                .px(px(8.))
                .py(px(6.))
                .child(div().pt(px(2.)).child(icon("info", 12., theme.muted_foreground)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .line_height(px(16. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsZoteroPortDesktopOnly),
                        ),
                ),
        );
    } else {
        let compat = &svc.zotero_compat;

        let st_http = state.clone();
        let http_toggle = toggle_switch(
            "settings-zotero-port-http",
            compat.zotero_port_enabled,
            theme,
        )
        .on_click(move |_ev, _window, cx| {
            st_http.update(cx, |s, cx| {
                let mut next = s.zotero_compat_settings();
                next.zotero_port_enabled = !next.zotero_port_enabled;
                s.set_zotero_compat_settings(next, cx);
            });
        });

        let st_api = state.clone();
        let local_api_toggle = toggle_switch(
            "settings-zotero-local-api",
            compat.zotero_local_api_enabled,
            theme,
        )
        .on_click(move |_ev, _window, cx| {
            st_api.update(cx, |s, cx| {
                let mut next = s.zotero_compat_settings();
                next.zotero_local_api_enabled = !next.zotero_local_api_enabled;
                s.set_zotero_compat_settings(next, cx);
            });
        });

        let mut local_api_block = div().flex().flex_col().gap(px(6.)).w_full().child(
            render_toggle_row(
                tr(MsgId::SettingsPortEnableLocalApi),
                tr(MsgId::SettingsPortEnableLocalApiDesc),
                local_api_toggle,
                theme,
            ),
        );

        if compat.zotero_local_api_enabled && svc.zotero_port_state == ZoteroPortState::Active {
            local_api_block = local_api_block.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .px(px(8.))
                    .py(px(5.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(theme.font_mono.clone())
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(ZOTERO_LOCAL_API_ITEMS_URL),
                    )
                    .child(
                        button(
                            "settings-zotero-local-api-copy",
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpCopyUrl),
                            Some("copy"),
                            ButtonVariant::Outline,
                            24.,
                            theme,
                        )
                        .on_click(cx.listener(move |_this, _ev, _window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                ZOTERO_LOCAL_API_ITEMS_URL.to_owned(),
                            ));
                        })),
                    ),
            );
        }

        let st_wp = state.clone();
        let wp_toggle = toggle_switch(
            "settings-zotero-port-word-processor",
            compat.word_processor_port_enabled,
            theme,
        )
        .on_click(move |_ev, _window, cx| {
            st_wp.update(cx, |s, cx| {
                let mut next = s.zotero_compat_settings();
                next.word_processor_port_enabled = !next.word_processor_port_enabled;
                s.set_zotero_compat_settings(next, cx);
            });
        });

        let st_bg = state.clone();
        let lbl_quit = tr(MsgId::SettingsPortQuitCompletely);
        let lbl_daemon = tr(MsgId::SettingsPortBackgroundDaemon);
        let lbl_tray = tr(MsgId::SettingsPortSystemTray);
        let bg_mode_control = segmented(
            "settings-zotero-background-mode",
            compat.background_mode,
            &[
                (BackgroundServiceMode::Off, lbl_quit.as_ref()),
                (BackgroundServiceMode::HeadlessDaemon, lbl_daemon.as_ref()),
                (BackgroundServiceMode::SystemTray, lbl_tray.as_ref()),
            ],
            theme,
            move |mode, _window, cx| {
                st_bg.update(cx, |s, cx| {
                    let mut next = s.zotero_compat_settings();
                    next.background_mode = mode;
                    s.set_zotero_compat_settings(next, cx);
                });
            },
        );

        let watching = state.read(cx).watches_while_closed();
        let engine_on = compat.engine_on_demand_enabled(zn_services::on_demand::zotero_on_this_computer);
        let engine_start = zn_engine_ctl::zotero_compat::on_demand::engine_start_when_on();
        let st_engine = state.clone();
        let engine_toggle = toggle_switch("settings-zotero-engine-on-demand", engine_on, theme)
            .on_click(move |_ev, _window, cx| {
                st_engine.update(cx, |s, cx| {
                    let mut next = s.zotero_compat_settings();
                    next.engine_on_demand = Some(!engine_on);
                    s.set_zotero_compat_settings(next, cx);
                });
            });

        let st_login = state.clone();
        let login_toggle = toggle_switch(
            "settings-zotero-start-at-login",
            compat.start_at_login,
            theme,
        )
        .on_click(move |_ev, _window, cx| {
            st_login.update(cx, |s, cx| {
                let mut next = s.zotero_compat_settings();
                next.start_at_login = !next.start_at_login;
                s.set_zotero_compat_settings(next, cx);
            });
        });

        card = card
            .child(divider(theme))
            .child(render_toggle_row(
                tr(MsgId::SettingsPortUseZoteroHttp),
                tr(MsgId::SettingsPortUseZoteroHttpDesc),
                http_toggle,
                theme,
            ))
            .child(divider(theme))
            .child(local_api_block)
            .child(divider(theme))
            .children(allowed_programs(state, theme, cx))
            .child(divider(theme))
            .child(render_toggle_row(
                tr(MsgId::SettingsPortUseWordPort),
                tr(MsgId::SettingsPortUseWordPortDesc),
                wp_toggle,
                theme,
            ))
            .child(divider(theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsZoteroPortWhenCloses)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .line_height(px(16. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(background_mode_description(
                                        compat.background_mode,
                                        if engine_on { engine_start } else { EngineStart::Off },
                                        watching,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .child(bg_mode_control),
                    ),
            )
            .child(divider(theme))
            .child(render_toggle_row(
                tr(MsgId::SettingsPortStartEngineOnDemand),
                engine_on_demand_description(
                    engine_start,
                    zn_services::on_demand::zotero_on_this_computer(),
                    watching,
                ),
                engine_toggle,
                theme,
            ))
            .child(divider(theme))
            .child(render_toggle_row(
                tr(MsgId::SettingsPortStartAtLogin),
                tr(MsgId::SettingsPortStartAtLoginDesc),
                login_toggle,
                theme,
            ));
    }

    setting_row_block(
        crate::sections::localized_setting_label(meta).as_ref(),
        crate::sections::localized_setting_description(meta).as_deref(),
        last,
        card.into_any_element(),
        theme,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sections::{SectionId, matching_settings_for_section, query_tokens};

    #[test]
    fn port_status_presentation_covers_all_variants_for_both_ports() {
        let http_active = port_status_presentation(ZoteroPortKind::Http, ZoteroPortState::Active);
        assert_eq!(http_active.badge_label, "Active on :23119");
        assert_eq!(http_active.badge_tone, BadgeTone::Success);
        assert!(http_active.busy_note.is_none());

        let http_busy =
            port_status_presentation(ZoteroPortKind::Http, ZoteroPortState::BusyByOther);
        assert_eq!(http_busy.badge_label, "Port 23119 busy");
        assert_eq!(http_busy.badge_tone, BadgeTone::Warning);
        assert!(
            http_busy
                .busy_note
                .is_some_and(|n| n.contains("23119") && n.contains("Zotero"))
        );

        let http_disabled =
            port_status_presentation(ZoteroPortKind::Http, ZoteroPortState::Disabled);
        assert_eq!(http_disabled.badge_label, "Off");
        assert_eq!(http_disabled.badge_tone, BadgeTone::Muted);
        assert!(http_disabled.busy_note.is_none());

        let http_offline = port_status_presentation(ZoteroPortKind::Http, ZoteroPortState::Offline);
        assert_eq!(http_offline.badge_label, "Starting…");
        assert_eq!(http_offline.badge_tone, BadgeTone::Muted);
        assert!(http_offline.busy_note.is_none());

        let wp_active =
            port_status_presentation(ZoteroPortKind::WordProcessor, ZoteroPortState::Active);
        assert_eq!(wp_active.badge_label, "Active on :23116");
        assert_eq!(wp_active.badge_tone, BadgeTone::Success);
        assert!(wp_active.busy_note.is_none());

        let wp_busy =
            port_status_presentation(ZoteroPortKind::WordProcessor, ZoteroPortState::BusyByOther);
        assert_eq!(wp_busy.badge_label, "Port 23116 busy");
        assert_eq!(wp_busy.badge_tone, BadgeTone::Warning);
        assert!(
            wp_busy
                .busy_note
                .is_some_and(|n| n.contains("23116") && n.contains("LibreOffice"))
        );

        let wp_disabled =
            port_status_presentation(ZoteroPortKind::WordProcessor, ZoteroPortState::Disabled);
        assert_eq!(wp_disabled.badge_label, "Off");
        assert_eq!(wp_disabled.badge_tone, BadgeTone::Muted);
        assert!(wp_disabled.busy_note.is_none());

        let wp_offline =
            port_status_presentation(ZoteroPortKind::WordProcessor, ZoteroPortState::Offline);
        assert_eq!(wp_offline.badge_label, "Starting…");
        assert_eq!(wp_offline.badge_tone, BadgeTone::Muted);
        assert!(wp_offline.busy_note.is_none());

        assert_eq!(
            word_processor_integration_badge(ZoteroPortState::Active),
            (SharedString::from("LibreOffice & WordCraft Ready"), BadgeTone::Success)
        );
        assert_eq!(
            word_processor_integration_badge(ZoteroPortState::BusyByOther),
            (SharedString::from("Port 23116 Busy"), BadgeTone::Warning)
        );
        assert_eq!(
            word_processor_integration_badge(ZoteroPortState::Disabled),
            (SharedString::from("Port 23116 Off"), BadgeTone::Muted)
        );
        assert_eq!(
            word_processor_integration_badge(ZoteroPortState::Offline),
            (SharedString::from("Port 23116 Starting…"), BadgeTone::Muted)
        );
    }

    #[test]
    fn background_mode_descriptions_cover_all_variants() {
        let text = |mode| background_mode_description(mode, EngineStart::Off, false);
        let off = text(BackgroundServiceMode::Off);
        let daemon = text(BackgroundServiceMode::HeadlessDaemon);
        let tray = text(BackgroundServiceMode::SystemTray);

        assert!(!off.trim().is_empty());
        assert!(!daemon.trim().is_empty());
        assert!(!tray.trim().is_empty());
        assert_ne!(off, daemon);
        assert_ne!(daemon, tray);
        assert_ne!(off, tray);

        assert!(daemon.contains("headless service"));
        assert!(tray.contains("system tray"));
    }

    #[test]
    fn engine_switch_says_when_it_competes_with_zotero_or_cannot_start_on_request() {
        let plain = engine_on_demand_description(EngineStart::OnRequest, false, false);
        assert!(plain.contains("15 minutes") && !plain.contains("Zotero"));
        let beside_zotero = engine_on_demand_description(EngineStart::Off, true, false);
        assert!(beside_zotero.contains("Zotero is on this computer"));
        let at_login = engine_on_demand_description(EngineStart::AtLogin, false, false);
        assert!(at_login.contains("when you sign in") && !at_login.contains("15 minutes"));
        assert!(at_login.contains("Quit completely"));
    }

    #[test]
    fn quit_completely_says_when_the_engine_stays() {
        let quit = |engine| background_mode_description(BackgroundServiceMode::Off, engine, false);
        assert!(quit(EngineStart::Off).starts_with("Stops Zinc and its local Zotero ports"));
        assert!(!quit(EngineStart::OnRequest).contains("keeps running"));
        assert!(quit(EngineStart::AtLogin).contains("engine keeps running"));
        assert!(!quit(EngineStart::AtLogin).contains("Stops Zinc"));

        for start in [EngineStart::Off, EngineStart::OnRequest] {
            let text = background_mode_description(BackgroundServiceMode::Off, start, true);
            assert_eq!(text.contains("note folders"), !cfg!(target_os = "macos"));
            assert!(engine_on_demand_description(start, false, true).contains("note folders"));
        }
    }

    #[test]
    fn local_services_summaries_show_actual_ports_and_fallback() {
        let active = ServiceStatus {
            connector_running: true,
            connector_port: DEFAULT_CONNECTOR_PORT,
            zotero_port_state: ZoteroPortState::Active,
            word_processor_running: true,
            word_processor_port: DEFAULT_WORD_PROCESSOR_PORT,
            word_processor_port_state: ZoteroPortState::Active,
            ..ServiceStatus::default()
        };
        let (conn_desc, conn_badge, conn_tone) = connector_service_row_summary(&active);
        assert!(conn_desc.contains("23119"));
        assert_eq!(conn_badge, "Active on :23119");
        assert_eq!(conn_tone, BadgeTone::Success);

        let (wp_desc, wp_badge, wp_tone) = word_processor_service_row_summary(&active);
        assert!(wp_desc.contains("23116"));
        assert_eq!(wp_badge, "Active on :23116");
        assert_eq!(wp_tone, BadgeTone::Success);

        let fallback = ServiceStatus {
            connector_running: true,
            connector_port: 49152,
            zotero_port_state: ZoteroPortState::BusyByOther,
            word_processor_running: true,
            word_processor_port: 49153,
            word_processor_port_state: ZoteroPortState::BusyByOther,
            ..ServiceStatus::default()
        };
        let (fb_desc, fb_badge, fb_tone) = connector_service_row_summary(&fallback);
        assert!(fb_desc.contains("23119") && fb_desc.contains("49152"));
        assert_eq!(fb_badge, "Fallback :49152");
        assert_eq!(fb_tone, BadgeTone::Warning);

        let (wp_fb_desc, wp_fb_badge, wp_fb_tone) = word_processor_service_row_summary(&fallback);
        assert!(wp_fb_desc.contains("23116") && wp_fb_desc.contains("49153"));
        assert_eq!(wp_fb_badge, "Port 23116 busy");
        assert_eq!(wp_fb_tone, BadgeTone::Warning);
    }

    #[test]
    fn integrations_zotero_port_search_keywords_match() {
        for query in [
            "23119",
            "23116",
            "libreoffice",
            "wordcraft",
            "local api",
            "programs permission",
            "tray",
            "login",
            "citation engine",
        ] {
            let tokens = query_tokens(query);
            let hits = matching_settings_for_section(SectionId::Integrations, &tokens);
            assert!(
                hits.iter().any(|m| m.id == "integrations.zotero_port"),
                "query '{query}' should match integrations.zotero_port"
            );
        }

        for query in ["libreoffice", "wordcraft"] {
            let tokens = query_tokens(query);
            let hits = matching_settings_for_section(SectionId::Integrations, &tokens);
            assert!(
                hits.iter().any(|m| m.id == "integrations.word"),
                "query '{query}' should match integrations.word"
            );
        }
    }
}

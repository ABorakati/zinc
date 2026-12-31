//! Formatting toolbar for the built-in rich note editor.
//!
//! The toolbar is a plain GPUI component: every button runs a named command on the editor through
//! `ItemPaneView::native_command`, and its pressed state comes from the editor's selection state
//! (a JSON value pushed through `SelectionChanged`).

use gpui::{Context, Div, FontWeight, SharedString, Stateful, div, prelude::*, px};
use serde_json::{Value, json};
use zn_ui_theme::{ThemeTokens, icon, parse_hex_color, with_alpha};

use crate::ItemPaneView;

/// Which small panel is open under the toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotePanel {
    None,
    Highlight,
    Text,
    Heading,
    Link,
}

/// Zotero's note highlight palette (note-editor src/core/schema/colors.js `HIGHLIGHT_COLORS`), in Zotero's order.
/// Highlights are stored half transparent (`80` alpha), as Zotero writes them, so notes look the same in both apps.
pub(crate) const HIGHLIGHT_PALETTE: &[(zn_i18n::MsgId, &str)] = &[
    (zn_i18n::MsgId::ColorRed, "#ff666680"),
    (zn_i18n::MsgId::ColorOrange, "#f1983780"),
    (zn_i18n::MsgId::ColorYellow, "#ffd40080"),
    (zn_i18n::MsgId::ColorGreen, "#5fb23680"),
    (zn_i18n::MsgId::ColorPurple, "#a28ae580"),
    (zn_i18n::MsgId::ColorMagenta, "#e56eee80"),
    (zn_i18n::MsgId::ColorBlue, "#2ea8e580"),
    (zn_i18n::MsgId::ColorGray, "#aaaaaa80"),
];

/// Zotero's note text colours (`TEXT_COLORS` in the same file), in Zotero's order.
pub(crate) const TEXT_PALETTE: &[(zn_i18n::MsgId, &str)] = &[
    (zn_i18n::MsgId::ColorRed, "#ff2020"),
    (zn_i18n::MsgId::ColorOrange, "#ff7700"),
    (zn_i18n::MsgId::ColorYellow, "#ffcb00"),
    (zn_i18n::MsgId::ColorGreen, "#4eb31c"),
    (zn_i18n::MsgId::ColorPurple, "#7953e3"),
    (zn_i18n::MsgId::ColorMagenta, "#eb52f7"),
    (zn_i18n::MsgId::ColorBlue, "#05a2ef"),
    (zn_i18n::MsgId::ColorGray, "#7e8386"),
];

/// Heading choices shown in the "Text style" panel: (label, `setBlock` type).
pub(crate) const BLOCK_CHOICES: &[(zn_i18n::MsgId, &str)] = &[
    (zn_i18n::MsgId::NoteStyleParagraph, "paragraph"),
    (zn_i18n::MsgId::NoteStyleH1, "heading1"),
    (zn_i18n::MsgId::NoteStyleH2, "heading2"),
    (zn_i18n::MsgId::NoteStyleH3, "heading3"),
    (zn_i18n::MsgId::NoteStyleH4, "heading4"),
    (zn_i18n::MsgId::NoteStyleH5, "heading5"),
    (zn_i18n::MsgId::NoteStyleH6, "heading6"),
    (zn_i18n::MsgId::NoteStyleCodeBlock, "code"),
    (zn_i18n::MsgId::NoteStyleMathBlock, "math"),
];

/// A readable copy of the editor's selection state.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ToolbarState {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub sub: bool,
    pub sup: bool,
    pub text_color: Option<String>,
    pub bg_color: Option<String>,
    pub link: Option<String>,
    pub block: String,
    pub can_undo: bool,
    pub can_redo: bool,
}

impl ToolbarState {
    pub(crate) fn from_json(v: &Value) -> Self {
        let marks = &v["marks"];
        let flag = |k: &str| marks[k].as_bool().unwrap_or(false);
        let text = |k: &str| marks[k].as_str().map(str::to_owned);
        let script = marks["script"].as_str().unwrap_or("");
        Self {
            bold: flag("bold"),
            italic: flag("italic"),
            underline: flag("underline"),
            strike: flag("strike"),
            code: flag("code"),
            sub: script == "sub",
            sup: script == "sup",
            text_color: text("textColor"),
            bg_color: text("bgColor"),
            link: text("link"),
            block: v["block"].as_str().unwrap_or("paragraph").to_owned(),
            can_undo: v["canUndo"].as_bool().unwrap_or(false),
            can_redo: v["canRedo"].as_bool().unwrap_or(false),
        }
    }

    /// Short label for the heading button.
    pub(crate) fn block_label(&self) -> SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self.block.as_str() {
            "heading1" => MsgId::NoteStyleH1,
            "heading2" => MsgId::NoteStyleH2,
            "heading3" => MsgId::NoteStyleH3,
            "heading4" => MsgId::NoteStyleH4,
            "heading5" => MsgId::NoteStyleH5,
            "heading6" => MsgId::NoteStyleH6,
            "code" => MsgId::NoteStyleCodeBlock,
            "math" => MsgId::NoteStyleMath,
            _ => MsgId::NoteStyleTextStyle,
        })
    }
}

/// Find the library key of the item a citation points at, from the citation's JSON.
///
/// Zotero stores cited items as URIs such as `http://zotero.org/users/local/abcd/items/ITEMKEY`.
pub(crate) fn cited_item_key(citation: &Value) -> Option<String> {
    match citation {
        Value::String(s) => {
            let (_, tail) = s.rsplit_once("/items/")?;
            let key: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            (!key.is_empty()).then_some(key)
        }
        Value::Array(a) => a.iter().find_map(cited_item_key),
        Value::Object(o) => o
            .values()
            .find_map(cited_item_key),
        _ => None,
    }
}

fn tool_btn(
    id: impl Into<SharedString>,
    ic: &'static str,
    pressed: bool,
    enabled: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover = with_alpha(theme.foreground, 0.08);
    let fg = if !enabled {
        with_alpha(theme.muted_foreground, 0.45)
    } else if pressed {
        theme.primary_deep
    } else {
        theme.foreground
    };
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .size(px(24.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(if pressed {
            theme.primary_line
        } else {
            gpui::transparent_black()
        })
        .bg(if pressed {
            theme.primary_soft
        } else {
            gpui::transparent_black()
        })
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
        .child(icon(ic, 14., fg))
}

fn separator(theme: &ThemeTokens) -> Div {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(16.))
        .mx(px(3.))
        .bg(theme.border_soft)
}

fn wide_btn(
    id: impl Into<SharedString>,
    ic: &'static str,
    label: &str,
    pressed: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover = with_alpha(theme.foreground, 0.08);
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(24.)))
        .items_center()
        .gap(px(4.))
        .px(px(6.))
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(if pressed {
            theme.primary_line
        } else {
            theme.border_soft
        })
        .bg(if pressed {
            theme.primary_soft
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(ic, 13., theme.muted_foreground))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(label.to_owned()),
        )
}

/// Build the toolbar row plus the open panel (colours, heading level, or link field).
pub(crate) fn render_note_toolbar(
    view: &ItemPaneView,
    note_key: &str,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let st = ToolbarState::from_json(&view.note_session.sel);
    let panel = view.native_panel;

    // One simple command button.
    macro_rules! cmd_btn {
        ($slug:literal, $icon:literal, $pressed:expr, $cmd:literal) => {
            tool_btn(
                format!("ip-nt-{}-{}", $slug, note_key),
                $icon,
                $pressed,
                true,
                theme,
            )
            .on_click(cx.listener(|this, _ev, window, cx| {
                this.native_command($cmd, json!({}), window, cx);
            }))
        };
    }

    let undo = tool_btn(format!("ip-nt-undo-{note_key}"), "undo", false, st.can_undo, theme)
        .when(st.can_undo, |b| {
            b.on_click(cx.listener(|this, _ev, window, cx| {
                this.native_command("undo", json!({}), window, cx);
            }))
        });
    let redo = tool_btn(format!("ip-nt-redo-{note_key}"), "redo", false, st.can_redo, theme)
        .when(st.can_redo, |b| {
            b.on_click(cx.listener(|this, _ev, window, cx| {
                this.native_command("redo", json!({}), window, cx);
            }))
        });

    let toggle_panel = |p: NotePanel| {
        cx.listener(move |this, _ev, window, cx| {
            this.toggle_native_panel(p, window, cx);
        })
    };

    let has_link = st.link.is_some();
    let heading_btn = wide_btn(
        format!("ip-nt-heading-{note_key}"),
        "heading",
        st.block_label().as_ref(),
        panel == NotePanel::Heading || st.block.starts_with("heading") || matches!(st.block.as_str(), "code" | "math"),
        theme,
    )
    .on_click(toggle_panel(NotePanel::Heading));

    let hl_btn = tool_btn(
        format!("ip-nt-hl-{note_key}"),
        "highlighter",
        panel == NotePanel::Highlight || st.bg_color.is_some(),
        true,
        theme,
    )
    .on_click(toggle_panel(NotePanel::Highlight));
    let tc_btn = tool_btn(
        format!("ip-nt-tc-{note_key}"),
        "palette",
        panel == NotePanel::Text || st.text_color.is_some(),
        true,
        theme,
    )
    .on_click(toggle_panel(NotePanel::Text));
    let link_btn = tool_btn(
        format!("ip-nt-link-{note_key}"),
        "link",
        panel == NotePanel::Link || has_link,
        true,
        theme,
    )
    .on_click(toggle_panel(NotePanel::Link));

    let row = div()
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .gap(px(2.))
        .px(px(8.))
        .py(px(4.))
        .child(undo)
        .child(redo)
        .child(separator(theme))
        .child(heading_btn)
        .child(separator(theme))
        .child(cmd_btn!("bold", "bold", st.bold, "toggleBold"))
        .child(cmd_btn!("italic", "italic", st.italic, "toggleItalic"))
        .child(cmd_btn!("underline", "underline", st.underline, "toggleUnderline"))
        .child(cmd_btn!("strike", "strikethrough", st.strike, "toggleStrike"))
        .child(cmd_btn!("code", "code", st.code, "toggleCode"))
        .child(cmd_btn!("sub", "subscript", st.sub, "toggleSub"))
        .child(cmd_btn!("sup", "superscript", st.sup, "toggleSup"))
        .child(separator(theme))
        .child(tc_btn)
        .child(hl_btn)
        .child(link_btn)
        .child(separator(theme))
        .child(cmd_btn!("ul", "list", st.block == "bullet", "toggleBulletList"))
        .child(cmd_btn!("ol", "list-ordered", st.block == "ordered", "toggleOrderedList"))
        .child(cmd_btn!("quote", "quote", st.block == "quote", "toggleQuote"))
        .child(
            wide_btn(
                format!("ip-nt-inline-math-{note_key}"),
                "code",
                zn_ui_theme::tr(zn_i18n::MsgId::NoteBtnInlineMath).as_ref(),
                false,
                theme,
            )
                .on_click(cx.listener(|this, _ev, window, cx| {
                    this.native_command("insertMath", json!({ "display": false }), window, cx);
                })),
        )
        .child(
            wide_btn(
                format!("ip-nt-table-{note_key}"),
                "table",
                zn_ui_theme::tr(zn_i18n::MsgId::ChatWidgetTabTable).as_ref(),
                false,
                theme,
            )
                .on_click(cx.listener(|this, _ev, window, cx| {
                    this.native_command("insertTable", json!({ "rows": 2, "cols": 2 }), window, cx);
                })),
        )
        .child(
            wide_btn(
                format!("ip-nt-rule-{note_key}"),
                "minus",
                zn_ui_theme::tr(zn_i18n::MsgId::NoteBtnRule).as_ref(),
                false,
                theme,
            )
                .on_click(cx.listener(|this, _ev, window, cx| {
                    this.native_command("insertHorizontalRule", json!({}), window, cx);
                })),
        )
        .child(separator(theme))
        .child(
            tool_btn(format!("ip-nt-clear-{note_key}"), "eraser", false, true, theme)
                .on_click(cx.listener(|this, _ev, window, cx| {
                    this.native_command("clearFormatting", json!({}), window, cx);
                })),
        );

    let mut wrap = div()
        .flex()
        .flex_col()
        .w_full()
        .bg(theme.card)
        .border_b_1()
        .border_color(theme.border_soft)
        .child(row);

    match panel {
        NotePanel::None => {}
        NotePanel::Highlight | NotePanel::Text => {
            let is_hl = panel == NotePanel::Highlight;
            let (palette, current, cmd, label) = if is_hl {
                (
                    HIGHLIGHT_PALETTE,
                    &st.bg_color,
                    "setBgColor",
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteHighlight),
                )
            } else {
                (
                    TEXT_PALETTE,
                    &st.text_color,
                    "setTextColor",
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteTextColorLabel),
                )
            };
            let mut strip = panel_row(theme).child(panel_label(label.as_ref(), theme));
            for &(name_id, hex) in palette {
                let name = zn_ui_theme::tr(name_id);
                let swatch = parse_hex_color(&hex[..7.min(hex.len())]).unwrap_or(theme.primary);
                let active = current.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(hex));
                strip = strip.child(
                    div()
                        .id(SharedString::from(format!(
                            "ip-nt-sw-{}-{name}-{note_key}",
                            if is_hl { "hl" } else { "tc" }
                        )))
                        .flex_none()
                        .size(px(18.))
                        .rounded_full()
                        .border_1()
                        .border_color(if active {
                            theme.primary_deep
                        } else {
                            with_alpha(theme.foreground, 0.25)
                        })
                        .bg(swatch)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _ev, window, cx| {
                            this.native_command(cmd, json!({ "color": hex }), window, cx);
                            this.native_panel = NotePanel::None;
                            cx.notify();
                        })),
                );
            }
            strip = strip.child(
                wide_btn(
                    format!("ip-nt-sw-clear-{note_key}"),
                    "x",
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteNoColor).as_ref(),
                    false,
                    theme,
                )
                .on_click(cx.listener(move |this, _ev, window, cx| {
                    this.native_command(cmd, json!({ "color": null }), window, cx);
                    this.native_panel = NotePanel::None;
                    cx.notify();
                })),
            );
            wrap = wrap.child(strip);
        }
        NotePanel::Heading => {
            let mut strip = panel_row(theme)
                .child(panel_label(zn_ui_theme::tr(zn_i18n::MsgId::NoteStyleTextStyle).as_ref(), theme));
            for &(label_id, ty) in BLOCK_CHOICES {
                strip = strip.child(
                    wide_btn(
                        format!("ip-nt-block-{ty}-{note_key}"),
                        if ty == "paragraph" { "type" } else { "heading" },
                        zn_ui_theme::tr(label_id).as_ref(),
                        st.block == ty,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, window, cx| {
                        this.native_command("setBlock", json!({ "type": ty }), window, cx);
                        this.native_panel = NotePanel::None;
                        cx.notify();
                    })),
                );
            }
            wrap = wrap.child(strip);
        }
        NotePanel::Link => {
            let mut strip = panel_row(theme)
                .child(panel_label(zn_ui_theme::tr(zn_i18n::MsgId::NoteLink).as_ref(), theme))
                .child(
                div()
                    .flex_1()
                    .min_w(px(160.))
                    .rounded(px(theme.radius_sm))
                    .border_1()
                    .border_color(theme.ring)
                    .bg(theme.background)
                    .px(px(6.))
                    .py(px(2.))
                    .child(view.link_input.clone()),
            );
            strip = strip.child(
                wide_btn(
                    format!("ip-nt-link-apply-{note_key}"),
                    "check",
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonApply).as_ref(),
                    false,
                    theme,
                )
                    .on_click(cx.listener(|this, _ev, window, cx| {
                        this.apply_native_link(window, cx);
                    })),
            );
            if has_link {
                strip = strip.child(
                    wide_btn(
                        format!("ip-nt-link-remove-{note_key}"),
                        "x",
                        zn_ui_theme::tr(zn_i18n::MsgId::NoteBtnRemoveLink).as_ref(),
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|this, _ev, window, cx| {
                        this.native_command("setLink", json!({ "href": null }), window, cx);
                        this.native_panel = NotePanel::None;
                        cx.notify();
                    })),
                );
            }
            wrap = wrap.child(strip);
        }
    }
    wrap
}

fn panel_row(theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .gap(px(6.))
        .px(px(10.))
        .pb(px(6.))
        .pt(px(2.))
        .text_color(theme.foreground)
}

fn panel_label(text: &str, theme: &ThemeTokens) -> Div {
    div()
        .flex_none()
        .text_size(px(10.5 * theme.scale))
        .text_color(theme.muted_foreground)
        .child(text.to_owned())
}

/// Make a typed link usable: add `https://` when no scheme was typed. Empty input gives `None`.
pub(crate) fn normalize_link_target(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("zinc://")
        || lower.starts_with("zotero://")
        || lower.starts_with('#')
    {
        Some(t.to_owned())
    } else {
        Some(format!("https://{t}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_state_reads_selection_json() {
        let v = json!({
            "marks": {"bold": true, "italic": false, "underline": false, "strike": true,
                      "code": false, "script": "sup", "textColor": "#ff6666",
                      "bgColor": null, "link": "https://example.org"},
            "block": "heading2", "inTable": false, "canUndo": true, "canRedo": false,
            "collapsed": false
        });
        let st = ToolbarState::from_json(&v);
        assert!(st.bold && st.strike && st.sup && !st.sub && !st.italic);
        assert_eq!(st.text_color.as_deref(), Some("#ff6666"));
        assert_eq!(st.bg_color, None);
        assert_eq!(st.link.as_deref(), Some("https://example.org"));
        assert_eq!(st.block_label(), "Heading 2");
        assert!(st.can_undo && !st.can_redo);
        assert_eq!(ToolbarState::from_json(&json!({})).block_label(), "Text style");
    }

    #[test]
    fn link_target_normalising() {
        assert_eq!(normalize_link_target("  "), None);
        assert_eq!(
            normalize_link_target("example.org/a").as_deref(),
            Some("https://example.org/a")
        );
        assert_eq!(
            normalize_link_target("mailto:a@b.c").as_deref(),
            Some("mailto:a@b.c")
        );
        let item = "zinc://select/library/items/ABCD1234";
        assert_eq!(normalize_link_target(item).as_deref(), Some(item));
    }

    #[test]
    fn citation_uri_gives_item_key() {
        let c = json!({"citationItems": [{"uris": ["http://zotero.org/users/local/AbCd1234/items/ZXCV5678"],
                                           "locator": "4"}]});
        assert_eq!(cited_item_key(&c).as_deref(), Some("ZXCV5678"));
        assert_eq!(cited_item_key(&json!({"citationItems": [{"locator": "4"}]})), None);
    }

    #[test]
    fn palettes_follow_zotero_alpha_convention() {
        assert!(HIGHLIGHT_PALETTE.iter().all(|(_, h)| h.len() == 9));
        assert!(TEXT_PALETTE.iter().all(|(_, h)| h.len() == 7));
    }
}

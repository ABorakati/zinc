//! Renders declarative plugin dialog trees (`ActiveDialog::PluginDialog`) parsed as [`MiniJson`].

use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, px, relative,
};
use zn_ui_state::{MenuAction, ToastKind};
use zn_ui_theme::{
    ButtonVariant, ThemeTokens, WhenExt, button, icon, toggle_switch, with_alpha,
};

use super::{
    MiniJson, OverlayHostView, mj_color_str, mj_event_handler, mj_icon_name, mj_is_safe_http_url,
    mj_prop, mj_resolve_color, mj_space_px, mj_text, mj_tone_colors, mj_tone_icon,
    open_browser_url,
};

impl OverlayHostView {
    pub(super) fn render_plugin_dialog_node(
        &self,
        val: &MiniJson,
        plugin_id: &str,
        id_counter: &mut usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let nid = *id_counter;
        *id_counter += 1;

        if val.get("hidden").and_then(MiniJson::as_bool) == Some(true) {
            return div().into_any_element();
        }

        let ty = val
            .get("type")
            .and_then(MiniJson::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();

        match ty.as_str() {
            "stack" | "box" | "row" | "column" | "vstack" | "hstack" | "card" | "group"
            | "toolbar" | "form" | "scroll" | "grid" | "split" | "deck" => {
                self.render_plugin_node_container(val, &ty, plugin_id, id_counter, theme, cx)
            }
            "text" | "rich-text" => render_plugin_node_text(val, theme),
            "badge" => render_plugin_node_badge(val, theme),
            "kv" | "key-value" | "keyvalue" | "stat" => render_plugin_node_kv(val, theme),
            "divider" | "separator" | "hr" => div()
                .my(px(4.))
                .h(px(1.))
                .w_full()
                .bg(theme.border_soft)
                .into_any_element(),
            "callout" | "alert" | "banner" => {
                self.render_plugin_node_callout(val, plugin_id, id_counter, theme, cx)
            }
            "progress" => render_plugin_node_progress(val, theme),
            "button" => self.render_plugin_node_button(val, nid, plugin_id, theme, cx),
            "toggle" | "switch" | "checkbox" => {
                self.render_plugin_node_toggle(val, nid, plugin_id, theme, cx)
            }
            "select" | "radio-group" | "segmented" => {
                self.render_plugin_node_select(val, nid, plugin_id, theme, cx)
            }
            "tabs" => self.render_plugin_node_tabs(val, nid, plugin_id, id_counter, theme, cx),
            "table" => render_plugin_node_table(val, theme),
            "code" | "code-block" => self.render_plugin_node_code(val, nid, theme, cx),
            "canvas" => render_plugin_node_canvas(val, theme),
            "embed" | "web-view" | "webview" => self.render_plugin_node_embed(val, nid, theme, cx),
            "slider" => self.render_plugin_node_slider(val, nid, theme, cx),
            "accordion" | "disclosure" | "section" | "collapsible" => {
                self.render_plugin_node_accordion(val, nid, plugin_id, id_counter, theme, cx)
            }
            "empty-state" | "empty_state" | "emptystate" | "empty" => {
                render_plugin_node_empty_state(val, theme)
            }
            "link" => self.render_plugin_node_link(val, nid, theme, cx),
            "icon" => render_plugin_node_icon(val, theme),
            _ => div().into_any_element(),
        }
    }

    fn render_plugin_node_container(
        &self,
        val: &MiniJson,
        ty: &str,
        plugin_id: &str,
        id_counter: &mut usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let raw_dir = mj_prop(val, "direction")
            .or_else(|| mj_prop(val, "orientation"))
            .and_then(MiniJson::as_str)
            .or_else(|| {
                val.get("style")
                    .and_then(|s| s.get("direction"))
                    .and_then(MiniJson::as_str)
            });
        let is_row = match raw_dir.map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("row" | "horizontal" | "row-reverse") => true,
            Some("column" | "col" | "vertical" | "column-reverse") => false,
            _ => matches!(ty, "row" | "hstack" | "toolbar"),
        };
        let gap = mj_prop(val, "gap")
            .or_else(|| val.get("style").and_then(|s| s.get("gap")))
            .and_then(mj_space_px)
            .unwrap_or(8.0);
        let wrap = mj_prop(val, "wrap")
            .and_then(MiniJson::as_bool)
            .unwrap_or(is_row);

        let mut el = div().flex().gap(px(gap));
        el = if is_row {
            el.flex_row().items_center().when(wrap, |d| d.flex_wrap())
        } else {
            el.flex_col().w_full()
        };
        if let Some(caption) = mj_prop(val, "caption").and_then(mj_text) {
            if !caption.trim().is_empty() {
                el = el.child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(caption),
                );
            }
        }
        if let Some(children) = mj_prop(val, "children").and_then(MiniJson::as_array) {
            for child in children {
                el = el.child(self.render_plugin_dialog_node(
                    child, plugin_id, id_counter, theme, cx,
                ));
            }
        }
        el.into_any_element()
    }

    fn render_plugin_node_callout(
        &self,
        val: &MiniJson,
        plugin_id: &str,
        id_counter: &mut usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tone = mj_prop(val, "tone")
            .or_else(|| mj_prop(val, "variant"))
            .and_then(MiniJson::as_str);
        let (bg, border, fg) = mj_tone_colors(tone, theme);
        let lead_icon = mj_prop(val, "icon")
            .and_then(mj_icon_name)
            .unwrap_or_else(|| mj_tone_icon(tone).to_owned());
        let title = mj_prop(val, "title").and_then(mj_text);
        let msg = mj_prop(val, "message")
            .or_else(|| mj_prop(val, "text"))
            .or_else(|| mj_prop(val, "body"))
            .and_then(mj_text)
            .unwrap_or_default();

        let mut body = div().flex().flex_col().flex_1().min_w_0().gap(px(3.));
        if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
            body = body.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg)
                    .child(t),
            );
        }
        if !msg.trim().is_empty() {
            body = body.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .line_height(px(16.5 * theme.scale))
                    .text_color(theme.foreground)
                    .child(msg),
            );
        }
        if let Some(children) = mj_prop(val, "children").and_then(MiniJson::as_array) {
            for child in children {
                body = body.child(self.render_plugin_dialog_node(
                    child, plugin_id, id_counter, theme, cx,
                ));
            }
        }
        div()
            .flex()
            .flex_row()
            .w_full()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(border)
            .bg(with_alpha(bg, 0.72))
            .overflow_hidden()
            .child(div().w(px(3.)).flex_none().bg(fg))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .flex_1()
                    .min_w_0()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(8.))
                    .child(div().pt(px(1.)).child(icon(&lead_icon, 14., fg)))
                    .child(body),
            )
            .into_any_element()
    }

    fn render_plugin_node_button(
        &self,
        val: &MiniJson,
        nid: usize,
        plugin_id: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = mj_prop(val, "label")
            .or_else(|| mj_prop(val, "text"))
            .and_then(mj_text)
            .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgRun).to_string());
        let action_id = mj_event_handler(val, &["press", "click", "activate"])
            .unwrap_or_else(|| label.to_ascii_lowercase());
        let disabled = mj_prop(val, "disabled")
            .and_then(MiniJson::as_bool)
            .unwrap_or(false);
        let variant = match mj_prop(val, "look")
            .or_else(|| mj_prop(val, "variant"))
            .and_then(MiniJson::as_str)
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            Some("primary") => ButtonVariant::Primary,
            Some("ghost" | "link") => ButtonVariant::Ghost,
            Some("destructive" | "danger") => ButtonVariant::Danger,
            _ => ButtonVariant::Outline,
        };
        let ic = mj_prop(val, "icon").and_then(mj_icon_name);
        let mut btn = button(
            SharedString::from(format!("pdlg-btn-{nid}")),
            label,
            ic.as_deref(),
            variant,
            28.,
            theme,
        );
        if disabled {
            btn = btn.opacity(0.45);
        } else {
            let pid = plugin_id.to_owned();
            btn = btn.on_click(cx.listener(move |this, _, _, cx| {
                let p = pid.clone();
                let a = action_id.clone();
                this.state.update(cx, |st, cx| {
                    st.run_menu_action(
                        MenuAction::RunPluginAction {
                            plugin_id: p,
                            action_id: a,
                        },
                        cx,
                    );
                });
            }));
        }
        btn.into_any_element()
    }

    fn render_plugin_node_toggle(
        &self,
        val: &MiniJson,
        nid: usize,
        plugin_id: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = mj_prop(val, "label")
            .or_else(|| mj_prop(val, "text"))
            .and_then(mj_text)
            .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgOption).to_string());
        let initial = mj_prop(val, "checked")
            .or_else(|| mj_prop(val, "on"))
            .or_else(|| mj_prop(val, "value"))
            .and_then(MiniJson::as_bool)
            .unwrap_or(false);
        let action_id = mj_event_handler(val, &["toggle", "change", "press"])
            .unwrap_or_else(|| format!("toggle:{nid}"));
        let disabled = mj_prop(val, "disabled")
            .and_then(MiniJson::as_bool)
            .unwrap_or(false);
        let skey = format!("tog:{nid}:{action_id}");
        let checked = self
            .plugin_dialog_toggles
            .get(&skey)
            .copied()
            .unwrap_or(initial);
        let next_checked = !checked;

        let mut sw = toggle_switch(
            SharedString::from(format!("pdlg-tog-{nid}")),
            checked,
            theme,
        );
        if !disabled {
            let pid = plugin_id.to_owned();
            let aid = action_id.clone();
            sw = sw.on_click(cx.listener(move |this, _, _, cx| {
                this.plugin_dialog_toggles.insert(skey.clone(), next_checked);
                let p = pid.clone();
                let a = aid.clone();
                this.state.update(cx, |st, cx| {
                    st.run_menu_action(
                        MenuAction::RunPluginAction {
                            plugin_id: p,
                            action_id: a,
                        },
                        cx,
                    );
                });
                cx.notify();
            }));
        }
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .w_full()
            .py(px(2.))
            .when(disabled, |d| d.opacity(0.5))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .child(label),
            )
            .child(sw)
            .into_any_element()
    }

    fn render_plugin_node_select(
        &self,
        val: &MiniJson,
        nid: usize,
        plugin_id: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = mj_prop(val, "label").and_then(mj_text);
        let action_id = mj_event_handler(val, &["change", "select", "press"])
            .unwrap_or_else(|| format!("select:{nid}"));
        let disabled = mj_prop(val, "disabled")
            .and_then(MiniJson::as_bool)
            .unwrap_or(false);
        let skey = format!("sel:{nid}:{action_id}");
        let mut opts: Vec<(String, String)> = Vec::new();
        if let Some(arr) = mj_prop(val, "options")
            .or_else(|| mj_prop(val, "choices"))
            .and_then(MiniJson::as_array)
        {
            for item in arr {
                if let Some(s) = item.as_str() {
                    opts.push((s.to_owned(), s.to_owned()));
                } else if item.is_object() {
                    let v = item
                        .get("value")
                        .or_else(|| item.get("id"))
                        .and_then(mj_text);
                    let l = item
                        .get("label")
                        .or_else(|| item.get("text"))
                        .and_then(mj_text);
                    if let Some(v_str) = v.or_else(|| l.clone()) {
                        opts.push((v_str.clone(), l.unwrap_or(v_str)));
                    }
                }
            }
        }
        let active = self
            .plugin_dialog_selects
            .get(&skey)
            .cloned()
            .or_else(|| {
                mj_prop(val, "value")
                    .or_else(|| mj_prop(val, "selected"))
                    .and_then(mj_text)
            })
            .or_else(|| opts.first().map(|(v, _)| v.clone()));

        let mut wrap = div().flex().flex_col().w_full().gap(px(5.));
        if let Some(l) = label.filter(|s| !s.trim().is_empty()) {
            wrap = wrap.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .child(l),
            );
        }
        let mut pills = div().flex().flex_row().flex_wrap().gap(px(5.)).w_full();
        let hover_bg = theme.accent;
        for (oidx, (oval, olabel)) in opts.into_iter().enumerate() {
            let selected = active.as_deref() == Some(oval.as_str());
            let (bg, border, fg) = if selected {
                (theme.primary_tint, theme.primary_line, theme.primary_deep)
            } else {
                (theme.card, theme.border, theme.foreground)
            };
            let mut pill = div()
                .id(SharedString::from(format!("pdlg-sel-{nid}-{oidx}")))
                .flex()
                .flex_none()
                .h(px(crate::grow(theme.scale, 25.)))
                .items_center()
                .rounded_full()
                .border_1()
                .border_color(border)
                .bg(bg)
                .px(px(10.))
                .when(disabled, |d| d.opacity(0.45))
                .when(!disabled && !selected, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                })
                .when(!disabled && selected, |d| d.cursor_pointer())
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(fg)
                        .child(olabel),
                );
            if !disabled {
                let k = skey.clone();
                let chosen = oval.clone();
                let pid = plugin_id.to_owned();
                let aid = action_id.clone();
                pill = pill.on_click(cx.listener(move |this, _, _, cx| {
                    this.plugin_dialog_selects.insert(k.clone(), chosen.clone());
                    let p = pid.clone();
                    let a = aid.clone();
                    this.state.update(cx, |st, cx| {
                        st.run_menu_action(
                            MenuAction::RunPluginAction {
                                plugin_id: p,
                                action_id: a,
                            },
                            cx,
                        );
                    });
                    cx.notify();
                }));
            }
            pills = pills.child(pill);
        }
        wrap.child(pills).into_any_element()
    }

    fn render_plugin_node_tabs(
        &self,
        val: &MiniJson,
        nid: usize,
        plugin_id: &str,
        id_counter: &mut usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let raw_tabs = mj_prop(val, "tabs")
            .or_else(|| mj_prop(val, "items"))
            .and_then(MiniJson::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if raw_tabs.is_empty() {
            return div().into_any_element();
        }
        let child_panels = mj_prop(val, "children")
            .and_then(MiniJson::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let tab_keys: Vec<(String, String)> = raw_tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let k = t
                    .get("key")
                    .or_else(|| t.get("id"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| format!("tab-{i}"));
                let l = t
                    .get("label")
                    .or_else(|| t.get("title"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| k.clone());
                (k, l)
            })
            .collect();
        let skey = format!("tabs:{nid}");
        let active_key = self
            .plugin_dialog_tabs
            .get(&skey)
            .cloned()
            .filter(|k| tab_keys.iter().any(|(tk, _)| tk == k))
            .or_else(|| {
                mj_prop(val, "selected")
                    .or_else(|| mj_prop(val, "active"))
                    .and_then(mj_text)
                    .filter(|k| tab_keys.iter().any(|(tk, _)| tk == k))
            })
            .unwrap_or_else(|| tab_keys[0].0.clone());

        let mut strip = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(3.))
            .w_full()
            .rounded(px(theme.radius_md))
            .bg(theme.muted)
            .p(px(3.));
        let hover_bg = with_alpha(theme.background, 0.7);
        for (tidx, (tkey, tlabel)) in tab_keys.iter().enumerate() {
            let is_active = *tkey == active_key;
            let k = skey.clone();
            let next = tkey.clone();
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("pdlg-tab-{nid}-{tidx}")))
                    .flex()
                    .flex_none()
                    .h(px(crate::grow(theme.scale, 24.)))
                    .items_center()
                    .rounded(px(theme.radius_sm))
                    .px(px(9.))
                    .cursor_pointer()
                    .when(is_active, |d| {
                        d.bg(theme.background)
                            .border_1()
                            .border_color(theme.border_soft)
                    })
                    .when(!is_active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.plugin_dialog_tabs.insert(k.clone(), next.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .child(tlabel.clone()),
                    ),
            );
        }

        let active_idx = tab_keys
            .iter()
            .position(|(k, _)| *k == active_key)
            .unwrap_or(0);
        let panel_node = raw_tabs
            .get(active_idx)
            .and_then(|t| t.get("content").or_else(|| t.get("body")))
            .or_else(|| child_panels.get(active_idx));

        let mut out = div().flex().flex_col().w_full().gap(px(8.)).child(strip);
        if let Some(pnode) = panel_node {
            let body = if pnode.is_object() {
                self.render_plugin_dialog_node(pnode, plugin_id, id_counter, theme, cx)
            } else {
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .child(mj_text(pnode).unwrap_or_default())
                    .into_any_element()
            };
            out = out.child(
                div()
                    .w_full()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
                    .p(px(9.))
                    .child(body),
            );
        }
        out.into_any_element()
    }

    fn render_plugin_node_code(
        &self,
        val: &MiniJson,
        nid: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source = mj_prop(val, "source")
            .or_else(|| mj_prop(val, "code"))
            .or_else(|| mj_prop(val, "text"))
            .and_then(mj_text)
            .unwrap_or_default();
        let lang = mj_prop(val, "language")
            .or_else(|| mj_prop(val, "lang"))
            .and_then(MiniJson::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::PluginViewCode).to_string());
        let hover_bg = with_alpha(theme.foreground, 0.08);
        let src_copy = source.clone();

        let mut body = div().flex().flex_col().w_full().px(px(9.)).py(px(7.)).gap(px(1.));
        for line in source.lines() {
            body = body.child(
                div()
                    .font_family(theme.font_mono.clone())
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.foreground)
                    .child(if line.is_empty() {
                        " ".to_owned()
                    } else {
                        line.to_owned()
                    }),
            );
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.muted)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .bg(with_alpha(theme.background, 0.6))
                    .px(px(8.))
                    .py(px(4.))
                    .child(
                        div()
                            .text_size(px(10. * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.muted_foreground)
                            .child(lang),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pdlg-code-copy-{nid}")))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(theme.radius_sm))
                            .px(px(6.))
                            .py(px(2.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(src_copy.clone()));
                            }))
                            .child(icon("copy", 10.5, theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonCopy)),
                            ),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn render_plugin_node_embed(
        &self,
        val: &MiniJson,
        nid: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let url = mj_prop(val, "url")
            .or_else(|| mj_prop(val, "src"))
            .and_then(MiniJson::as_str)
            .or_else(|| {
                mj_prop(val, "source").and_then(|s| {
                    s.as_str().or_else(|| s.get("url").and_then(MiniJson::as_str))
                })
            })
            .map(str::to_owned);
        let title = mj_prop(val, "title")
            .or_else(|| mj_prop(val, "label"))
            .and_then(mj_text)
            .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgEmbeddedView).to_string());
        let summary = mj_prop(val, "summary")
            .or_else(|| mj_prop(val, "description"))
            .and_then(mj_text);
        let safe_url = url
            .as_deref()
            .filter(|u| mj_is_safe_http_url(u))
            .map(str::to_owned);

        let mut card = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(5.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.card)
            .p(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon("globe", 13.5, theme.primary_deep))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(title),
                    ),
            );
        if let Some(ref u) = url {
            card = card.child(
                div()
                    .font_family(theme.font_mono.clone())
                    .text_size(px(10.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(u.clone()),
            );
        }
        if let Some(s) = summary {
            card = card.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.secondary_foreground)
                    .child(s),
            );
        }
        if let Some(href) = safe_url {
            card = card.child(
                div().flex().flex_wrap().justify_end().child(
                    button(
                        SharedString::from(format!("pdlg-embed-open-{nid}")),
                        zn_ui_theme::tr(zn_i18n::MsgId::PluginViewOpenInTab),
                        Some("external-link"),
                        ButtonVariant::Primary,
                        26.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Err(err) = open_browser_url(&href, cx) {
                            this.state.update(cx, |st, cx| {
                                st.toast(
                                    zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgOpenPageErr),
                                    Some(err),
                                    ToastKind::Error,
                                    cx,
                                );
                            });
                        }
                    })),
                ),
            );
        }
        card.into_any_element()
    }

    fn render_plugin_node_slider(
        &self,
        val: &MiniJson,
        nid: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = mj_prop(val, "label")
            .and_then(mj_text)
            .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::PluginViewValue).to_string());
        let min = mj_prop(val, "min").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
        let max = mj_prop(val, "max")
            .and_then(MiniJson::as_f64)
            .map(|m| m as f32)
            .filter(|m| *m > min)
            .unwrap_or(min + 100.0);
        let initial = mj_prop(val, "value")
            .and_then(MiniJson::as_f64)
            .map(|v| (v as f32).clamp(min, max))
            .unwrap_or(min);
        let step = mj_prop(val, "step")
            .and_then(MiniJson::as_f64)
            .map(|s| (s as f32).max(0.1))
            .unwrap_or(((max - min) / 10.0).max(0.5));
        let skey = format!("sld:{nid}");
        let current = self
            .plugin_dialog_sliders
            .get(&skey)
            .copied()
            .unwrap_or(initial)
            .clamp(min, max);
        let frac = ((current - min) / (max - min)).clamp(0.0, 1.0);
        let dec_v = (current - step).clamp(min, max);
        let inc_v = (current + step).clamp(min, max);
        let k1 = skey.clone();
        let k2 = skey;

        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(11.5 * theme.scale))
                    .child(label)
                    .child(format!("{current:.0}")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button(
                            SharedString::from(format!("pdlg-sld-dec-{nid}")),
                            "−",
                            None,
                            ButtonVariant::Outline,
                            22.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.plugin_dialog_sliders.insert(k1.clone(), dec_v);
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(6.))
                            .rounded_full()
                            .bg(theme.muted)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .rounded_full()
                                    .bg(theme.primary),
                            ),
                    )
                    .child(
                        button(
                            SharedString::from(format!("pdlg-sld-inc-{nid}")),
                            "+",
                            None,
                            ButtonVariant::Outline,
                            22.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.plugin_dialog_sliders.insert(k2.clone(), inc_v);
                            cx.notify();
                        })),
                    ),
            )
            .into_any_element()
    }

    fn render_plugin_node_accordion(
        &self,
        val: &MiniJson,
        nid: usize,
        plugin_id: &str,
        id_counter: &mut usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = mj_prop(val, "title")
            .or_else(|| mj_prop(val, "label"))
            .and_then(mj_text)
            .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneTabDetails).to_string());
        let default_open = mj_prop(val, "open")
            .or_else(|| mj_prop(val, "expanded"))
            .and_then(MiniJson::as_bool)
            .unwrap_or(false);
        let skey = format!("acc:{nid}:{title}");
        let is_open = self
            .plugin_dialog_accordions
            .get(&skey)
            .copied()
            .unwrap_or(default_open);
        let next_open = !is_open;
        let hover_bg = with_alpha(theme.foreground, 0.04);
        let glass = theme.glass;

        let mut card = div()
            .flex()
            .flex_col()
            .w_full()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.card)
            .overflow_hidden()
            .child(
                div()
                    .id(SharedString::from(format!("pdlg-acc-{nid}")))
                    .relative()
                    .flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .px(px(9.))
                    .py(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| {
                        s.bg(glass.accordion_pressed_fill(hover_bg))
                            .shadow(glass.accordion_pressed_shadows())
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.plugin_dialog_accordions
                            .insert(skey.clone(), next_open);
                        cx.notify();
                    }))
                    .child(icon(
                        if is_open {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        12.,
                        theme.muted_foreground,
                    ))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(title),
                    ),
            );
        if is_open {
            let mut body = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .border_t_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(9.))
                .py(px(8.));
            if let Some(children) = mj_prop(val, "children").and_then(MiniJson::as_array) {
                for child in children {
                    body = body.child(self.render_plugin_dialog_node(
                        child, plugin_id, id_counter, theme, cx,
                    ));
                }
            } else if let Some(b) = mj_prop(val, "body").or_else(|| mj_prop(val, "content")) {
                if b.is_object() {
                    body = body.child(self.render_plugin_dialog_node(
                        b, plugin_id, id_counter, theme, cx,
                    ));
                } else if let Some(t) = mj_text(b) {
                    body = body.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.foreground)
                            .child(t),
                    );
                }
            }
            card = card.child(body);
        }
        card.into_any_element()
    }

    fn render_plugin_node_link(
        &self,
        val: &MiniJson,
        nid: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let url = mj_prop(val, "url")
            .or_else(|| mj_prop(val, "href"))
            .and_then(MiniJson::as_str)
            .or_else(|| {
                mj_prop(val, "target")
                    .and_then(|t| t.get("url"))
                    .and_then(MiniJson::as_str)
            })
            .map(str::to_owned);
        let label = mj_prop(val, "label")
            .or_else(|| mj_prop(val, "text"))
            .and_then(mj_text)
            .or_else(|| url.clone())
            .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgOpenLink).to_string());
        let fg = theme.primary;
        let hover_fg = theme.primary_deep;
        div()
            .id(SharedString::from(format!("pdlg-lnk-{nid}")))
            .flex()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .text_size(px(12. * theme.scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .hover(move |s| s.text_color(hover_fg))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(ref href) = url {
                    if mj_is_safe_http_url(href) {
                        let _ = open_browser_url(href, cx);
                    } else {
                        this.state.update(cx, |st, cx| {
                            st.toast(
                                zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgBlockedUnsafe),
                                Some(zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgOnlyHttp).to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                }
            }))
            .child(icon("external-link", 12., fg))
            .child(div().underline().child(label))
            .into_any_element()
    }
}

fn render_plugin_node_text(val: &MiniJson, theme: &ThemeTokens) -> AnyElement {
    let content = mj_prop(val, "text")
        .or_else(|| mj_prop(val, "content"))
        .or_else(|| mj_prop(val, "source"))
        .or_else(|| mj_prop(val, "value"))
        .and_then(mj_text)
        .unwrap_or_default();
    let kind = mj_prop(val, "kind")
        .or_else(|| mj_prop(val, "variant"))
        .and_then(MiniJson::as_str)
        .map(|s| s.to_ascii_lowercase());
    let (size, default_fg, default_weight, mono) = match kind.as_deref() {
        Some("heading" | "heading1" | "heading2" | "heading3" | "title") => {
            (13.5, theme.foreground, FontWeight::SEMIBOLD, false)
        }
        Some("label") => (11.5, theme.muted_foreground, FontWeight::MEDIUM, false),
        Some("caption" | "muted" | "secondary") => {
            (12.0, theme.muted_foreground, FontWeight::NORMAL, false)
        }
        Some("mono" | "code") => (11.5, theme.foreground, FontWeight::NORMAL, true),
        _ => (12.5, theme.foreground, FontWeight::NORMAL, false),
    };
    let bold = mj_prop(val, "bold").and_then(MiniJson::as_bool).unwrap_or(false);
    let fg = mj_resolve_color(
        mj_prop(val, "color").and_then(mj_color_str).as_deref(),
        theme,
        default_fg,
    );
    let mut el = div()
        .text_size(px(size * theme.scale))
        .line_height(px((size + 5.0) * theme.scale))
        .font_weight(if bold {
            FontWeight::SEMIBOLD
        } else {
            default_weight
        })
        .text_color(fg);
    if mono {
        el = el.font_family(theme.font_mono.clone());
    }
    el.child(content).into_any_element()
}

fn render_plugin_node_badge(val: &MiniJson, theme: &ThemeTokens) -> AnyElement {
    let label = mj_prop(val, "label")
        .or_else(|| mj_prop(val, "text"))
        .and_then(mj_text)
        .unwrap_or_default();
    let (bg, border, fg) = mj_tone_colors(
        mj_prop(val, "tone")
            .or_else(|| mj_prop(val, "variant"))
            .and_then(MiniJson::as_str),
        theme,
    );
    let ic = mj_prop(val, "icon").and_then(mj_icon_name);
    let mut badge = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(8.))
        .py(px(2.));
    if let Some(name) = ic.as_deref() {
        badge = badge.child(icon(name, 11., fg));
    }
    badge
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        )
        .into_any_element()
}

fn render_plugin_node_kv(val: &MiniJson, theme: &ThemeTokens) -> AnyElement {
    let key = mj_prop(val, "key")
        .or_else(|| mj_prop(val, "label"))
        .and_then(mj_text)
        .unwrap_or_default();
    let value = mj_prop(val, "value")
        .or_else(|| mj_prop(val, "text"))
        .and_then(mj_text)
        .unwrap_or_else(|| "—".into());
    let mono = mj_prop(val, "mono").and_then(MiniJson::as_bool).unwrap_or(false);
    let mut val_el = div()
        .flex_1()
        .min_w_0()
        .text_size(px(12. * theme.scale))
        .text_color(theme.foreground);
    if mono {
        val_el = val_el.font_family(theme.font_mono.clone());
    }
    div()
        .flex()
        .items_baseline()
        .justify_between()
        .gap(px(10.))
        .w_full()
        .py(px(2.))
        .child(
            div()
                .w(px(crate::grow(theme.scale, 110.)))
                .flex_none()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(key),
        )
        .child(val_el.child(value))
        .into_any_element()
}

fn render_plugin_node_progress(val: &MiniJson, theme: &ThemeTokens) -> AnyElement {
    let max = mj_prop(val, "max").and_then(MiniJson::as_f64);
    let frac = mj_prop(val, "value").and_then(MiniJson::as_f64).map(|raw| {
        if let Some(m) = max.filter(|m| *m > 0.0) {
            (raw / m).clamp(0.0, 1.0) as f32
        } else if raw > 1.0 {
            (raw / 100.0).clamp(0.0, 1.0) as f32
        } else {
            raw.clamp(0.0, 1.0) as f32
        }
    });
    let label = mj_prop(val, "label")
        .or_else(|| mj_prop(val, "text"))
        .and_then(mj_text)
        .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::PluginViewProgress).to_string());
    let (_, _, tone_fg) = mj_tone_colors(
        mj_prop(val, "tone").and_then(MiniJson::as_str),
        theme,
    );
    let fill = if mj_prop(val, "tone").is_some() {
        tone_fg
    } else {
        theme.primary
    };
    let pct = match frac {
        Some(v) => format!("{}%", (v * 100.0).round() as u32),
        None => zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgInProgress).to_string(),
    };
    let track = match frac {
        Some(v) => div()
            .w_full()
            .h(px(6.))
            .rounded_full()
            .bg(theme.muted)
            .overflow_hidden()
            .child(div().h_full().w(relative(v)).rounded_full().bg(fill)),
        None => div()
            .w_full()
            .h(px(6.))
            .rounded_full()
            .bg(theme.muted)
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .h_full()
                    .w(relative(0.38))
                    .rounded_full()
                    .bg(with_alpha(fill, 0.55)),
            ),
    };
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_family(theme.font_mono.clone())
                        .text_color(theme.muted_foreground)
                        .child(pct),
                ),
        )
        .child(track)
        .into_any_element()
}

fn render_plugin_node_table(val: &MiniJson, theme: &ThemeTokens) -> AnyElement {
    let mut cols: Vec<(String, String)> = Vec::new();
    if let Some(arr) = mj_prop(val, "columns")
        .or_else(|| mj_prop(val, "headers"))
        .and_then(MiniJson::as_array)
    {
        for (i, c) in arr.iter().enumerate() {
            if let Some(s) = c.as_str() {
                cols.push((s.to_owned(), s.to_owned()));
            } else if c.is_object() {
                let k = c
                    .get("key")
                    .or_else(|| c.get("id"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| format!("col-{i}"));
                let l = c
                    .get("label")
                    .or_else(|| c.get("title"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| k.clone());
                cols.push((k, l));
            }
        }
    }
    let mut table = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .overflow_hidden();

    if !cols.is_empty() {
        let mut head = div()
            .flex()
            .flex_row()
            .w_full()
            .bg(theme.muted)
            .border_b_1()
            .border_color(theme.border_soft)
            .px(px(8.))
            .py(px(5.))
            .gap(px(8.));
        for (_, label) in &cols {
            head = head.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(10.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(label.clone()),
            );
        }
        table = table.child(head);
    }

    if let Some(rows) = mj_prop(val, "rows").and_then(MiniJson::as_array) {
        for (ridx, r) in rows.iter().enumerate() {
            let cells: Vec<String> = if let Some(arr) = r.as_array() {
                arr.iter().map(|c| mj_text(c).unwrap_or_default()).collect()
            } else if let Some(carr) = r.get("cells").and_then(MiniJson::as_array) {
                carr.iter()
                    .map(|c| {
                        c.get("text")
                            .or_else(|| c.get("value"))
                            .and_then(mj_text)
                            .or_else(|| mj_text(c))
                            .unwrap_or_default()
                    })
                    .collect()
            } else {
                cols.iter()
                    .map(|(k, _)| r.get(k).and_then(mj_text).unwrap_or_default())
                    .collect()
            };
            let mut row_el = div()
                .flex()
                .flex_row()
                .w_full()
                .px(px(8.))
                .py(px(5.))
                .gap(px(8.))
                .when(ridx > 0, |d| d.border_t_1().border_color(theme.border_soft))
                .when(ridx % 2 == 1, |d| d.bg(with_alpha(theme.muted, 0.45)));
            for cell in cells {
                row_el = row_el.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child(cell),
                );
            }
            table = table.child(row_el);
        }
    }
    table.into_any_element()
}

fn render_plugin_node_canvas(val: &MiniJson, theme: &ThemeTokens) -> AnyElement {
    let h = mj_prop(val, "height")
        .and_then(MiniJson::as_f64)
        .unwrap_or(110.0)
        .clamp(36.0, 280.0) as f32;
    let mut wrap = div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .p(px(8.));
    if let Some(t) = mj_prop(val, "title").and_then(mj_text) {
        wrap = wrap.child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(t),
        );
    }
    let mut items: Vec<&MiniJson> = Vec::new();
    for k in ["ops", "commands", "bars"] {
        if let Some(arr) = mj_prop(val, k).and_then(MiniJson::as_array) {
            items.extend(arr.iter());
        }
    }
    let bars: Vec<(&MiniJson, f32)> = items
        .iter()
        .filter_map(|it| {
            let op = it
                .get("op")
                .or_else(|| it.get("kind"))
                .or_else(|| it.get("type"))
                .and_then(MiniJson::as_str);
            if op == Some("bar") || (op.is_none() && it.get("value").is_some()) {
                let v = it.get("value").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                Some((*it, v))
            } else {
                None
            }
        })
        .collect();
    if !bars.is_empty() {
        let max_v = bars
            .iter()
            .map(|(it, v)| {
                it.get("max")
                    .and_then(MiniJson::as_f64)
                    .map(|m| m as f32)
                    .unwrap_or(*v)
            })
            .fold(0.0f32, f32::max)
            .max(1.0);
        for (bidx, (it, v)) in bars.iter().enumerate() {
            let lbl = it
                .get("label")
                .or_else(|| it.get("name"))
                .and_then(mj_text)
                .unwrap_or_default();
            let denom = it
                .get("max")
                .and_then(MiniJson::as_f64)
                .map(|m| m as f32)
                .unwrap_or(max_v)
                .max(1.0);
            let frac = (*v / denom).clamp(0.0, 1.0);
            let bar_col = if bidx % 2 == 0 {
                theme.primary
            } else {
                theme.success_foreground
            };
            wrap = wrap.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.foreground)
                            .child(lbl)
                            .child(format!("{:.0}", v)),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.))
                            .rounded_full()
                            .bg(theme.muted)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .rounded_full()
                                    .bg(bar_col),
                            ),
                    ),
            );
        }
    }
    let mut surface = div()
        .relative()
        .w_full()
        .h(px(h))
        .rounded(px(theme.radius_sm))
        .bg(with_alpha(theme.muted, 0.4))
        .overflow_hidden();
    let mut has_prim = false;
    for it in &items {
        let op = it
            .get("op")
            .or_else(|| it.get("kind"))
            .or_else(|| it.get("type"))
            .and_then(MiniJson::as_str);
        let col = mj_resolve_color(
            it.get("color")
                .or_else(|| it.get("fill"))
                .or_else(|| it.get("style").and_then(|s| s.get("fill")))
                .and_then(mj_color_str)
                .as_deref(),
            theme,
            theme.primary,
        );
        match op {
            Some("rect" | "box") => {
                has_prim = true;
                let x = it.get("x").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                let y = it.get("y").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                let rw = it
                    .get("width")
                    .or_else(|| it.get("w"))
                    .and_then(MiniJson::as_f64)
                    .unwrap_or(16.0) as f32;
                let rh = it
                    .get("height")
                    .or_else(|| it.get("h"))
                    .and_then(MiniJson::as_f64)
                    .unwrap_or(16.0) as f32;
                surface = surface.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(rw.max(1.0)))
                        .h(px(rh.max(1.0)))
                        .rounded(px(theme.radius_sm))
                        .bg(col),
                );
            }
            Some("circle" | "dot" | "ellipse") => {
                has_prim = true;
                let cx_p = it
                    .get("cx")
                    .or_else(|| it.get("x"))
                    .and_then(MiniJson::as_f64)
                    .unwrap_or(0.0) as f32;
                let cy_p = it
                    .get("cy")
                    .or_else(|| it.get("y"))
                    .and_then(MiniJson::as_f64)
                    .unwrap_or(0.0) as f32;
                let r = it
                    .get("r")
                    .or_else(|| it.get("rx"))
                    .and_then(MiniJson::as_f64)
                    .unwrap_or(4.0) as f32;
                surface = surface.child(
                    div()
                        .absolute()
                        .left(px(cx_p - r))
                        .top(px(cy_p - r))
                        .w(px(r * 2.0))
                        .h(px(r * 2.0))
                        .rounded_full()
                        .bg(col),
                );
            }
            Some("text") => {
                has_prim = true;
                let x = it.get("x").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                let y = it.get("y").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                let txt = it.get("text").and_then(mj_text).unwrap_or_default();
                surface = surface.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child(txt),
                );
            }
            _ => {}
        }
    }
    if has_prim {
        wrap = wrap.child(surface);
    }
    wrap.into_any_element()
}

fn render_plugin_node_empty_state(val: &MiniJson, theme: &ThemeTokens) -> AnyElement {
    let ic = mj_prop(val, "icon")
        .and_then(mj_icon_name)
        .unwrap_or_else(|| "inbox".into());
    let title = mj_prop(val, "title")
        .or_else(|| mj_prop(val, "heading"))
        .and_then(mj_text)
        .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginDlgNothingToShow).to_string());
    let sub = mj_prop(val, "subtitle")
        .or_else(|| mj_prop(val, "description"))
        .and_then(mj_text);
    let mut box_el = div()
        .flex()
        .flex_col()
        .items_center()
        .w_full()
        .gap(px(5.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(with_alpha(theme.muted, 0.55))
        .px(px(14.))
        .py(px(18.))
        .child(icon(&ic, 20., theme.muted_foreground))
        .child(
            div()
                .text_size(px(12.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title),
        );
    if let Some(s) = sub {
        box_el = box_el.child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(s),
        );
    }
    box_el.into_any_element()
}

fn render_plugin_node_icon(val: &MiniJson, theme: &ThemeTokens) -> AnyElement {
    let name = mj_prop(val, "icon")
        .and_then(mj_icon_name)
        .or_else(|| mj_prop(val, "name").and_then(mj_icon_name))
        .unwrap_or_else(|| "puzzle".into());
    let size = mj_prop(val, "size")
        .and_then(MiniJson::as_f64)
        .unwrap_or(14.0)
        .clamp(10.0, 32.0) as f32;
    let fg = mj_resolve_color(
        mj_prop(val, "color").and_then(mj_color_str).as_deref(),
        theme,
        theme.muted_foreground,
    );
    icon(&name, size, fg).into_any_element()
}

//! The menus under the message box: the assistant, the options it advertises (mode, model,
//! thinking level and so on), and the prompts of plugins.
//!
//! The assistant sends the options, so nothing here knows what one means. Its category only
//! picks an icon, and a model's name only its maker's logo. A menu is Ely's popover over its list
//! rows, whose second line holds the description; Ely's own menu takes no icons of Zinc's.

use std::cell::RefCell;
use std::rc::Rc;

use ely_core::{
    lists::ListItem,
    overlays::Popover,
    primitives::{Icon, IconName, Tooltip},
    theme::{ActiveTheme, ControlSize, IconSize, Radius, TextSize},
};
use gpui::{
    App, ElementId, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent,
    ParentElement as _, Pixels, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};

use crate::contract::{
    AgentProviderKind, ChatSidebarEvent, DynamicConfigKindView, DynamicConfigOptionView,
};
use crate::prompts::PluginPrompt;
use crate::scrollbar::{ScrollTarget, render_list_scrollbar};
use crate::security::sanitize_display_text;
use crate::sidebar::ChatSidebarView;

/// Modes of known assistants that switch off every question. Only the colour depends on this
/// list; a mode that is not in it looks neutral, which does not mean that it is safe.
const NEVER_ASKS: &[&str] = &[
    "bypassPermissions",
    "agent-full-access",
    "full-access",
    "yolo",
];

/// What the open menu shows, so that the view can take the keys back when it disappears.
pub(crate) type OpenMenu = Rc<RefCell<Option<SharedString>>>;

/// The text of the current value of `option`.
pub(crate) fn current_label(option: &DynamicConfigOptionView) -> String {
    match &option.kind {
        DynamicConfigKindView::Select {
            current_value,
            choices,
        } => {
            let label = choices
                .iter()
                .find(|c| c.value == *current_value)
                .map_or(current_value.as_str(), |c| c.label.as_str());
            sanitize_display_text(label, 80, false)
        }
        DynamicConfigKindView::Boolean { current_value } => on_off(*current_value).to_owned(),
    }
}

fn on_off(on: bool) -> String {
    zn_i18n::t(if on {
        zn_i18n::MsgId::FirstRunBadgeOn
    } else {
        zn_i18n::MsgId::CommonOff
    })
    .to_string()
}

/// Whether `option` is a mode in which the assistant no longer asks anything.
pub fn never_asks(option: &DynamicConfigOptionView) -> bool {
    option.category.as_deref() == Some("mode")
        && matches!(
            &option.kind,
            DynamicConfigKindView::Select { current_value, .. }
                if NEVER_ASKS.contains(&current_value.as_str())
        )
}

/// The logo of a known assistant; a robot for one of the user's own.
pub(crate) fn assistant_icon(kind: Option<AgentProviderKind>) -> Icon {
    Icon::from_path(match kind {
        Some(AgentProviderKind::ClaudeCode) => "icons/brand-claude-code.svg",
        Some(AgentProviderKind::Codex) => "icons/brand-codex.svg",
        Some(AgentProviderKind::Antigravity) => "icons/brand-antigravity.svg",
        Some(AgentProviderKind::OpenCode) => "icons/brand-opencode.svg",
        Some(AgentProviderKind::OhMyPi) => "icons/brand-omp.svg",
        Some(AgentProviderKind::Custom) | None => return Icon::new(IconName::Bot),
    })
}

/// The maker's logo for a model, judged from its id and name, such as `provider/model-4`.
fn model_icon(assistant: Option<AgentProviderKind>, id: &str, label: &str) -> Icon {
    // Only the model's own part: the provider's (`ollama/…`, `OpenCode / …`) is not its maker.
    let words = [id, label]
        .map(|s| s.rsplit('/').next().unwrap_or(s).to_ascii_lowercase());
    let maker = words
        .iter()
        .flat_map(|s| s.split(|c: char| !c.is_ascii_alphanumeric()))
        .find_map(|word| {
            let starts = |names: &[&str]| names.iter().any(|name| word.starts_with(name));
            Some(match word {
                "o1" | "o3" | "o4" => "openai",
                _ if starts(&["claude", "opus", "sonnet", "haiku", "fable"]) => "claude",
                _ if starts(&["gpt", "openai", "codex"]) => "openai",
                _ if starts(&["gemini"]) => "gemini",
                _ if starts(&["deepseek"]) => "deepseek",
                _ if starts(&["qwen"]) => "qwen",
                _ if starts(&["mistral", "mixtral", "codestral", "devstral"]) => "mistral",
                _ if starts(&["llama", "codellama"]) => "meta",
                _ if starts(&["grok"]) => "grok",
                _ if starts(&["kimi", "moonshot"]) => "kimi",
                _ if starts(&["glm"]) => "zhipu",
                _ if starts(&["minimax"]) => "minimax",
                _ => return None,
            })
        })
        // Claude Code runs Claude models only, also under names such as "Default".
        .or((assistant == Some(AgentProviderKind::ClaudeCode)).then_some("claude"));
    match maker {
        Some(maker) => Icon::from_path(format!("icons/brand-{maker}.svg")),
        None => Icon::new(IconName::Box),
    }
}

fn icon(category: Option<&str>) -> Icon {
    match category {
        Some("mode") => Icon::new(IconName::Shield),
        Some("model") => Icon::new(IconName::Box),
        Some("thought_level") => Icon::from_path("icons/brain.svg"),
        Some("speed") => Icon::new(IconName::Zap),
        _ => Icon::new(IconName::SlidersHorizontal),
    }
}

/// The options with a button under the message box, in the assistant's order: the first mode,
/// model and thinking level. Speed and model settings go into the model's menu.
pub(crate) fn row_menus(
    options: &[DynamicConfigOptionView],
) -> Vec<Vec<DynamicConfigOptionView>> {
    let beside_model =
        |o: &&DynamicConfigOptionView| matches!(o.category.as_deref(), Some("model_config" | "speed"));
    let has_model = options.iter().any(|o| o.category.as_deref() == Some("model"));
    let mut seen = Vec::new();
    let mut menus = Vec::new();
    for option in options {
        let group = match option.category.as_deref() {
            Some(category @ ("mode" | "thought_level" | "model")) => category,
            // Without a model there is no menu to join, so they get their own.
            Some("model_config" | "speed") if !has_model => "model_config",
            _ => continue,
        };
        if seen.contains(&group) {
            continue;
        }
        seen.push(group);
        let mut menu = Vec::new();
        if group != "model_config" {
            menu.push(option.clone());
        }
        if matches!(group, "model" | "model_config") {
            menu.extend(options.iter().filter(beside_model).cloned());
        }
        menus.push(menu);
    }
    menus
}

/// What a menu's button and rows need of the sidebar.
#[derive(Clone)]
pub(crate) struct Host {
    pub focus: FocusHandle,
    pub open: OpenMenu,
    pub view: WeakEntity<ChatSidebarView>,
}

/// A button under the message box.
pub(crate) struct Face {
    pub id: SharedString,
    /// What the tooltip and assistive technology say.
    pub name: SharedString,
    pub icon: Icon,
    /// The text beside the icon; without a width it takes what it needs.
    pub label: Option<(SharedString, Option<Pixels>)>,
    pub chevron: bool,
    pub warns: bool,
    pub disabled: bool,
}

/// A button that shows the current value of the first of `options` and opens the choices of all
/// of them.
pub(crate) struct OptionMenu {
    pub id: SharedString,
    pub options: Vec<DynamicConfigOptionView>,
    /// Which assistant they are from.
    pub assistant: Option<AgentProviderKind>,
    /// The room for the value beside the icon; without it only the icon is drawn. The tooltip
    /// always says the value.
    pub label_room: Option<Pixels>,
    pub host: Host,
}

impl OptionMenu {
    pub(crate) fn render(self, cx: &App) -> impl IntoElement + use<> {
        let Self {
            id,
            options,
            assistant,
            label_room,
            host,
        } = self;
        let first = &options[0];
        let value = current_label(first);
        let title = sanitize_display_text(&first.name, 64, false);
        let face = Face {
            id,
            name: format!("{title}: {value}").into(),
            icon: match &first.kind {
                DynamicConfigKindView::Select { current_value, .. }
                    if first.category.as_deref() == Some("model") =>
                {
                    model_icon(assistant, current_value, &value)
                }
                _ => icon(first.category.as_deref()),
            },
            warns: never_asks(first),
            label: label_room.map(|room| (SharedString::from(value), Some(room))),
            chevron: false,
            disabled: false,
        };
        let watched = Some(first.id.clone().into());
        dropdown(face, title, watched, rows(&options, assistant), host, cx)
    }
}

/// `face`, opening a menu called `title` with `rows`. When the option `watched` disappears, the
/// sidebar takes the keys back.
pub(crate) fn dropdown(
    face: Face,
    title: String,
    watched: Option<SharedString>,
    rows: Vec<Row>,
    host: Host,
    cx: &App,
) -> impl IntoElement + use<> {
    let Face {
        id,
        name,
        icon,
        label,
        chevron,
        warns,
        disabled,
    } = face;
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let height = theme.control_height(ControlSize::Sm);
    let radius = theme.radius(Radius::Md);
    let text = theme.text_size(TextSize::Sm);
    let fg = if warns { colors.warning } else { colors.fg };
    let button_id = id.clone();
    let trigger = move |toggle: Rc<dyn Fn(&mut Window, &mut App)>| {
        let selector = button_id.clone();
        let selector_of_warning = SharedString::from(format!("{button_id}-warning"));
        let button = div()
            .id(ElementId::from((ElementId::from(button_id), "button")))
            .debug_selector(move || selector.to_string())
            .role(gpui::Role::Button)
            .aria_label(name.clone())
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .min_w(height)
            .h(height)
            .px(px(5.))
            .rounded(radius)
            .border_1()
            .border_color(if warns {
                colors.warning
            } else {
                colors.border.opacity(0.)
            })
            .text_size(text)
            .text_color(fg)
            .tooltip(Tooltip::text(name))
            .child(icon.size(IconSize::Sm).color(fg))
            .when_some(label, |button, (label, room)| {
                let warned = selector_of_warning.clone();
                button.child(
                    div()
                        .when(warns, |label| label.debug_selector(move || warned.to_string()))
                        .when_some(room, |label, room| label.max_w(room))
                        .truncate()
                        .child(label),
                )
            })
            .when(chevron, |button| {
                button.child(
                    Icon::new(IconName::ChevronDown)
                        .size(IconSize::Xs)
                        .color(fg),
                )
            });
        if disabled {
            return button.opacity(0.45).cursor_not_allowed();
        }
        button
            .tab_index(0)
            .cursor_pointer()
            .hover(|style| style.bg(colors.hover))
            .focus_visible(|style| style.border_color(colors.focus))
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.prevent_default()
            })
            .on_click(move |_, window, cx| toggle(window, cx))
    };
    let content_id = id.clone();
    Popover::with_opener(id, trigger, move |close, window, cx| {
        host.open.replace(watched);
        menu(content_id, title, rows, host, close, window, cx)
    })
}

#[derive(Clone)]
pub(crate) struct Pick {
    /// The option and value the row stands for, which also name the row for tests.
    key: (String, Option<String>),
    act: Act,
}

#[derive(Clone)]
pub(crate) enum Act {
    Send(ChatSidebarEvent),
    /// Adds the prompt with this plugin's id and prompt id to the message.
    UsePrompt(String, String),
}

pub(crate) enum Row {
    Heading(String),
    Choice {
        pick: Pick,
        label: String,
        description: Option<String>,
        /// A logo beside the tick.
        icon: Option<Icon>,
        current: bool,
        disabled: bool,
    },
}

impl Row {
    /// A row that sends `event`, known to tests as `choice-{group}-{key}`.
    pub(crate) fn action(
        group: &str,
        key: &str,
        label: String,
        icon: Icon,
        current: bool,
        disabled: bool,
        event: ChatSidebarEvent,
    ) -> Self {
        Self::Choice {
            pick: Pick {
                key: (group.to_owned(), Some(key.to_owned())),
                act: Act::Send(event),
            },
            label,
            description: None,
            icon: Some(icon),
            current,
            disabled,
        }
    }

    /// A ready-made prompt; `note` says what it adds, or why it cannot be used now.
    pub(crate) fn prompt(
        plugin: &str,
        prompt: &PluginPrompt,
        note: String,
        disabled: bool,
    ) -> Self {
        Self::Choice {
            pick: Pick {
                key: (plugin.to_owned(), Some(prompt.id.clone())),
                act: Act::UsePrompt(plugin.to_owned(), prompt.id.clone()),
            },
            label: prompt.title.clone(),
            description: Some(note),
            icon: prompt
                .icon
                .as_ref()
                .map(|name| Icon::from_path(format!("icons/{name}.svg"))),
            current: false,
            disabled,
        }
    }
}

fn rows(options: &[DynamicConfigOptionView], assistant: Option<AgentProviderKind>) -> Vec<Row> {
    let text = |s: &str, max| sanitize_display_text(s, max, false);
    let mut rows = Vec::new();
    for option in options {
        rows.push(Row::Heading(text(&option.name, 64)));
        match &option.kind {
            DynamicConfigKindView::Select {
                current_value,
                choices,
            } => {
                let models = option.category.as_deref() == Some("model");
                let mut group = None;
                for choice in choices {
                    if choice.group.as_deref() != group {
                        group = choice.group.as_deref();
                        if let Some(group) = group {
                            rows.push(Row::Heading(text(group, 64)));
                        }
                    }
                    let label = text(&choice.label, 80);
                    rows.push(Row::Choice {
                        pick: Pick {
                            key: (option.id.clone(), Some(choice.value.clone())),
                            act: Act::Send(ChatSidebarEvent::SetConfigOption {
                                config_id: option.id.clone(),
                                value: choice.value.clone(),
                            }),
                        },
                        icon: models.then(|| model_icon(assistant, &choice.value, &label)),
                        label,
                        description: choice.description.as_deref().map(|d| text(d, 240)),
                        current: choice.value == *current_value,
                        disabled: false,
                    });
                }
            }
            DynamicConfigKindView::Boolean { current_value } => rows.push(Row::Choice {
                // One row per switch, whatever it is set to.
                pick: Pick {
                    key: (option.id.clone(), None),
                    act: Act::Send(ChatSidebarEvent::SetConfigOptionBool {
                        config_id: option.id.clone(),
                        value: !current_value,
                    }),
                },
                label: on_off(true).to_owned(),
                description: option.description.as_deref().map(|d| text(d, 240)),
                icon: None,
                current: *current_value,
                disabled: false,
            }),
        }
    }
    rows
}

/// The row the keyboard is on, held by its value so that it survives a new list.
#[derive(Default)]
struct Cursor {
    on: Option<(String, Option<String>)>,
    /// Enter or Space went down in the menu, so their release picks.
    armed: bool,
    shown: bool,
    scroll: ScrollHandle,
}

fn menu(
    id: SharedString,
    title: String,
    rows: Vec<Row>,
    Host { focus, view, .. }: Host,
    close: Rc<dyn Fn(&mut Window, &mut App)>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let cursor = window.use_keyed_state(
        ElementId::from((ElementId::from(id.clone()), "cursor")),
        cx,
        |_, _| Cursor::default(),
    );
    if !focus.is_focused(window) {
        window.focus(&focus, cx);
    }
    // Child index and choice of every row that can be picked.
    let picks: Rc<[(usize, Pick)]> = rows
        .iter()
        .enumerate()
        .filter_map(|(child, row)| match row {
            Row::Choice {
                pick,
                disabled: false,
                ..
            } => Some((child, pick.clone())),
            _ => None,
        })
        .collect();
    let held = cursor.read(cx).on.clone();
    let at = held
        .as_ref()
        .and_then(|(config, value)| {
            picks
                .iter()
                .position(|(_, pick)| pick.key == (config.clone(), value.clone()))
        })
        .or_else(|| {
            rows.iter()
                .filter_map(|row| match row {
                    Row::Choice {
                        current,
                        disabled: false,
                        ..
                    } => Some(*current),
                    _ => None,
                })
                .position(|current| current)
        })
        .unwrap_or(0);
    let scroll = cursor.read(cx).scroll.clone();
    if !cursor.read(cx).shown && !picks.is_empty() {
        cursor.update(cx, |cursor, _| cursor.shown = true);
        scroll.scroll_to_item(picks[at].0);
    }
    let send: Rc<dyn Fn(&Pick, &mut Window, &mut App)> = Rc::new(move |pick, window, cx| {
        close(window, cx);
        let _ = view.update(cx, |view, cx| {
            match &pick.act {
                Act::Send(event) => {
                    view.emit_sidebar_event(event.clone());
                }
                Act::UsePrompt(plugin, prompt) => view.use_prompt(plugin, prompt, window, cx),
            }
            cx.notify();
        });
    });

    let theme = cx.theme();
    let colors = theme.colors.clone();
    let heading_size = theme.text_size(TextSize::Xs);
    let width = window.viewport_size().width - px(40.);
    let marked = rows
        .iter()
        .any(|row| matches!(row, Row::Choice { icon: Some(_), .. }));
    // A menu of commands has nothing to tick.
    let ticked = rows.iter().any(|row| match row {
        Row::Choice { pick, current, .. } => *current || pick.key.1.is_none(),
        Row::Heading(_) => false,
    });
    let (mut choice_ix, mut pick_ix) = (0usize, 0usize);
    let mut children = Vec::with_capacity(rows.len());
    for row in rows {
        match row {
            Row::Heading(title) => children.push(
                div()
                    .flex_none()
                    .px(px(8.))
                    .pt(px(4.))
                    .text_size(heading_size)
                    .text_color(colors.fg_muted)
                    .child(title)
                    .into_any_element(),
            ),
            Row::Choice {
                pick,
                label,
                description,
                icon,
                current,
                disabled,
            } => {
                let selector = format!(
                    "choice-{}-{}",
                    pick.key.0,
                    pick.key.1.as_deref().unwrap_or("switch")
                );
                let tick = div()
                    .size(px(14.))
                    .when(current, |slot| {
                        slot.child(Icon::new(IconName::Check).size(IconSize::Sm).color(colors.fg))
                    });
                // Rows without a logo keep its room, so that the names stay in one column.
                let leading = div()
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .when(ticked, |leading| leading.child(tick))
                    .when(marked, |leading| {
                        leading.child(
                            div()
                                .size(px(14.))
                                .children(icon.map(|i| i.size(IconSize::Sm).color(colors.fg))),
                        )
                    });
                let body = div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(div().text_color(colors.fg).child(label.clone()))
                    .when_some(description.clone(), |body, description| {
                        body.child(
                            div()
                                .text_size(heading_size)
                                .text_color(colors.fg_muted)
                                .line_clamp(3)
                                .text_ellipsis()
                                .child(description),
                        )
                    });
                let send = send.clone();
                let item = ListItem::new(("choice", choice_ix), label)
                    .leading(leading)
                    .body(body)
                    .selected(current)
                    .current(!disabled && pick_ix == at)
                    .disabled(disabled)
                    .on_click(move |_, window, cx| send(&pick, window, cx))
                    .when_some(description, ListItem::description);
                choice_ix += 1;
                pick_ix += usize::from(!disabled);
                children.push(
                    div()
                        .flex_none()
                        .debug_selector(move || selector)
                        .child(item)
                        .into_any_element(),
                );
            }
        }
    }

    let scrollbar = render_list_scrollbar(
        ElementId::from((ElementId::from(id.clone()), "scrollbar")),
        ScrollTarget::from(&scroll),
        window,
        cx,
    );
    let (down, up) = (cursor.clone(), cursor);
    let (down_picks, scrolled) = (picks.clone(), scroll.clone());
    let list = div()
        .id(ElementId::from((ElementId::from(id), "menu")))
        .debug_selector(|| "option-menu".into())
        .role(gpui::Role::Menu)
        .aria_label(title)
        .track_focus(&focus)
        .track_scroll(&scroll)
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(1.))
        .w(px(264.).min(width))
        .max_h(px(320.))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let key = event.keystroke.key.as_str();
            // Escape closes the popover and Tab stays in it; no other key may reach the
            // message box behind the menu.
            if event.keystroke.modifiers.modified() || matches!(key, "escape" | "tab") {
                return;
            }
            cx.stop_propagation();
            let last = down_picks.len().saturating_sub(1);
            let to = match key {
                "up" => at.saturating_sub(1),
                "down" => (at + 1).min(last),
                "home" => 0,
                "end" => last,
                "enter" | "space" => {
                    down.update(cx, |cursor, _| cursor.armed = true);
                    return;
                }
                _ => return,
            };
            let Some((child, pick)) = down_picks.get(to) else {
                return;
            };
            let on = pick.key.clone();
            scrolled.scroll_to_item(*child);
            down.update(cx, |cursor, cx| {
                cursor.on = Some(on);
                cx.notify();
            });
            window.refresh();
        })
        .on_key_up(move |event: &KeyUpEvent, window, cx| {
            if !matches!(event.keystroke.key.as_str(), "enter" | "space") {
                return;
            }
            cx.stop_propagation();
            // Not on the release of the key that opened the menu.
            if up.update(cx, |cursor, _| std::mem::take(&mut cursor.armed))
                && let Some((_, pick)) = picks.get(at)
            {
                send(pick, window, cx);
            }
        })
        .children(children);
    div().relative().group(crate::scrollbar::LIST_GROUP).child(list).child(scrollbar)
}

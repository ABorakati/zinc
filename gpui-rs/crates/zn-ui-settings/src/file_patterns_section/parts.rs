//! The row of parts that a name is made of, and the panel with the options of one part.

use gpui::{Point, Render, Role};
use zn_ui_state::name_parts::{Kind, NameStyle, Part, People, Refusal, Which, Who};
use zn_ui_theme::{DirExt, mix_hsla, toggle_switch};

use super::*;

const PANEL_WIDTH: f32 = 336.;
const CHOICE_WIDTH: f32 = 178.;
const MAX_LIMIT: u32 = 999;

/// An option of a part. The first ones have a text field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Slot {
    Before,
    After,
    Between,
    LeftOut,
    Limit,
    Text,
    Who,
    Names,
}

impl Slot {
    const WITH_INPUT: [Self; 6] = [Self::Before, Self::After, Self::Between, Self::LeftOut, Self::Limit, Self::Text];

    fn label(self) -> MsgId {
        match self {
            Self::Before => MsgId::SettingsFilesTextBefore,
            Self::After => MsgId::SettingsFilesTextAfter,
            Self::Between => MsgId::SettingsFilesBetweenNames,
            Self::LeftOut => MsgId::SettingsFilesLeftOut,
            Self::Limit => MsgId::SettingsFilesShorten,
            Self::Text => MsgId::SettingsFilesPartText,
            Self::Who => MsgId::SettingsFilesWho,
            Self::Names => MsgId::SettingsFilesNames,
        }
    }

    fn of(self, part: &Part) -> String {
        match (self, &part.kind) {
            (Self::Before, _) => part.before.clone(),
            (Self::After, _) => part.after.clone(),
            (Self::Between, Kind::People(people)) => people.between.clone(),
            (Self::LeftOut, Kind::People(people)) => people.left_out.clone(),
            (Self::Limit, _) => part.limit.map(|limit| limit.to_string()).unwrap_or_default(),
            (Self::Text, Kind::Text(text)) => text.clone(),
            _ => String::new(),
        }
    }

    fn put(self, text: String, part: &mut Part) {
        match (self, &mut part.kind) {
            (Self::Before, _) => part.before = text,
            (Self::After, _) => part.after = text,
            (Self::Between, Kind::People(people)) => people.between = text,
            (Self::LeftOut, Kind::People(people)) => people.left_out = text,
            (Self::Limit, _) => part.limit = text.parse().ok(),
            (Self::Text, Kind::Text(now)) => *now = text,
            _ => {}
        }
    }

    /// Why the part cannot have this text.
    fn refuses(self, text: &str) -> Option<MsgId> {
        if self == Self::Limit {
            let good = text.trim().parse::<u32>().is_ok_and(|limit| (1..=MAX_LIMIT).contains(&limit));
            return (!good).then_some(MsgId::SettingsFilesNoNumber);
        }
        name_parts::refusal(text).map(|why| match why {
            Refusal::Slash => MsgId::SettingsFilesNoSlash,
            Refusal::Quotes => MsgId::SettingsFilesNoQuotes,
        })
    }

    /// The texts to choose from.
    fn texts(self) -> &'static [(&'static str, MsgId)] {
        match self {
            Self::LeftOut => &[("", MsgId::SettingsFilesSepNothing), ("-[…]", MsgId::SettingsFilesSepDots)],
            _ => &[
                ("", MsgId::SettingsFilesSepNothing),
                (" ", MsgId::SettingsFilesSepSpace),
                ("-", MsgId::SettingsFilesSepDash),
                (" - ", MsgId::SettingsFilesSepDashSpaces),
                (", ", MsgId::SettingsFilesSepComma),
                ("_", MsgId::SettingsFilesSepUnderscore),
            ],
        }
    }
}

/// What the open panel needs besides the part that it shows.
pub(super) struct PartPanel {
    inputs: [Entity<ZnTextInput>; 6],
    /// The options for which the person writes a text of their own.
    own_text: [bool; 6],
    /// The list that is open in the panel.
    pub(super) menu: Option<Slot>,
    menu_opener: Rc<Cell<Bounds<Pixels>>>,
    menu_place: Rc<Cell<Bounds<Pixels>>>,
    menu_focus: FocusHandle,
}

impl PartPanel {
    pub(super) fn new(subscriptions: &mut Vec<Subscription>, cx: &mut Context<SettingsView>) -> Self {
        let inputs = Slot::WITH_INPUT.map(|slot| {
            let input = cx.new(|cx| {
                ZnTextInput::new("", cx).with_bordered().with_font_size(12.5).with_aria_label(tr(slot.label()))
            });
            subscriptions.push(cx.subscribe(
                &input,
                move |this, _, event: &TextInputEvent, cx| hot_call(|| {
                    let patterns = &mut this.file_patterns;
                    match event {
                        TextInputEvent::Changed(text) => patterns.type_in(slot, text, cx),
                        TextInputEvent::Submit(_) => patterns.save_all(cx),
                        TextInputEvent::Cancel => patterns.close_and_return(cx),
                    }
                    cx.notify();
                }),
            ));
            input
        });
        Self {
            inputs,
            own_text: [false; 6],
            menu: None,
            menu_opener: Rc::default(),
            menu_place: Rc::default(),
            menu_focus: cx.focus_handle(),
        }
    }

    pub(super) fn inputs(&self) -> &[Entity<ZnTextInput>] {
        &self.inputs
    }

    pub(super) fn menu_contains(&self, place: Point<Pixels>) -> bool {
        self.menu.is_some() && self.menu_place.get().contains(&place)
    }

    pub(super) fn show(&mut self, part: &Part, cx: &mut Context<SettingsView>) {
        for (at, slot) in Slot::WITH_INPUT.into_iter().enumerate() {
            let text = slot.of(part);
            self.own_text[at] = !slot.texts().iter().any(|(known, _)| *known == text);
            self.inputs[at].update(cx, |input, cx| input.set_text(text, cx));
        }
    }
}

/// A part on its way to another place.
#[derive(Clone)]
struct DraggedPart {
    pattern: Pattern,
    at: usize,
    label: SharedString,
}

impl Render for DraggedPart {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .flex()
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(5.))
            .h(px(theme.fixed_height(26.)))
            .px(px(9.))
            .rounded_full()
            .border_1()
            .border_color(theme.primary_line)
            .bg(mix_hsla(theme.foreground, 0.08, theme.card))
            .shadow(theme.raised_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(12. * theme.scale))
            .text_color(theme.foreground)
            .child(icon("grip-vertical", 11., theme.primary))
            .child(self.label.clone())
    }
}

impl FilePatterns {
    /// Change the part whose options are open.
    fn change(&mut self, change: impl FnOnce(&mut Part)) {
        if let Some(Open::Part(pattern, at)) = self.open
            && let Some(part) = self.fields[pattern.index()].parts.get_mut(at)
        {
            part.change(change);
        }
    }

    /// Change the part and save it, after a choice. A text is saved when one leaves its field.
    fn choose_option(&mut self, change: impl FnOnce(&mut Part), cx: &mut Context<SettingsView>) {
        self.change(change);
        self.panel.menu = None;
        if let Some(open) = self.open {
            self.save(open.pattern(), cx);
        }
        cx.notify();
    }

    fn type_in(&mut self, slot: Slot, text: &str, cx: &mut Context<SettingsView>) {
        if slot.refuses(text).is_none() {
            let text = if slot == Slot::Limit { text.trim() } else { text }.to_owned();
            self.change(|part| slot.put(text, part));
        }
        cx.notify();
    }

    fn move_part(&mut self, pattern: Pattern, from: usize, to: usize, cx: &mut Context<SettingsView>) {
        let field = &mut self.fields[pattern.index()];
        if from == to || from.max(to) >= field.parts.len() {
            return;
        }
        name_parts::move_part(&mut field.parts, from, to);
        let focus = field.focus.remove(from);
        field.focus.insert(to, focus.clone());
        match self.open {
            // The panel goes along with its part.
            Some(Open::Part(open, at)) if open == pattern && at == from => {
                self.open = Some(Open::Part(pattern, to));
                self.panel.show(field.parts[to].get(), cx);
            }
            _ => {
                self.open = None;
                self.focus_next = Some(focus);
            }
        }
        self.save(pattern, cx);
        cx.notify();
    }

    fn add_part(&mut self, pattern: Pattern, kind: Kind, cx: &mut Context<SettingsView>) {
        self.close(cx);
        let mut part = Part::new(kind);
        // Titles can be longer than a file name may be.
        part.limit = (part.kind == Kind::Field("title".to_owned())).then_some(if pattern == Pattern::AiNotes { 60 } else { 100 });
        let is_text = matches!(part.kind, Kind::Text(_));
        let field = &mut self.fields[pattern.index()];
        name_parts::add_part(&mut field.parts, part, if pattern == Pattern::FileName { " - " } else { " " });
        let focus = cx.focus_handle();
        field.focus.push(focus.clone());
        let at = field.parts.len() - 1;
        self.save(pattern, cx);
        if is_text {
            self.open(Open::Part(pattern, at), cx);
            self.focus_next = Some(self.panel.inputs[Slot::Text as usize].focus_handle(cx));
        } else {
            self.focus_next = Some(focus);
        }
        cx.notify();
    }

    /// A file or a folder for AI notes always has a name, so its last part stays.
    fn can_remove(&self, pattern: Pattern) -> bool {
        pattern == Pattern::Papers || self.fields[pattern.index()].parts.len() > 1
    }

    fn remove_part(&mut self, pattern: Pattern, at: usize, cx: &mut Context<SettingsView>) {
        if !self.can_remove(pattern) {
            return;
        }
        self.open = None;
        self.panel.menu = None;
        let field = &mut self.fields[pattern.index()];
        if at < field.parts.len() {
            field.parts.remove(at);
            field.focus.remove(at);
            self.focus_next = field.focus.get(at).or(field.focus.last()).cloned();
            self.save(pattern, cx);
        }
        cx.notify();
    }
}

/// What a part is called.
fn title(part: &Part) -> SharedString {
    tr(match &part.kind {
        Kind::Text(_) => MsgId::SettingsFilesPartText,
        Kind::Folder => MsgId::SettingsFilesPartFolder,
        Kind::ShortCreators => MsgId::SettingsFilesPartAuthors,
        Kind::Journal => MsgId::SettingsFilesPartJournal,
        Kind::People(People { who, which, .. }) => match (who, which) {
            (Who::Editors, Which::First | Which::Last) => MsgId::SettingsFilesPartEditor,
            (Who::Editors, _) => MsgId::SettingsFilesPartEditors,
            (_, Which::First | Which::Last) => MsgId::ItemPaneAuthor,
            _ => MsgId::SettingsFilesPartAuthors,
        },
        Kind::Field(name) => match name.as_str() {
            "year" => MsgId::ColYear,
            "citationKey" => MsgId::SettingsBbtCitationKey,
            "collectionPath" => MsgId::SettingsFilesPartCollection,
            name => return zn_base::schema_l10n::field_label(zn_i18n::active_locale().as_str(), name).into(),
        },
    })
}

/// What a part says about itself besides its name.
fn detail(part: &Part, names: &PaperNames) -> Option<SharedString> {
    match &part.kind {
        Kind::Text(text) if text == " " => Some(tr(MsgId::SettingsFilesSepSpace)),
        Kind::Text(text) => Some(text.trim().to_owned().into()),
        Kind::ShortCreators | Kind::People(_) => {
            let plain = Part { before: String::new(), after: String::new(), ..part.clone() };
            let name = names.preview(&plain.template());
            Some(if name.is_empty() { tr(which_label(which_of(part))) } else { name.into() })
        }
        Kind::Folder => None,
        Kind::Field(_) | Kind::Journal => part
            .limit
            .map(|limit| tr_args(MsgId::SettingsFilesPartUpTo, &[("count", limit.to_string().as_str())])),
    }
}

fn which_of(part: &Part) -> Option<Which> {
    match &part.kind {
        Kind::People(people) => Some(people.which),
        _ => None,
    }
}

/// `None` is the short form.
fn which_label(which: Option<Which>) -> MsgId {
    match which {
        None => MsgId::SettingsFilesWhichShort,
        Some(Which::First) => MsgId::SettingsFilesWhichFirst,
        Some(Which::Last) => MsgId::SettingsFilesWhichLast,
        Some(Which::FirstAndLast) => MsgId::SettingsFilesWhichFirstLast,
        Some(Which::All) => MsgId::SettingsFilesWhichAll,
    }
}

/// The same people in another form. The text before and after them stays.
fn with_which(part: &mut Part, which: Option<Which>) {
    part.kind = match (which, &part.kind) {
        (None, _) => Kind::ShortCreators,
        (Some(which), Kind::People(people)) => {
            let new = People::new(which);
            Kind::People(People { who: people.who, style: people.style, ..new })
        }
        (Some(which), _) => Kind::People(People::new(which)),
    };
    if !part.has_limit() {
        part.limit = None;
    }
}

const FIELDS: [&str; 9] =
    ["year", "title", "volume", "issue", "pages", "citationKey", "collectionPath", "publisher", "DOI"];

impl Row<'_> {
    pub(super) fn parts(&self, field: &Field, cx: &mut Context<SettingsView>) -> Div {
        let (theme, pattern) = (self.theme, field.pattern);
        let separator = |text: &str| {
            let text = text.trim().to_owned();
            (!text.is_empty()).then(|| {
                div().flex_none().text_size(px(12. * theme.scale)).text_color(theme.muted_foreground).child(text)
            })
        };
        let label = tr_args(MsgId::SettingsFilesPartsOf, &[("name", tr(pattern.label()).as_ref())]);
        let mut row = div()
            .id(("name-parts", pattern.index()))
            .role(Role::List)
            .aria_label(label)
            .flex()
            .flex_row_dir(theme.dir)
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .w_full()
            .min_h(px(theme.fixed_height(38.)))
            .px(px(6.))
            .py(px(5.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background);
        for (at, part) in field.parts.iter().enumerate() {
            let part = part.get();
            row = row.children(separator(&part.before)).child(self.chip(field, at, part, cx)).children(separator(&part.after));
        }
        div().w_full().child(row.child(self.add(field, cx)))
    }

    fn chip(&self, field: &Field, at: usize, part: &Part, cx: &mut Context<SettingsView>) -> Div {
        let (theme, pattern) = (self.theme, field.pattern);
        let open = self.patterns.open == Some(Open::Part(pattern, at));
        let (name, detail) = (title(part), detail(part, self.names));
        let label: SharedString = match &detail {
            Some(detail) => format!("{name}: {detail}").into(),
            None => name.clone(),
        };
        let id = format!("name-part-{}-{at}", pattern.index());
        let (fg, quiet) = if open { (theme.primary_deep, theme.primary_deep) } else { (theme.foreground, theme.muted_foreground) };
        let (ring, hover, over) = (focus_ring_shadows(theme), theme.accent, (theme.primary, theme.primary_tint));
        let folder = part.kind == Kind::Folder;
        let mut chip = div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id)
            .track_focus(&field.focus[at].clone().tab_index(0).tab_stop(true))
            .role(Role::Button)
            .aria_label(label.clone())
            .aria_expanded(open)
            .relative()
            .flex()
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(5.))
            .h(px(theme.fixed_height(26.)))
            .max_w_full()
            .ps(theme.dir, px(6.))
            .pe(theme.dir, px(9.))
            .rounded_full()
            .border_1()
            .border_color(if open { theme.primary_line } else { theme.border })
            .bg(if open { theme.primary_tint } else { theme.card })
            .cursor_pointer()
            .when(!open, |d| d.hover(move |s| s.bg(hover)))
            .focus_visible(move |s| s.shadow(ring))
            .on_click(cx.listener(move |this, _, _, cx| this.file_patterns.open(Open::Part(pattern, at), cx)))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let keys = &event.keystroke;
                let dir = cx.global::<ThemeTokens>().dir;
                match keys.key.as_str() {
                    "delete" | "backspace" if !keys.modifiers.modified() => this.file_patterns.remove_part(pattern, at, cx),
                    "left" | "right" if keys.modifiers.shift => {
                        let to = if (keys.key == "left") == dir.is_rtl() { Some(at + 1) } else { at.checked_sub(1) };
                        if let Some(to) = to {
                            this.file_patterns.move_part(pattern, at, to, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .on_drag(DraggedPart { pattern, at, label }, |part, _, _, cx| cx.new(|_| part.clone()))
            .drag_over::<DraggedPart>(move |style, dragged, _, _| {
                if dragged.pattern == pattern { style.border_color(over.0).bg(over.1) } else { style }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedPart, _, cx| {
                if dragged.pattern == pattern {
                    this.file_patterns.move_part(pattern, dragged.at, at, cx);
                }
            }))
            .child(icon("grip-vertical", 11., if open { quiet } else { with_alpha(quiet, 0.7) }));
        let text = |text: SharedString, color| {
            div().text_size(px(12. * theme.scale)).text_color(color).whitespace_nowrap().child(text)
        };
        chip = if folder {
            chip.child(text("/".into(), fg))
        } else {
            chip.child(text(name, fg).flex_none().font_weight(gpui::FontWeight::MEDIUM))
                .children(detail.map(|detail| text(detail, quiet).min_w_0().truncate()))
                .child(icon("chevron-down", 11., quiet))
        };
        if open {
            chip = chip.child(measured(&self.patterns.opener));
        }
        let panel = open.then(|| below(self.panel(field, at, part, cx), theme));
        div().relative().flex_none().max_w_full().child(chip).children(panel)
    }

    fn add(&self, field: &Field, cx: &mut Context<SettingsView>) -> Div {
        let (theme, pattern) = (self.theme, field.pattern);
        let id = format!("name-part-add-{}", pattern.index());
        let open = self.patterns.open == Some(Open::Add(pattern));
        let (ring, hover, selector) = (focus_ring_shadows(theme), theme.accent, id.clone());
        let over = (theme.primary, theme.primary_tint);
        let label = tr_args(MsgId::SettingsFilesAddPart, &[("name", tr(pattern.label()).as_ref())]);
        let button = div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || selector)
            .tab_index(0)
            .role(Role::Button)
            .aria_label(label)
            .aria_expanded(open)
            .relative()
            .flex()
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(5.))
            .h(px(theme.fixed_height(26.)))
            .ps(theme.dir, px(8.))
            .pe(theme.dir, px(10.))
            .rounded_full()
            .border_1()
            .border_dashed()
            .border_color(theme.input)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .focus_visible(move |s| s.shadow(ring))
            .on_click(cx.listener(move |this, _, _, cx| this.file_patterns.open(Open::Add(pattern), cx)))
            .drag_over::<DraggedPart>(move |style, dragged, _, _| {
                if dragged.pattern == pattern { style.border_color(over.0).bg(over.1) } else { style }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedPart, _, cx| {
                let patterns = &mut this.file_patterns;
                if dragged.pattern == pattern {
                    let last = patterns.fields[pattern.index()].parts.len().saturating_sub(1);
                    patterns.move_part(pattern, dragged.at, last, cx);
                }
            }))
            .child(icon("plus", 12., theme.muted_foreground))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(tr(MsgId::CommonAdd)),
            )
            .when(open, |d| d.child(measured(&self.patterns.opener)));
        let list = open.then(|| below(self.add_list(pattern, &id, cx), theme));
        div().relative().flex_none().child(button).children(list)
    }

    fn add_list(&self, pattern: Pattern, id: &str, cx: &mut Context<SettingsView>) -> impl IntoElement + use<> {
        let fields = FIELDS.iter().map(|name| Kind::Field((*name).to_owned()));
        let kinds = [Kind::ShortCreators, Kind::Journal].into_iter().chain(fields).chain([Kind::Text(String::new())]);
        // A file name has no folders.
        let kinds = kinds.chain((pattern != Pattern::FileName).then_some(Kind::Folder));
        let mut menu = self.menu(id, cx).min_w(px(220.));
        for (at, kind) in kinds.enumerate() {
            let part = Part::new(kind);
            let example = names_example(&part, self.names);
            menu = menu.child(
                dropdown_option(format!("{id}-opt-{at}").into(), title(&part), example, false, self.theme)
                    .max_w(px(360.))
                    .on_click(cx.listener(move |this, _, _, cx| this.file_patterns.add_part(pattern, part.kind.clone(), cx))),
            );
        }
        menu
    }

    fn panel(&self, field: &Field, at: usize, part: &Part, cx: &mut Context<SettingsView>) -> Stateful<Div> {
        let theme = self.theme;
        let width = PANEL_WIDTH.min((self.pane_px - 24.).max(240.));
        let panel = div()
            .id("name-part-panel")
            .debug_selector(|| "name-part-panel".into())
            .role(Role::Dialog)
            .aria_label(title(part))
            .occlude()
            .tab_group()
            .track_focus(&self.patterns.menu_focus)
            .w(px(width))
            .max_h(self.patterns.max_height)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(4.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.raised_shadow())
            .on_key_down(cx.listener(menu_keys))
            .on_mouse_down_out(self.closes_outside(cx));
        let panel = match &part.kind {
            Kind::Folder | Kind::Journal | Kind::Field(_) => panel,
            Kind::Text(_) => panel.child(self.text_field(Slot::Text, cx)),
            Kind::ShortCreators => self.which(panel, part, cx),
            Kind::People(people) => {
                let panel = self.which(panel, part, cx).child(self.who(people, cx)).child(self.style(people, cx));
                match people.which {
                    Which::First | Which::Last => panel,
                    Which::All => panel.child(self.text(Slot::Between, MsgId::SettingsFilesBetweenNames, part, cx)),
                    Which::FirstAndLast => panel
                        .child(self.text(Slot::Between, MsgId::SettingsFilesBetweenTwo, part, cx))
                        .child(self.text(Slot::LeftOut, MsgId::SettingsFilesLeftOut, part, cx)),
                }
            }
        };
        panel
            .when(part.has_limit(), |d| d.child(self.limit(part, cx)))
            .when(part.has_affixes(), |d| {
                d.child(self.text(Slot::Before, MsgId::SettingsFilesTextBefore, part, cx))
                    .child(self.text(Slot::After, MsgId::SettingsFilesTextAfter, part, cx))
            })
            .when(part.kind != Kind::Folder, |d| d.child(divider(theme).my(px(4.))))
            .child(self.actions(field, at, cx))
    }

    fn which(&self, panel: Stateful<Div>, part: &Part, cx: &mut Context<SettingsView>) -> Stateful<Div> {
        let theme = self.theme;
        let now = which_of(part);
        let choices = [None, Some(Which::First), Some(Which::FirstAndLast), Some(Which::Last), Some(Which::All)];
        panel
            .child(
                div()
                    .px(px(8.))
                    .pt(px(6.))
                    .pb(px(4.))
                    .text_size(px(11. * theme.scale))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .text_start(theme.dir)
                    .child(tr(MsgId::SettingsFilesWhichAuthors)),
            )
            .children(choices.into_iter().enumerate().map(|(at, which)| {
                let mut example = Part { before: String::new(), after: String::new(), limit: None, ..part.clone() };
                if which != now {
                    with_which(&mut example, which);
                }
                let id = format!("name-part-which-{at}").into();
                dropdown_option(id, tr(which_label(which)), names_example(&example, self.names), which == now, theme).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let patterns = &mut this.file_patterns;
                        if which != now {
                            patterns.choose_option(|part| with_which(part, which), cx);
                            patterns.panel.own_text = [false; 6];
                            patterns.show_again(cx);
                        }
                    }),
                )
            }))
            .child(divider(theme).my(px(4.)))
    }

    fn who(&self, people: &People, cx: &mut Context<SettingsView>) -> Div {
        let choices = [
            (Who::AuthorsElseEverybody, MsgId::SettingsFilesWhoAuthorsElse),
            (Who::Authors, MsgId::SettingsFilesWhoAuthors),
            (Who::Editors, MsgId::SettingsFilesWhoEditors),
            (Who::Everybody, MsgId::SettingsFilesWhoEverybody),
        ];
        self.choice(Slot::Who, people.who, &choices, |who, part| {
            if let Kind::People(people) = &mut part.kind {
                people.who = who;
            }
        }, cx)
    }

    fn style(&self, people: &People, cx: &mut Context<SettingsView>) -> Div {
        let choices = [
            (NameStyle::Last, MsgId::SettingsFilesNamesLast),
            (NameStyle::Initials, MsgId::SettingsFilesNamesInitials),
            (NameStyle::Full, MsgId::SettingsFilesNamesFull),
        ];
        self.choice(Slot::Names, people.style, &choices, |style, part| {
            if let Kind::People(people) = &mut part.kind {
                people.style = style;
            }
        }, cx)
    }

    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        slot: Slot,
        now: T,
        choices: &[(T, MsgId)],
        put: fn(T, &mut Part),
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let label = choices.iter().find(|(value, _)| *value == now).map(|(_, label)| tr(*label)).unwrap_or_default();
        let options = choices.iter().map(|&(value, label)| {
            let choose = cx.listener(move |this: &mut SettingsView, _: &gpui::ClickEvent, _, cx| {
                this.file_patterns.choose_option(|part| put(value, part), cx);
            });
            (tr(label), None, value == now, choose)
        });
        let options: Vec<_> = options.collect();
        self.line(slot.label(), self.drop_down(slot, slot.label(), label, options, cx))
    }

    /// A text before, after or between names: the usual ones in a list, or one's own.
    fn text(&self, slot: Slot, label: MsgId, part: &Part, cx: &mut Context<SettingsView>) -> Div {
        let theme = self.theme;
        let now = slot.of(part);
        let own = self.patterns.panel.own_text[slot as usize];
        let known = slot.texts().iter().find(|(text, _)| *text == now).filter(|_| !own);
        let shown = tr(known.map_or(MsgId::SettingsFilesSepOther, |(_, label)| *label));
        type Choose = Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>;
        let mut options: Vec<(SharedString, Option<SharedString>, bool, Choose)> = Vec::new();
        for &(text, label) in slot.texts() {
            let choose = cx.listener(move |this: &mut SettingsView, _: &gpui::ClickEvent, _, cx| {
                this.file_patterns.panel.own_text[slot as usize] = false;
                this.file_patterns.choose_option(|part| slot.put(text.to_owned(), part), cx);
            });
            let sign = Some(text.trim()).filter(|sign| !sign.is_empty()).map(|sign| sign.to_owned().into());
            options.push((tr(label), sign, known.is_some_and(|(known, _)| *known == text), Box::new(choose)));
        }
        let write = cx.listener(move |this: &mut SettingsView, _: &gpui::ClickEvent, _, cx| {
            let patterns = &mut this.file_patterns;
            patterns.panel.own_text[slot as usize] = true;
            patterns.panel.menu = None;
            patterns.show_again(cx);
            patterns.focus_next = Some(patterns.panel.inputs[slot as usize].focus_handle(cx));
            cx.notify();
        });
        options.push((tr(MsgId::SettingsFilesSepOther), None, known.is_none(), Box::new(write)));
        let line = self.line(label, self.drop_down(slot, label, shown, options, cx));
        div().flex().flex_col().child(line).when(known.is_none(), |d| d.child(self.text_field(slot, cx).text_start(theme.dir)))
    }

    /// The field for a text, with what is wrong with it.
    fn text_field(&self, slot: Slot, cx: &mut Context<SettingsView>) -> Div {
        let input = &self.patterns.panel.inputs[slot as usize];
        let wrong = slot.refuses(input.read(cx).text());
        div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .px(px(8.))
            .py(px(3.))
            .child(input.clone())
            .children(wrong.map(|why| mistake(tr(why), self.theme)))
    }

    fn limit(&self, part: &Part, cx: &mut Context<SettingsView>) -> Div {
        let theme = self.theme;
        let input = &self.patterns.panel.inputs[Slot::Limit as usize];
        let on = part.limit.is_some();
        let wrong = Slot::Limit.refuses(input.read(cx).text()).filter(|_| on);
        let toggle = toggle_switch("name-part-shorten", on, theme)
            .debug_selector(|| "name-part-shorten".into())
            .aria_label(tr(MsgId::SettingsFilesShorten))
            .on_click(cx.listener(move |this, _, _, cx| {
                let patterns = &mut this.file_patterns;
                patterns.choose_option(|part| part.limit = (!on).then_some(50), cx);
                patterns.show_again(cx);
            }));
        let controls = div()
            .flex()
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(8.))
            .when(on, |d| {
                d.child(div().w(px(52.)).child(input.clone())).child(
                    div().text_size(px(12.5 * theme.scale)).text_color(theme.foreground).child(tr(MsgId::SettingsFilesCharacters)),
                )
            })
            .child(toggle);
        div()
            .flex()
            .flex_col()
            .child(self.line(MsgId::SettingsFilesShorten, controls))
            .children(wrong.map(|why| mistake(tr(why), theme).px(px(8.)).pb(px(3.))))
    }

    /// One line of the panel: an option and its control.
    fn line(&self, label: MsgId, control: Div) -> Div {
        let theme = self.theme;
        div()
            .flex()
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(8.))
            .min_h(px(theme.fixed_height(34.)))
            .px(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.foreground)
                    .text_start(theme.dir)
                    .child(tr(label)),
            )
            .child(control.flex_none())
    }

    fn drop_down<F: Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static>(
        &self,
        slot: Slot,
        name: MsgId,
        now: SharedString,
        options: Vec<(SharedString, Option<SharedString>, bool, F)>,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let theme = self.theme;
        let panel = &self.patterns.panel;
        let open = panel.menu == Some(slot);
        let id = format!("name-part-option-{}", slot as usize);
        let trigger = dropdown_trigger(id.clone(), format!("{}: {now}", tr(name)).into(), open, theme)
            .relative()
            .h(px(theme.fixed_height(28.)))
            .w(px(CHOICE_WIDTH))
            .on_click(cx.listener(move |this, _, _, cx| {
                let panel = &mut this.file_patterns.panel;
                panel.menu = (panel.menu != Some(slot)).then_some(slot);
                if panel.menu.is_some() {
                    panel.menu_place.take();
                    this.file_patterns.focus_next = Some(this.file_patterns.panel.menu_focus.clone());
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.foreground)
                    .text_start(theme.dir)
                    .child(now),
            )
            .child(icon("chevrons-up-down", 14., theme.muted_foreground))
            .when(open, |d| d.child(measured(&panel.menu_opener)));
        let list = open.then(|| {
            let opener = Rc::clone(&panel.menu_opener);
            let menu = dropdown_menu(&id, theme)
                .min_w(px(CHOICE_WIDTH))
                .relative()
                .tab_group()
                .track_focus(&panel.menu_focus)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.file_patterns.panel.menu = None;
                        this.file_patterns.focus_next = Some(this.file_patterns.menu_focus.clone());
                        cx.stop_propagation();
                        cx.notify();
                    } else {
                        menu_keys(this, event, window, cx);
                    }
                }))
                .on_mouse_down_out(cx.listener(move |this, press: &MouseDownEvent, _, cx| {
                    if !opener.get().contains(&press.position) {
                        this.file_patterns.panel.menu = None;
                        cx.notify();
                    }
                }))
                .children(options.into_iter().enumerate().map(|(at, (label, hint, active, choose))| {
                    dropdown_option(format!("{id}-opt-{at}").into(), label, hint, active, theme).on_click(choose)
                }));
            below(div().relative().child(menu).child(measured(&panel.menu_place)), theme)
        });
        div().relative().child(trigger).children(list)
    }

    fn actions(&self, field: &Field, at: usize, cx: &mut Context<SettingsView>) -> Div {
        let (theme, pattern) = (self.theme, field.pattern);
        // The row begins at the right in a layout from right to left.
        let rtl = theme.dir.is_rtl();
        let (left, right) = (if rtl { Some(at + 1) } else { at.checked_sub(1) }, if rtl { at.checked_sub(1) } else { Some(at + 1) });
        let count = field.parts.len();
        let action = |name: &'static str, symbol: &'static str, label: MsgId, enabled: bool| {
            let (ring, hover) = (focus_ring_shadows(theme), with_alpha(theme.foreground, 0.06));
            div()
                .id(name)
                .debug_selector(move || name.into())
                .role(Role::Button)
                .aria_label(tr(label))
                .flex()
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(5.))
                .h(px(theme.fixed_height(26.)))
                .px(px(6.))
                .rounded(px(theme.radius_sm))
                .text_size(px(12. * theme.scale))
                .text_color(theme.foreground)
                .when(enabled, |d| d.tab_index(0).cursor_pointer().hover(move |s| s.bg(hover)).focus_visible(move |s| s.shadow(ring)))
                .when(!enabled, |d| d.opacity(0.45))
                .child(icon(symbol, 13., theme.muted_foreground))
                .child(tr(label))
        };
        let mover = |name, symbol, label, to: Option<usize>, cx: &mut Context<SettingsView>| {
            let to = to.filter(|to| *to < count);
            let mover = action(name, symbol, label, to.is_some());
            match to {
                Some(to) => mover.on_click(cx.listener(move |this, _, _, cx| this.file_patterns.move_part(pattern, at, to, cx))),
                None => mover,
            }
        };
        let can_remove = self.patterns.can_remove(pattern);
        let remove = action("name-part-remove", "trash-2", MsgId::CommonRemove, can_remove)
            .on_click(cx.listener(move |this, _, _, cx| this.file_patterns.remove_part(pattern, at, cx)));
        let mut moves = [
            mover("name-part-left", "arrow-left", MsgId::AppDockMoveLeft, left, cx),
            mover("name-part-right", "arrow-right", MsgId::AppDockMoveRight, right, cx),
        ];
        if rtl {
            moves.reverse();
        }
        div()
            .flex()
            .flex_row_dir(theme.dir)
            .flex_wrap()
            .items_center()
            .justify_between()
            .px(px(2.))
            .child(div().flex().flex_row_dir(theme.dir).gap(px(4.)).children(moves))
            .child(remove)
    }
}

fn names_example(part: &Part, names: &PaperNames) -> Option<SharedString> {
    let text = match &part.kind {
        Kind::Text(_) => return None,
        Kind::Folder => "/".to_owned(),
        _ => names.preview(&part.template()),
    };
    (!text.is_empty()).then(|| zn_ui_theme::bidi::safe_truncate_chars(&text, 34).into())
}

impl FilePatterns {
    /// Put the texts of the open part into the fields of the panel, after a choice changed them.
    fn show_again(&mut self, cx: &mut Context<SettingsView>) {
        let Some(Open::Part(pattern, at)) = self.open else { return };
        let Some(part) = self.fields[pattern.index()].parts.get(at) else { return };
        let own_text = self.panel.own_text;
        self.panel.show(part.get(), cx);
        for (now, before) in self.panel.own_text.iter_mut().zip(own_text) {
            *now |= before;
        }
    }
}

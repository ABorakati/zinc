//! Settings > Files > the names of files and folders. Each setting shows the name that it gives to a
//! paper of the library. One chooses another name from a list, puts the parts together oneself, or
//! writes the template as text. What is saved is always a template.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, AppContext, Bounds, Context, Div, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, MouseDownEvent, ParentElement, Pixels, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Window, anchored, canvas, deferred, div, px, relative,
};
use zn_i18n::MsgId;
use zn_ui_state::name_parts::{self, NamePart, TextOnly};
use zn_ui_state::{
    AppState, DEFAULT_AGENT_FOLDER, DEFAULT_FILE_NAME, PaperNames, RelatedItem, StoragePatch, StorageView,
};
use zn_ui_theme::{
    ButtonVariant, LogicalStyled, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button, divider, focus_ring_shadows,
    hot_call, icon, tr, tr_args, with_alpha,
};

use crate::controls::{dropdown_menu, dropdown_option, dropdown_option_with, dropdown_trigger, setting_row_block};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

mod parts;

use parts::PartPanel;

const LABEL_WIDTH: f32 = 150.;
/// Narrower than this, a label stands above its field.
const SIDE_BY_SIDE_PX: f32 = 620.;
const FOUND_LIMIT: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pattern {
    FileName,
    Papers,
    AiNotes,
}

const YEAR_FIRST: &str =
    r#"{{ year suffix=" - " }}{{ firstCreator truncate="50" suffix=" - " }}{{ title truncate="100" }}"#;
const FIRST_AND_LAST: &str = concat!(
    r#"{{ year suffix=" " }}{{ if authors }}{{ authors max="1" }}{{ if authorsCount > 1 }}{{ authors max="-1" prefix="-" }}{{ endif }}"#,
    r#"{{ else }}{{ creators max="1" }}{{ if creatorsCount > 1 }}{{ creators max="-1" prefix="-" }}{{ endif }}{{ endif }}"#,
);
const JOURNAL: &str = concat!(
    r#"{{ if journalAbbreviation }}{{ journalAbbreviation suffix=" " }}{{ else }}{{ publicationTitle suffix=" " }}{{ endif }}"#,
    r#"{{ year suffix=" " }}{{ volume suffix=" " }}{{ creators max="1" }}"#,
);

impl Pattern {
    const ALL: [Self; 3] = [Self::FileName, Self::Papers, Self::AiNotes];

    fn label(self) -> MsgId {
        match self {
            Self::FileName => MsgId::SettingsRowFileName,
            Self::Papers => MsgId::SettingsRowSubfolder,
            Self::AiNotes => MsgId::SettingsRowAgentFolder,
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    fn default(self) -> &'static str {
        self.ready_made()[0].0
    }

    /// The names to choose from, the default first.
    fn ready_made(self) -> &'static [(&'static str, MsgId)] {
        match self {
            Self::FileName => &[
                (DEFAULT_FILE_NAME, MsgId::ChromeDefault),
                (YEAR_FIRST, MsgId::SettingsFilesNameYearFirst),
                (FIRST_AND_LAST, MsgId::SettingsFilesWhichFirstLast),
                (JOURNAL, MsgId::SettingsFilesNameJournal),
                (r#"{{ title truncate="100" }}"#, MsgId::SettingsFilesNameTitle),
                ("{{ citationKey }}", MsgId::SettingsBbtCitationKey),
            ],
            Self::Papers => &[
                ("", MsgId::ChromeDefault),
                (r#"{{ creators max="1" }}"#, MsgId::SettingsFilesNameAuthor),
                (r#"{{ creators max="1" }}/{{ year }}"#, MsgId::SettingsFilesNameAuthorYear),
                ("{{ year }}", MsgId::SettingsFilesNameYear),
                ("{{ collectionPath }}", MsgId::SettingsFilesNameCollection),
            ],
            Self::AiNotes => &[
                (DEFAULT_AGENT_FOLDER, MsgId::ChromeDefault),
                (r#"{{ title truncate="60" }}"#, MsgId::SettingsFilesNameTitle),
                ("{{ citationKey }}", MsgId::SettingsBbtCitationKey),
            ],
        }
    }

    /// A template to copy, for those who write one.
    fn example(self) -> Option<&'static str> {
        match self {
            Self::FileName => Some(
                r#"{{ year }} {{ authors max="1" }}{{ if authorsCount > 1 }}-{{ authors max="-1" }}{{ endif }}"#,
            ),
            Self::Papers => Some(r#"{{ creators max="1" }}/{{ year }}"#),
            Self::AiNotes => None,
        }
    }

    fn of(self, view: &StorageView) -> &str {
        match self {
            Self::FileName => &view.file_pattern,
            Self::Papers => &view.subfolder,
            Self::AiNotes => &view.agent_folder,
        }
    }

    fn patch(self, text: String) -> StoragePatch {
        let text = Some(text);
        match self {
            Self::FileName => StoragePatch { file_pattern: text, ..Default::default() },
            Self::Papers => StoragePatch { subfolder: text, ..Default::default() },
            Self::AiNotes => StoragePatch { agent_folder: text, ..Default::default() },
        }
    }

    /// The name that a template gives. An empty one stands for the default.
    fn name(self, template: &str, names: &PaperNames) -> SharedString {
        let template = if template.is_empty() { self.default() } else { template };
        match self {
            Self::FileName => names.file_name(template).map_or_else(|| tr(MsgId::SettingsFilesKeepsName), Into::into),
            Self::Papers => match names.folders(template) {
                folders if folders.is_empty() => tr(MsgId::SettingsFilesNoSubfolder),
                folders => format!("{folders}/").into(),
            },
            Self::AiNotes => format!("{}/", names.ai_notes(template)).into(),
        }
    }
}

/// How a setting is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// One of the names to choose from.
    ReadyMade,
    Parts,
    Text,
}

struct Field {
    pattern: Pattern,
    mode: Mode,
    parts: Vec<NamePart>,
    /// The focus of each part in the row.
    focus: Vec<FocusHandle>,
    input: Entity<ZnTextInput>,
    example: Option<Entity<ZnTextInput>>,
    /// Whether the help about templates is shown.
    help: bool,
    /// The saved template that the setting showed last.
    saved: String,
    trigger: Rc<Cell<Bounds<Pixels>>>,
}

impl Field {
    /// The template as it is in the window, saved or not.
    fn draft(&self, cx: &gpui::App) -> String {
        match self.mode {
            Mode::ReadyMade => self.saved.clone(),
            Mode::Parts => name_parts::write(&self.parts).trim().to_owned(),
            Mode::Text => self.input.read(cx).text().trim().to_owned(),
        }
    }

    fn show_parts(&mut self, parts: Vec<NamePart>, cx: &mut Context<SettingsView>) {
        self.focus = parts.iter().map(|_| cx.focus_handle()).collect();
        self.parts = parts;
        self.mode = Mode::Parts;
    }

    /// Show what is saved.
    fn adopt(&mut self, saved: &str, cx: &mut Context<SettingsView>) {
        saved.clone_into(&mut self.saved);
        self.input.update(cx, |input, cx| input.set_text(saved, cx));
        self.help = false;
        self.mode = Mode::ReadyMade;
        if !self.pattern.ready_made().iter().any(|(template, _)| *template == saved) {
            match name_parts::read(saved) {
                Ok(parts) => self.show_parts(parts, cx),
                Err(_) => self.mode = Mode::Text,
            }
        }
    }
}

/// What is open above the page.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Names(Pattern),
    Add(Pattern),
    Part(Pattern, usize),
}

impl Open {
    fn pattern(self) -> Pattern {
        match self {
            Self::Names(pattern) | Self::Add(pattern) | Self::Part(pattern, _) => pattern,
        }
    }
}

/// What was read from the library for the examples. It stays until the library or the settings change.
struct Example {
    paper: Option<RelatedItem>,
    names: PaperNames,
}

pub(crate) struct FilePatterns {
    state: Entity<AppState>,
    fields: [Field; 3],
    /// The paper that the person chose for the examples.
    paper: Option<String>,
    example: RefCell<Option<Rc<Example>>>,
    /// The newest paper, with the library and its revision for which it was looked up.
    newest: RefCell<Option<((i64, u64), Option<String>)>>,
    finding: bool,
    find: Entity<ZnTextInput>,
    found: Vec<RelatedItem>,
    open: Option<Open>,
    /// Where the thing is that opened the menu. Pressing it again closes the menu.
    opener: Rc<Cell<Bounds<Pixels>>>,
    menu_focus: FocusHandle,
    panel: PartPanel,
    focus_next: Option<FocusHandle>,
    /// Nothing that opens is taller than the window.
    max_height: Pixels,
    subscriptions: Vec<Subscription>,
    saves_on_blur: bool,
}

impl FilePatterns {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<SettingsView>) -> Self {
        let view = state.read(cx).attachment_storage();
        let mut subscriptions = Vec::new();
        let fields = Pattern::ALL.map(|pattern| {
            let input = cx.new(|cx| {
                ZnTextInput::new("", cx).with_bordered().with_font_size(12.5).with_aria_label(tr(pattern.label()))
            });
            subscriptions.push(cx.subscribe(
                &input,
                move |this, _, event: &TextInputEvent, cx| hot_call(|| {
                    if matches!(event, TextInputEvent::Submit(_)) {
                        this.file_patterns.save(pattern, cx);
                    }
                    cx.notify();
                }),
            ));
            let example = pattern.example().map(|example| {
                cx.new(|cx| {
                    ZnTextInput::new("", cx)
                        .with_value(example)
                        .with_read_only()
                        .with_font_size(12.)
                        .with_aria_label(format!("{} {}", tr(MsgId::SettingsFilesForExample), tr(pattern.label())))
                })
            });
            let mut field = Field {
                pattern,
                mode: Mode::ReadyMade,
                parts: Vec::new(),
                focus: Vec::new(),
                input,
                example,
                help: false,
                saved: String::new(),
                trigger: Rc::default(),
            };
            field.adopt(pattern.of(&view), cx);
            field
        });
        let find = cx.new(|cx| {
            ZnTextInput::new(tr(MsgId::SettingsFilesFindPaper), cx)
                .with_bordered()
                .with_font_size(12.5)
                .with_search_role()
        });
        subscriptions.push(cx.subscribe(&find, |this, _, event: &TextInputEvent, cx| hot_call(|| {
            let patterns = &mut this.file_patterns;
            match event {
                TextInputEvent::Changed(text) => patterns.find_papers(text, cx),
                TextInputEvent::Submit(_) => {
                    if let Some(first) = patterns.found.first().map(|p| p.key.clone()) {
                        patterns.choose_paper(first);
                    }
                }
                TextInputEvent::Cancel => patterns.finding = false,
            }
            cx.notify();
        })));
        Self {
            state,
            fields,
            paper: None,
            example: RefCell::default(),
            newest: RefCell::default(),
            finding: false,
            find,
            found: Vec::new(),
            open: None,
            opener: Rc::default(),
            menu_focus: cx.focus_handle(),
            panel: PartPanel::new(&mut subscriptions, cx),
            focus_next: None,
            max_height: px(440.),
            subscriptions,
            saves_on_blur: false,
        }
    }

    /// Something in the library or in the settings is different now.
    pub(crate) fn library_changed(&mut self) {
        self.example.take();
    }

    /// Show a template that changed elsewhere, such as with "Apply ZotMoov defaults". Otherwise
    /// leaving the field would save the old one again.
    pub(crate) fn before_render(
        &mut self,
        view: &StorageView,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) {
        self.max_height = window.viewport_size().height - px(16.);
        for field in &mut self.fields {
            let now = field.pattern.of(view);
            if field.saved != now {
                field.adopt(now, cx);
                if self.open.is_some_and(|open| open.pattern() == field.pattern) {
                    self.open = None;
                }
            }
        }
        if let Some(focus) = self.focus_next.take() {
            cx.defer_in(window, move |_, window, cx| window.focus(&focus, cx));
        }
        if !self.saves_on_blur {
            self.saves_on_blur = true;
            for field in &self.fields {
                let pattern = field.pattern;
                let focus = field.input.focus_handle(cx);
                self.subscriptions.push(cx.on_blur(&focus, window, move |_, window, cx| {
                    // The window is being drawn now, and would not hear of the change.
                    cx.defer_in(window, move |this, _, cx| this.file_patterns.save(pattern, cx));
                }));
            }
            for input in self.panel.inputs() {
                let focus = input.focus_handle(cx);
                self.subscriptions.push(cx.on_blur(&focus, window, |_, window, cx| {
                    cx.defer_in(window, |this, _, cx| this.file_patterns.save_all(cx));
                }));
            }
        }
    }

    pub(crate) fn save_all(&mut self, cx: &mut Context<SettingsView>) {
        for pattern in Pattern::ALL {
            self.save(pattern, cx);
        }
    }

    /// Close the menus. What was changed in them is saved.
    pub(crate) fn close(&mut self, cx: &mut Context<SettingsView>) {
        self.panel.menu = None;
        if let Some(open) = self.open.take() {
            self.save(open.pattern(), cx);
        }
    }

    /// [`Self::close`], and go back to what opened the menu.
    fn close_and_return(&mut self, cx: &mut Context<SettingsView>) {
        if let Some(Open::Part(pattern, at)) = self.open {
            self.focus_next = self.fields[pattern.index()].focus.get(at).cloned();
        }
        self.close(cx);
        cx.notify();
    }

    fn open(&mut self, open: Open, cx: &mut Context<SettingsView>) {
        let again = self.open == Some(open);
        self.close(cx);
        if !again {
            self.open = Some(open);
            self.focus_next = Some(self.menu_focus.clone());
            if let Open::Part(pattern, at) = open
                && let Some(part) = self.fields[pattern.index()].parts.get(at)
            {
                self.panel.show(part.get(), cx);
            }
        }
        cx.notify();
    }

    /// Save the template as it is in the window, unless it has a mistake, which is shown below it.
    fn save(&mut self, pattern: Pattern, cx: &mut Context<SettingsView>) {
        let field = &self.fields[pattern.index()];
        let text = field.draft(cx);
        if text == field.saved || zn_ui_state::validate_pattern(&text).is_some() {
            return;
        }
        // Another program can have changed it meanwhile. This text was made from the old one.
        let stored = self.state.read(cx).attachment_storage();
        if pattern.of(&stored) != field.saved {
            self.fields[pattern.index()].adopt(pattern.of(&stored), cx);
            self.open = None;
            // So that everything reads the settings again.
            self.state.update(cx, |_, cx| cx.notify());
            return;
        }
        let now = self.store(pattern, text.clone(), cx);
        // An empty field for file names or AI notes stands for the default, which it then shows.
        let field = &mut self.fields[pattern.index()];
        if now == text {
            field.saved = now;
        } else if text.is_empty() {
            field.adopt(&now, cx);
        }
    }

    fn store(&self, pattern: Pattern, text: String, cx: &mut Context<SettingsView>) -> String {
        let view = self.state.update(cx, |s, cx| {
            s.save_attachment_storage(pattern.patch(text), cx);
            s.attachment_storage()
        });
        pattern.of(&view).to_owned()
    }

    /// Use one of the ready-made templates.
    fn choose(&mut self, pattern: Pattern, template: &str, cx: &mut Context<SettingsView>) {
        self.open = None;
        let now = self.store(pattern, template.to_owned(), cx);
        self.fields[pattern.index()].adopt(&now, cx);
        cx.notify();
    }

    /// Show the parts of a template. A template that they cannot show stays text.
    fn use_parts(&mut self, pattern: Pattern, cx: &mut Context<SettingsView>) {
        self.close(cx);
        let field = &mut self.fields[pattern.index()];
        match name_parts::read(&field.draft(cx)) {
            Ok(parts) => field.show_parts(parts, cx),
            Err(_) => {
                field.mode = Mode::Text;
                self.focus_next = Some(field.input.focus_handle(cx));
            }
        }
        self.save(pattern, cx);
        cx.notify();
    }

    fn use_text(&mut self, pattern: Pattern, cx: &mut Context<SettingsView>) {
        self.close(cx);
        let field = &mut self.fields[pattern.index()];
        let text = field.draft(cx);
        field.input.update(cx, |input, cx| input.set_text(text, cx));
        field.mode = Mode::Text;
        self.focus_next = Some(field.input.focus_handle(cx));
        cx.notify();
    }

    fn find_papers(&mut self, text: &str, cx: &Context<SettingsView>) {
        // More than are shown, because notes and files without a paper are left out.
        self.found = self.state.read(cx).search_library_items(text, FOUND_LIMIT * 3);
        self.found.retain(|p| !matches!(p.item_type.as_str(), "note" | "attachment"));
        self.found.truncate(FOUND_LIMIT);
    }

    fn choose_paper(&mut self, key: String) {
        self.paper = Some(key);
        self.example.take();
        self.finding = false;
    }

    /// The paper for the examples: the chosen one, else the selected one, else the newest.
    fn example(&self, view: &StorageView, cx: &Context<SettingsView>) -> Rc<Example> {
        if let Some(example) = &*self.example.borrow() {
            return Rc::clone(example);
        }
        let state = self.state.read(cx);
        let paper = |key: Option<&str>| key.and_then(|key| state.paper_by_key(key));
        let paper = paper(self.paper.as_deref()).or_else(|| paper(state.selected_paper_key())).or_else(|| {
            // This one looks at all papers, so it waits until the list of them changes.
            let now = (state.library_id, state.items_revision);
            let mut newest = self.newest.borrow_mut();
            if newest.as_ref().is_none_or(|(then, _)| *then != now) {
                *newest = Some((now, state.newest_paper().map(|paper| paper.key)));
            }
            paper(newest.as_ref().and_then(|(_, key)| key.as_deref()))
        });
        let names = paper.as_ref().and_then(|paper| state.paper_names(&paper.key, view));
        let example = Rc::new(Example { paper, names: names.unwrap_or_else(PaperNames::sample) });
        *self.example.borrow_mut() = Some(Rc::clone(&example));
        example
    }

    pub(crate) fn render_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        view: &StorageView,
        pane_px: f32,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let example = self.example(view, cx);
        let row = Row { patterns: self, names: &example.names, help: &view.pattern_help, wide: pane_px >= SIDE_BY_SIDE_PX, pane_px, theme };
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .px(px(12.))
            .py(px(10.))
            .child(self.render_paper(example.paper.as_ref(), row.wide, theme, cx));
        if self.finding {
            card = card.child(self.render_found(theme, cx));
        }
        for field in &self.fields {
            card = card.child(row.field(field, cx));
        }
        card = card.child(small(tr(MsgId::SettingsFilesLeavesOut), theme));
        setting_row_block(
            crate::sections::localized_setting_label(meta).as_ref(),
            crate::sections::localized_setting_description(meta).as_deref(),
            last,
            card.into_any_element(),
            theme,
        )
    }

    fn render_paper(
        &self,
        paper: Option<&RelatedItem>,
        wide: bool,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let Some(paper) = paper else {
            return div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .text_start(theme.dir)
                .child(tr(MsgId::SettingsFilesNoPaper));
        };
        let line = div()
            .flex()
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12. * theme.scale))
                    .text_start(theme.dir)
                    .child(paper_line(paper)),
            )
            .child(
                button(
                    "settings-example-paper",
                    tr(MsgId::SettingsChangeEllipsis),
                    None,
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .debug_selector(|| "settings-example-paper".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    let patterns = &mut this.file_patterns;
                    patterns.finding = !patterns.finding;
                    if patterns.finding {
                        patterns.found.clear();
                        patterns.find.update(cx, |find, cx| {
                            find.set_placeholder(tr(MsgId::SettingsFilesFindPaper), cx);
                            find.set_text("", cx);
                        });
                        window.focus(&patterns.find.focus_handle(cx), cx);
                    }
                    cx.notify();
                })),
            );
        labelled(tr(MsgId::SettingsFilesExamplePaper), line, wide, theme)
    }

    fn render_found(&self, theme: &ThemeTokens, cx: &mut Context<SettingsView>) -> Div {
        let hover = with_alpha(theme.foreground, 0.06);
        let mut list = div().flex().flex_col().gap(px(2.)).child(self.find.clone());
        for (index, paper) in self.found.iter().enumerate() {
            let key = paper.key.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("settings-found-paper-{index}")))
                    .debug_selector(move || format!("settings-found-paper-{index}"))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(theme.radius_sm))
                    .truncate()
                    .text_size(px(12. * theme.scale))
                    .text_start(theme.dir)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(paper_line(paper))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.file_patterns.choose_paper(key.clone());
                        cx.notify();
                    })),
            );
        }
        if self.found.is_empty() && !self.find.read(cx).text().trim().is_empty() {
            list = list.child(
                div()
                    .px(px(8.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .text_start(theme.dir)
                    .child(tr(MsgId::ItemPaneNoMatchingItems)),
            );
        }
        list
    }
}

fn paper_line(paper: &RelatedItem) -> String {
    let year = paper.year.filter(|y| *y != 0).map(|y| y.to_string());
    let who = [Some(paper.creators_summary.clone()), year]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    [who, paper.title.clone()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A label with what belongs to it at its side, or below it in a narrow window.
fn labelled(label: SharedString, content: Div, wide: bool, theme: &ThemeTokens) -> Div {
    let label = div()
        .flex()
        .flex_row_dir(theme.dir)
        .items_center()
        .flex_none()
        .text_size(px(12. * theme.scale))
        .text_color(theme.muted_foreground)
        .text_start(theme.dir)
        .child(div().min_w_0().child(label));
    if wide {
        let label = label.min_h(px(theme.fixed_height(30.))).w(px(LABEL_WIDTH));
        div().flex().flex_row_dir(theme.dir).items_start().gap(px(8.)).w_full().child(label).child(content.flex_1().min_w_0())
    } else {
        div().flex().flex_col().gap(px(4.)).w_full().child(label.w_full()).child(content.w_full().min_w_0())
    }
}

fn small(text: SharedString, theme: &ThemeTokens) -> Div {
    div().text_size(px(11. * theme.scale)).text_color(theme.muted_foreground).text_start(theme.dir).child(text)
}

/// A mistake in red.
fn mistake(text: SharedString, theme: &ThemeTokens) -> Div {
    div()
        .text_size(px(11.5 * theme.scale))
        .text_color(theme.destructive)
        .text_start(theme.dir)
        .debug_selector({
            let text = text.clone();
            move || format!("pattern-mistake {text}")
        })
        .child(text)
}

/// Writes down where the element around it is.
fn measured(place: &Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement + use<> {
    let place = Rc::clone(place);
    canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
}

/// A layer that hangs below the element around it, at its start, above the rest of the page.
fn below(layer: impl IntoElement, theme: &ThemeTokens) -> Div {
    let anchor = if theme.dir == zn_ui_theme::Dir::Rtl { Anchor::TopRight } else { Anchor::TopLeft };
    div().absolute().top(relative(1.)).pt(px(4.)).inset_s(theme.dir, px(0.)).child(deferred(
        anchored().anchor(anchor).snap_to_window_with_margin(px(8.)).child(layer),
    ))
}

/// A small text that does something.
fn link(id: String, symbol: &'static str, label: MsgId, theme: &ThemeTokens) -> Stateful<Div> {
    let (ring, fg, selector) = (focus_ring_shadows(theme), theme.foreground, id.clone());
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector)
        .tab_index(0)
        .role(gpui::Role::Button)
        .aria_label(tr(label))
        .flex()
        .flex_row_dir(theme.dir)
        .flex_none()
        .items_center()
        .gap(px(5.))
        .rounded(px(theme.radius_sm))
        .cursor_pointer()
        .text_size(px(11.5 * theme.scale))
        .text_color(theme.muted_foreground)
        .hover(move |s| s.text_color(fg))
        .focus_visible(move |s| s.shadow(ring))
        .child(icon(symbol, 12., theme.muted_foreground))
        .child(tr(label))
}

/// Up and down go through a menu, and Escape closes it.
fn menu_keys(this: &mut SettingsView, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<SettingsView>) {
    let keys = &event.keystroke;
    if keys.modifiers.modified() {
        return;
    }
    match keys.key.as_str() {
        "down" => window.focus_next(cx),
        "up" => window.focus_prev(cx),
        "escape" => this.file_patterns.close_and_return(cx),
        _ => return,
    }
    cx.stop_propagation();
}

/// What the settings need to draw themselves.
struct Row<'a> {
    patterns: &'a FilePatterns,
    names: &'a PaperNames,
    help: &'a str,
    wide: bool,
    pane_px: f32,
    theme: &'a ThemeTokens,
}

impl Row<'_> {
    fn field(&self, field: &Field, cx: &mut Context<SettingsView>) -> Div {
        let (theme, pattern) = (self.theme, field.pattern);
        let draft = field.draft(cx);
        let wrong = zn_ui_state::validate_pattern(&draft);
        // With a mistake, the name is still the saved one.
        let name = pattern.name(if wrong.is_some() { &field.saved } else { &draft }, self.names);
        let mut block = div().flex().flex_col().gap(px(8.)).child(self.name(field, name, cx));
        match field.mode {
            Mode::ReadyMade => {}
            Mode::Parts => block = block.child(self.parts(field, cx)),
            Mode::Text => block = block.child(field.input.clone()),
        }
        if let Some(reason) = &wrong {
            block = block.child(mistake(tr_args(MsgId::SettingsFilesPatternNotSaved, &[("reason", reason.as_str())]), theme));
        }
        if field.mode == Mode::Text {
            block = block.children(field.example.as_ref().map(|example| self.example(example)));
            if let Some(why) = name_parts::read(&draft).err().filter(|_| wrong.is_none()) {
                block = block.child(self.only_text(&why));
            }
            if field.help {
                block = block.child(small(self.help.to_owned().into(), theme));
            }
        }
        if field.mode != Mode::ReadyMade {
            block = block.child(self.links(field, &draft, cx));
        }
        labelled(tr(pattern.label()), block, self.wide, theme)
    }

    /// The name that the setting gives, which opens the list of names.
    fn name(&self, field: &Field, name: SharedString, cx: &mut Context<SettingsView>) -> Div {
        let (theme, pattern) = (self.theme, field.pattern);
        let id = format!("file-pattern-{}", pattern.index());
        let is_open = self.patterns.open == Some(Open::Names(pattern));
        let own = field.mode != Mode::ReadyMade;
        let trigger = dropdown_trigger(id.clone(), format!("{}: {name}", tr(pattern.label())).into(), is_open, theme)
            .relative()
            .w_full()
            .min_h(px(theme.fixed_height(28.)))
            .py(px(4.))
            .on_click(cx.listener(move |this, _, _, cx| this.file_patterns.open(Open::Names(pattern), cx)))
            .child(measured(&field.trigger))
            .when(is_open, |d| d.child(measured(&self.patterns.opener)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.foreground)
                    .text_start(theme.dir)
                    .debug_selector({
                        let name = name.clone();
                        move || format!("pattern-result {name}")
                    })
                    .child(name),
            )
            .when(own, |d| d.child(small(tr(MsgId::SettingsFilesOwnFormat), theme).flex_none()))
            .child(icon("chevrons-up-down", 14., theme.muted_foreground));
        let list = is_open.then(|| below(self.list(field, &id, cx), theme));
        div().relative().w_full().child(trigger).children(list)
    }

    fn list(&self, field: &Field, id: &str, cx: &mut Context<SettingsView>) -> AnyElement {
        let (theme, pattern) = (self.theme, field.pattern);
        let option = |at: usize| SharedString::from(format!("{id}-opt-{at}"));
        let names = pattern.ready_made();
        let mut menu = self.menu(id, cx).w((field.trigger.get().size.width + px(2.)).max(px(220.)));
        for (at, &(template, hint)) in names.iter().enumerate() {
            let active = field.mode == Mode::ReadyMade && field.saved == template;
            menu = menu.child(
                dropdown_option(option(at), pattern.name(template, self.names), Some(tr(hint)), active, theme).on_click(
                    cx.listener(move |this, _, _, cx| this.file_patterns.choose(pattern, template, cx)),
                ),
            );
        }
        let (own, hint) = (tr(MsgId::SettingsFilesOwnFormatNew), tr(MsgId::SettingsFilesOwnFormatHint));
        menu.child(divider(theme).my(px(3.)))
            .child(
                dropdown_option_with(option(names.len()), own, Some(hint), Some("sliders-horizontal"), field.mode != Mode::ReadyMade, theme).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let patterns = &mut this.file_patterns;
                        if patterns.fields[pattern.index()].mode == Mode::ReadyMade {
                            patterns.use_parts(pattern, cx);
                        } else {
                            patterns.close(cx);
                            cx.notify();
                        }
                    }),
                ),
            )
            .into_any_element()
    }

    /// The box of a menu that closes when one presses a mouse button beside it.
    fn menu(&self, id: &str, cx: &mut Context<SettingsView>) -> Stateful<Div> {
        dropdown_menu(id, self.theme)
            .max_h(self.patterns.max_height.min(px(440.)))
            .tab_group()
            .track_focus(&self.patterns.menu_focus)
            .on_key_down(cx.listener(menu_keys))
            .on_mouse_down_out(self.closes_outside(cx))
    }

    fn closes_outside(&self, cx: &Context<SettingsView>) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
        let opener = Rc::clone(&self.patterns.opener);
        cx.listener(move |this, press: &MouseDownEvent, _, cx| {
            let patterns = &mut this.file_patterns;
            if !opener.get().contains(&press.position) && !patterns.panel.menu_contains(press.position) {
                patterns.close(cx);
                cx.notify();
            }
        })
    }

    /// A template to copy.
    fn example(&self, example: &Entity<ZnTextInput>) -> Div {
        let theme = self.theme;
        div()
            .flex()
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(tr(MsgId::SettingsFilesForExample)),
            )
            .child(div().flex_1().min_w_0().child(example.clone()))
    }

    /// Why there are no parts.
    fn only_text(&self, why: &TextOnly) -> Div {
        let theme = self.theme;
        let text = match why {
            TextOnly::Condition => tr(MsgId::SettingsFilesOnlyTextCondition),
            TextOnly::Option(option) => tr_args(MsgId::SettingsFilesOnlyTextOption, &[("option", option.as_str())]),
            TextOnly::Older => tr(MsgId::SettingsFilesOnlyTextOlder),
            TextOnly::Other => tr(MsgId::SettingsFilesOnlyTextOther),
        };
        div()
            .flex()
            .flex_row_dir(theme.dir)
            .items_start()
            .gap(px(7.))
            .debug_selector(|| "pattern-only-text".into())
            .child(div().pt(px(2.)).child(icon("info", 14., theme.muted_foreground)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12. * theme.scale))
                    .text_start(theme.dir)
                    .child(text),
            )
    }

    fn links(&self, field: &Field, draft: &str, cx: &mut Context<SettingsView>) -> Div {
        let (theme, pattern) = (self.theme, field.pattern);
        let id = |name: &str| format!("pattern-{name}-{}", pattern.index());
        let mut links = div().flex().flex_row_dir(theme.dir).flex_wrap().gap_x(px(16.)).gap_y(px(4.));
        if field.mode == Mode::Parts {
            links = links.child(
                link(id("text"), "pencil", MsgId::SettingsFilesEditAsText, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.file_patterns.use_text(pattern, cx))),
            );
        } else {
            if name_parts::read(draft).is_ok() {
                links = links.child(
                    link(id("parts"), "sliders-horizontal", MsgId::SettingsFilesShowParts, theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.file_patterns.use_parts(pattern, cx))),
                );
            }
            links = links.child(link(id("help"), "circle-help", MsgId::SettingsFilesTextHelp, theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    let help = &mut this.file_patterns.fields[pattern.index()].help;
                    *help = !*help;
                    cx.notify();
                },
            )));
        }
        links.child(link(id("default"), "rotate-ccw", MsgId::SettingsFilesBackToDefault, theme).on_click(
            cx.listener(move |this, _, _, cx| this.file_patterns.choose(pattern, pattern.default(), cx)),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ready_made_name_can_be_changed_part_by_part() {
        let names = PaperNames::sample();
        let mut shown = Vec::new();
        for pattern in Pattern::ALL {
            for (template, _) in pattern.ready_made() {
                let parts = name_parts::read(template).unwrap_or_else(|why| panic!("{template}: {why:?}"));
                assert_eq!(name_parts::write(&parts), *template);
                shown.push(pattern.name(template, &names).to_string());
            }
        }
        assert_eq!(
            shown,
            [
                "Smith et al. - 2026 - Quiet rooms.pdf",
                "2026 - Smith et al. - Quiet rooms.pdf",
                "2026 Smith-Jones.pdf",
                "Phys. Rev. A 2026 114 Smith.pdf",
                "Quiet rooms.pdf",
                "smith2026quiet.pdf",
                "No subfolder",
                "Smith/",
                "Smith/2026/",
                "2026/",
                "Physics/",
                "AGENTS Smith 2026 Quiet rooms/",
                "Quiet rooms/",
                "smith2026quiet/",
            ]
        );
    }
}

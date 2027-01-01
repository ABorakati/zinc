//! Settings > Files > the patterns for file names and subfolders. Below each pattern is the name
//! that it gives to a paper of the library.

use gpui::{
    AnyElement, AppContext, Context, Div, Entity, Focusable, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use zn_i18n::MsgId;
use zn_ui_state::{AppState, DEFAULT_AGENT_FOLDER, PatternExamples, RelatedItem, StoragePatch, StorageView};
use zn_ui_theme::{
    ButtonVariant, LogicalStyled, TextInputEvent, ThemeTokens, ZnTextInput, button, hot_call,
    tr, tr_args, with_alpha,
};

use crate::controls::setting_row_block;
use crate::sections::SettingMeta;
use crate::view::SettingsView;

const LABEL_WIDTH: f32 = 150.;
const FOUND_LIMIT: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pattern {
    FileName,
    Papers,
    AiNotes,
}

impl Pattern {
    const ALL: [Self; 3] = [Self::FileName, Self::Papers, Self::AiNotes];

    fn label(self) -> MsgId {
        match self {
            Self::FileName => MsgId::SettingsRowFileName,
            Self::Papers => MsgId::SettingsRowSubfolder,
            Self::AiNotes => MsgId::SettingsRowAgentFolder,
        }
    }

    fn example(self) -> &'static str {
        match self {
            Self::FileName => "{%a - }{%y}{ - %t}",
            Self::Papers => "{%a}/{%y}",
            Self::AiNotes => DEFAULT_AGENT_FOLDER,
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
}

struct Field {
    pattern: Pattern,
    input: Entity<ZnTextInput>,
    example: Entity<ZnTextInput>,
    /// The saved pattern that the field showed last.
    saved: String,
}

pub(crate) struct FilePatterns {
    state: Entity<AppState>,
    fields: [Field; 3],
    /// The paper that the person chose for the examples.
    paper: Option<String>,
    finding: bool,
    find: Entity<ZnTextInput>,
    found: Vec<RelatedItem>,
    subscriptions: Vec<Subscription>,
    saves_on_blur: bool,
}

impl FilePatterns {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<SettingsView>) -> Self {
        let view = state.read(cx).attachment_storage();
        let mut subscriptions = Vec::new();
        let fields = Pattern::ALL.map(|pattern| {
            let saved = pattern.of(&view).to_owned();
            let input = cx.new(|cx| {
                ZnTextInput::new("", cx)
                    .with_value(saved.clone())
                    .with_bordered()
                    .with_font_size(12.5)
                    .with_aria_label(tr(pattern.label()))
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
            let example = cx.new(|cx| {
                ZnTextInput::new("", cx)
                    .with_value(pattern.example())
                    .with_read_only()
                    .with_font_size(12.)
                    .with_aria_label(format!("{} {}", tr(MsgId::SettingsFilesForExample), tr(pattern.label())))
            });
            Field { pattern, input, example, saved }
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
                        patterns.choose(first);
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
            finding: false,
            find,
            found: Vec::new(),
            subscriptions,
            saves_on_blur: false,
        }
    }

    /// Show a pattern that changed elsewhere, such as with "Apply ZotMoov defaults". Otherwise
    /// leaving the field would save the old one again.
    pub(crate) fn before_render(
        &mut self,
        view: &StorageView,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) {
        for field in &mut self.fields {
            let now = field.pattern.of(view);
            if field.saved != now {
                field.saved = now.to_owned();
                field.input.update(cx, |input, cx| input.set_text(now, cx));
            }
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
        }
    }

    pub(crate) fn save_all(&mut self, cx: &mut Context<SettingsView>) {
        for pattern in Pattern::ALL {
            self.save(pattern, cx);
        }
    }

    /// Save the pattern in the field, unless it has a mistake, which is shown below the field.
    fn save(&mut self, pattern: Pattern, cx: &mut Context<SettingsView>) {
        let Some(field) = self.fields.iter_mut().find(|f| f.pattern == pattern) else {
            return;
        };
        let text = field.input.read(cx).text().trim().to_owned();
        if text == field.saved || zn_ui_state::validate_pattern(&text).is_some() {
            return;
        }
        let view = self.state.update(cx, |s, cx| {
            s.save_attachment_storage(pattern.patch(text.clone()), cx);
            s.attachment_storage()
        });
        let now = pattern.of(&view);
        // An empty field for AI notes stands for the default, which it then shows.
        if now == text || text.is_empty() {
            field.saved = now.to_owned();
            if now != text {
                field.input.update(cx, |input, cx| input.set_text(now, cx));
            }
        }
    }

    fn find_papers(&mut self, text: &str, cx: &Context<SettingsView>) {
        // More than are shown, because notes and files without a paper are left out.
        self.found = self.state.read(cx).search_library_items(text, FOUND_LIMIT * 3);
        self.found.retain(|p| !matches!(p.item_type.as_str(), "note" | "attachment"));
        self.found.truncate(FOUND_LIMIT);
    }

    fn choose(&mut self, key: String) {
        self.paper = Some(key);
        self.finding = false;
    }

    /// The paper for the examples: the chosen one, else the selected one, else the newest.
    fn example_paper(&self, cx: &Context<SettingsView>) -> Option<RelatedItem> {
        let state = self.state.read(cx);
        let paper = |key: Option<&str>| key.and_then(|key| state.paper_by_key(key));
        paper(self.paper.as_deref())
            .or_else(|| paper(state.selected_paper_key()))
            .or_else(|| state.newest_paper())
    }

    pub(crate) fn render_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        view: &StorageView,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let paper = self.example_paper(cx);
        let drafts = self.fields.iter().fold(view.clone(), |mut drafts, field| {
            let text = field.input.read(cx).text().trim().to_owned();
            if zn_ui_state::validate_pattern(&text).is_some() {
                return drafts;
            }
            match field.pattern {
                Pattern::FileName => drafts.file_pattern = text,
                Pattern::Papers => drafts.subfolder = text,
                Pattern::AiNotes if text.is_empty() => drafts.agent_folder = DEFAULT_AGENT_FOLDER.to_owned(),
                Pattern::AiNotes => drafts.agent_folder = text,
            }
            drafts
        });
        let examples = paper
            .as_ref()
            .and_then(|p| self.state.read(cx).pattern_examples(&p.key, &drafts));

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
            .child(self.render_paper(paper.as_ref(), theme, cx));
        if self.finding {
            card = card.child(self.render_found(theme, cx));
        }
        for field in &self.fields {
            card = card.child(render_field(field, examples.as_ref(), theme, cx));
        }
        card = card.child(
            div()
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .text_start(theme.dir)
                .child(view.pattern_help.clone()),
        );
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
        labelled(tr(MsgId::SettingsFilesExamplePaper), theme)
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
            )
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
                        this.file_patterns.choose(key.clone());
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

fn labelled(label: SharedString, theme: &ThemeTokens) -> Div {
    div().flex().flex_row_dir(theme.dir).items_center().gap(px(8.)).w_full().child(
        div()
            .flex()
            .items_center()
            .min_h(px(30.))
            .w(px(LABEL_WIDTH))
            .flex_none()
            .text_size(px(12. * theme.scale))
            .text_color(theme.muted_foreground)
            .text_start(theme.dir)
            .child(label),
    )
}

fn render_field(
    field: &Field,
    examples: Option<&PatternExamples>,
    theme: &ThemeTokens,
    cx: &Context<SettingsView>,
) -> AnyElement {
    let (result, mistake) = match zn_ui_state::validate_pattern(field.input.read(cx).text()) {
        Some(reason) => {
            let text = tr_args(MsgId::SettingsFilesPatternNotSaved, &[("reason", reason.as_str())]);
            (Some(text), true)
        }
        None => (
            examples.map(|e| match field.pattern {
                Pattern::FileName => e.file_name.clone().map_or_else(|| tr(MsgId::SettingsFilesKeepsName), Into::into),
                Pattern::Papers if e.subfolder.is_empty() => tr(MsgId::SettingsFilesNoSubfolder),
                Pattern::Papers => format!("{}/", e.subfolder).into(),
                Pattern::AiNotes => e.ai_notes.clone().into(),
            }),
            false,
        ),
    };
    let example = div()
        .flex()
        .flex_row_dir(theme.dir)
        .items_center()
        .gap(px(4.))
        .flex_1()
        .min_w(px(210.))
        .child(
            div()
                .flex_none()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(tr(MsgId::SettingsFilesForExample)),
        )
        .child(div().flex_1().min_w_0().child(field.example.clone()));
    // In a narrow window the example goes below the field.
    let row = labelled(tr(field.pattern.label()), theme).items_start().child(
        div()
            .flex()
            .flex_row_dir(theme.dir)
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(180.))
                    .max_w(px(320.))
                    .child(field.input.clone()),
            )
            .child(example),
    );
    let mut block = div().flex().flex_col().gap(px(3.)).w_full().child(row);
    if let Some(result) = result {
        block = block.child(
            div()
                .flex()
                .flex_row_dir(theme.dir)
                .gap(px(8.))
                .child(div().w(px(LABEL_WIDTH)).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(if mistake { theme.destructive } else { theme.foreground })
                        .text_start(theme.dir)
                        .debug_selector({
                            let result = result.clone();
                            move || format!("pattern-result {result}")
                        })
                        .child(result),
                ),
        );
    }
    block.into_any_element()
}

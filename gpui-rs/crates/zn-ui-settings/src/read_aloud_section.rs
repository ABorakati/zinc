//! Settings > Read Aloud: the voice and speed, what is read (equations, chemistry, citations,
//! references, links, pronunciations), what the reader shows while reading, and the online and
//! server voices (OpenAI, Azure Speech, Speechify, Kokoro, any OpenAI-compatible server).
//!
//! The settings live in `zn_ui_state::read_aloud`; this file draws them.

use std::collections::HashMap;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{
    AppContext, Context, Div, Entity, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription, div, px,
};
use zn_i18n::MsgId;
use zn_ui_state::read_aloud::{
    self as ra, MathReading, ProviderKind, Replacement, SpeechEvent, Speaker,
};
use zn_ui_state::{AppState, ToastKind};
use zn_ui_theme::rtl::{DirExt, LogicalStyled};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button, icon, spinner,
    toggle_switch, tr, tr_args, tr_plural,
};

use crate::controls::{
    BadgeTone, choice_dropdown_list, segmented, setting_row, setting_row_block, status_badge,
};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

/// Speeds offered in Settings (the reader's bar also steps between them).
const SPEEDS: &[(f32, &str)] = &[
    (0.75, "0.75\u{d7}"),
    (1.0, "1\u{d7}"),
    (1.25, "1.25\u{d7}"),
    (1.5, "1.5\u{d7}"),
    (1.75, "1.75\u{d7}"),
    (2.0, "2\u{d7}"),
];

/// The text boxes of one provider.
struct ProviderInputs {
    kind: ProviderKind,
    address: Entity<ZnTextInput>,
    region: Entity<ZnTextInput>,
    model: Entity<ZnTextInput>,
    voices: Entity<ZnTextInput>,
    key: Entity<ZnTextInput>,
}

/// The outcome of a provider's Test button.
#[derive(Clone)]
enum TestState {
    Running,
    #[cfg(not(target_arch = "wasm32"))]
    Passed(String),
    Failed(String),
}

/// The state of this page that is not a saved setting.
pub(crate) struct ReadAloudUi {
    state: Entity<AppState>,
    providers: Vec<ProviderInputs>,
    find_input: Entity<ZnTextInput>,
    say_input: Entity<ZnTextInput>,
    new_regex: bool,
    new_match_case: bool,
    /// The voice menu that is open: provider, language or voice.
    open_menu: Option<&'static str>,
    tests: HashMap<ProviderKind, TestState>,
    _subs: Vec<Subscription>,
}

fn make_input(
    cx: &mut Context<SettingsView>,
    placeholder: impl Into<SharedString>,
    value: String,
) -> Entity<ZnTextInput> {
    let placeholder: SharedString = placeholder.into();
    cx.new(|cx| {
        ZnTextInput::new(placeholder, cx)
            .with_value(value)
            .with_bordered()
            .with_font_size(12.5)
    })
}

fn address_placeholder(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Compatible => "http://localhost:1234/v1",
        k => k.default_address(),
    }
}

fn model_placeholder(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Compatible => "tts-1",
        k => k.default_model(),
    }
}

fn voices_placeholder(kind: ProviderKind) -> SharedString {
    match kind {
        ProviderKind::Kokoro => tr(MsgId::SettingsRaVoicePhKokoro),
        ProviderKind::Compatible => tr(MsgId::SettingsRaVoicePhCompat),
        ProviderKind::OpenAi => tr(MsgId::SettingsRaVoicePhOpenAi),
        _ => SharedString::new_static(""),
    }
}

impl ReadAloudUi {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<SettingsView>) -> Self {
        let prefs = state.read(cx).read_aloud.clone();
        let mut subs = Vec::new();
        let mut providers = Vec::new();
        for kind in ProviderKind::CONFIGURABLE {
            let saved = prefs.providers.get(kind).cloned().unwrap_or_default();
            let inputs = ProviderInputs {
                kind,
                address: make_input(cx, address_placeholder(kind), saved.address.clone()),
                region: make_input(cx, "westeurope", saved.region.clone()),
                model: make_input(cx, model_placeholder(kind), saved.model.clone()),
                voices: make_input(cx, voices_placeholder(kind), saved.voices.clone()),
                key: make_input(cx, tr(MsgId::SettingsRaPasteApiKey), String::new()),
            };
            for input in [&inputs.address, &inputs.region, &inputs.model, &inputs.voices] {
                subs.push(cx.subscribe(input, move |this, _, event: &TextInputEvent, cx| {
                    match event {
                        TextInputEvent::Submit(_) => this.read_aloud.save_provider(kind, cx),
                        TextInputEvent::Cancel => this.read_aloud.revert_provider(kind, cx),
                        TextInputEvent::Changed(_) => {}
                    }
                    cx.notify();
                }));
            }
            subs.push(cx.subscribe(&inputs.key, move |this, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Submit(_) = event {
                    this.read_aloud.save_key(kind, cx);
                }
                cx.notify();
            }));
            providers.push(inputs);
        }
        let find_input = make_input(cx, tr(MsgId::SettingsRaWrittenAsPh), String::new());
        let say_input = make_input(cx, tr(MsgId::SettingsRaSaidAsPh), String::new());
        for input in [&find_input, &say_input] {
            subs.push(cx.subscribe(input, |this, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Submit(_) = event {
                    this.read_aloud.add_replacement(cx);
                }
                cx.notify();
            }));
        }
        Self {
            state,
            providers,
            find_input,
            say_input,
            new_regex: false,
            new_match_case: false,
            open_menu: None,
            tests: HashMap::new(),
            _subs: subs,
        }
    }

    fn inputs(&self, kind: ProviderKind) -> Option<&ProviderInputs> {
        self.providers.iter().find(|p| p.kind == kind)
    }

    /// The provider's settings with the text boxes as typed (and its saved key).
    fn draft(&self, kind: ProviderKind, cx: &Context<SettingsView>) -> zn_tts::ProviderSettings {
        let mut s = self
            .state
            .read(cx)
            .read_aloud
            .providers
            .get(kind)
            .cloned()
            .unwrap_or_default();
        if let Some(i) = self.inputs(kind) {
            s.address = i.address.read(cx).text().trim().to_owned();
            s.region = i.region.read(cx).text().trim().to_owned();
            s.model = i.model.read(cx).text().trim().to_owned();
            s.voices = i.voices.read(cx).text().trim().to_owned();
        }
        s
    }

    fn provider_dirty(&self, kind: ProviderKind, cx: &Context<SettingsView>) -> bool {
        let saved = self.state.read(cx).read_aloud.providers.get(kind).cloned();
        saved.is_some_and(|saved| saved != self.draft(kind, cx))
    }

    fn save_provider(&mut self, kind: ProviderKind, cx: &mut Context<SettingsView>) {
        let draft = self.draft(kind, cx);
        self.tests.remove(&kind);
        self.state.update(cx, |s, cx| {
            s.update_read_aloud(cx, |r| {
                if let Some(p) = r.providers.get_mut(kind) {
                    p.address = draft.address;
                    p.region = draft.region;
                    p.model = draft.model;
                    p.voices = draft.voices;
                }
            });
        });
    }

    fn revert_provider(&mut self, kind: ProviderKind, cx: &mut Context<SettingsView>) {
        let saved = self
            .state
            .read(cx)
            .read_aloud
            .providers
            .get(kind)
            .cloned()
            .unwrap_or_default();
        if let Some(i) = self.inputs(kind) {
            let pairs = [
                (i.address.clone(), saved.address),
                (i.region.clone(), saved.region),
                (i.model.clone(), saved.model),
                (i.voices.clone(), saved.voices),
            ];
            for (input, value) in pairs {
                input.update(cx, |inp, cx| inp.set_text(value, cx));
            }
        }
    }

    fn save_key(&mut self, kind: ProviderKind, cx: &mut Context<SettingsView>) {
        let Some(input) = self.inputs(kind).map(|i| i.key.clone()) else {
            return;
        };
        let key = input.read(cx).text().trim().to_owned();
        if key.is_empty() {
            return;
        }
        // The key is a secret: the box is cleared as soon as the key is saved.
        input.update(cx, |inp, cx| inp.set_text("", cx));
        self.tests.remove(&kind);
        self.state.update(cx, |s, cx| {
            match s.set_read_aloud_key(kind, &key, cx) {
                Ok(()) => s.toast(
                    tr_args(MsgId::SettingsRaKeySaved, &[("provider", ra::provider_label(kind).as_str())]),
                    Some(tr(MsgId::SettingsRaKeyKeychain).to_string()),
                    ToastKind::Success,
                    cx,
                ),
                Err(e) => s.toast(tr(MsgId::SettingsRaKeySaveErr), Some(e), ToastKind::Error, cx),
            }
        });
    }

    fn remove_key(&mut self, kind: ProviderKind, cx: &mut Context<SettingsView>) {
        self.tests.remove(&kind);
        self.state.update(cx, |s, cx| {
            if let Err(e) = s.set_read_aloud_key(kind, "", cx) {
                s.toast(tr(MsgId::SettingsRaKeyRemoveErr), Some(e), ToastKind::Error, cx);
            }
        });
    }

    fn test_provider(&mut self, kind: ProviderKind, cx: &mut Context<SettingsView>) {
        let settings = self.draft(kind, cx);
        if let Some(missing) = settings.missing_kind(kind) {
            self.tests
                .insert(kind, TestState::Failed(ra::missing_setting_label(missing).to_string()));
            cx.notify();
            return;
        }
        self.tests.insert(kind, TestState::Running);
        cx.notify();
        #[cfg(not(target_arch = "wasm32"))]
        cx.spawn(async move |this: WeakEntity<SettingsView>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { zn_tts::providers::check(kind, &settings) })
                .await;
            let _ = this.update(cx, |view, cx| {
                let outcome = match result {
                    Ok(msg) => TestState::Passed(msg),
                    Err(e) => TestState::Failed(e.to_string()),
                };
                view.read_aloud.tests.insert(kind, outcome);
                cx.notify();
            });
        })
        .detach();
        #[cfg(target_arch = "wasm32")]
        self.tests.insert(
            kind,
            TestState::Failed(tr(MsgId::SettingsRaBrowserUnavailable).to_string()),
        );
    }

    fn add_replacement(&mut self, cx: &mut Context<SettingsView>) {
        let find = self.find_input.read(cx).text().to_owned();
        let say = self.say_input.read(cx).text().trim().to_owned();
        if find.trim().is_empty() {
            return;
        }
        let rule = Replacement {
            find: if self.new_regex { find } else { find.trim().to_owned() },
            say,
            regex: self.new_regex,
            match_case: self.new_match_case,
            whole_word: true,
        };
        if let Err(why) = rule.compile() {
            self.state.update(cx, |s, cx| {
                s.toast(tr(MsgId::SettingsRaPronunciationErr), Some(why), ToastKind::Error, cx);
            });
            return;
        }
        self.find_input.update(cx, |i, cx| i.set_text("", cx));
        self.say_input.update(cx, |i, cx| i.set_text("", cx));
        self.state.update(cx, |s, cx| {
            s.update_read_aloud(cx, |r| r.replacements.push(rule));
        });
    }

    /// Play a short sample with the chosen voice and speed.
    fn play_sample(&mut self, cx: &mut Context<SettingsView>) {
        let owner = cx.entity().entity_id();
        let (voice, prefs) = {
            let st = self.state.read(cx);
            (st.read_aloud_voice(), st.read_aloud.clone())
        };
        let Some(voice) = voice else {
            self.state.update(cx, |s, cx| {
                s.toast(
                    tr(MsgId::SettingsRaNoVoiceTitle),
                    Some(tr(MsgId::SettingsRaNoVoiceBody).to_string()),
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        };
        let text = ra::sample_speech(&prefs);
        let started = {
            let player = ra::player(cx);
            player.claim(owner);
            let utterance = player.next_utterance();
            player.speaker.set_volume(prefs.volume);
            player
                .speaker
                .speak(utterance, &text, &voice, prefs.speed, &prefs.providers)
                .map(|()| utterance)
        };
        let utterance = match started {
            Ok(u) => u,
            Err(e) => {
                self.state.update(cx, |s, cx| {
                    s.toast(tr(MsgId::SettingsRaSampleErr), Some(e.to_string()), ToastKind::Error, cx);
                });
                return;
            }
        };
        // Report a voice that fails (a wrong key, a server that is not running).
        let state = self.state.clone();
        cx.spawn(async move |_this, cx| {
            for _ in 0..600 {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let done = cx.update(|cx| {
                    let player = ra::player(cx);
                    if player.owner != Some(owner) {
                        return true;
                    }
                    for event in player.speaker.poll() {
                        match event {
                            SpeechEvent::Failed { utterance: u, message } if u == utterance => {
                                state.update(cx, |s, cx| {
                                    s.toast(
                                        tr(MsgId::SettingsRaSampleErr),
                                        Some(message),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                                return true;
                            }
                            SpeechEvent::Finished { utterance: u } if u == utterance => {
                                return true;
                            }
                            _ => {}
                        }
                    }
                    false
                });
                if done {
                    break;
                }
            }
        })
        .detach();
    }
}

/// Draws one row of this page (every setting id starting with `read_aloud.`).
pub(crate) fn render_row(
    ui: &ReadAloudUi,
    meta: &'static SettingMeta,
    last: bool,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let state = ui.state.clone();
    let prefs = state.read(cx).read_aloud.clone();
    match meta.id {
        "read_aloud.voice" => voice_row(ui, meta, last, theme, cx),
        "read_aloud.speed" => {
            let st = state.clone();
            let ctrl = segmented(
                "settings-read-aloud-speed",
                prefs.speed,
                SPEEDS,
                theme,
                move |v, _window, cx| {
                    st.update(cx, |s, cx| s.update_read_aloud(cx, |r| r.speed = v));
                },
            )
            .into_any_element();
            setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
        }
        "read_aloud.math" => {
            let st = state.clone();
            let lbl_read = tr(MsgId::SettingsRaMathRead);
            let lbl_eq = tr(MsgId::SettingsRaMathAnnounce);
            let lbl_skip = tr(MsgId::ChromeSkipBtn);
            let ctrl = segmented(
                "settings-read-aloud-math",
                prefs.math,
                &[
                    (MathReading::Read, lbl_read.as_ref()),
                    (MathReading::Announce, lbl_eq.as_ref()),
                    (MathReading::Skip, lbl_skip.as_ref()),
                ],
                theme,
                move |v, _window, cx| {
                    st.update(cx, |s, cx| s.update_read_aloud(cx, |r| r.math = v));
                },
            )
            .into_any_element();
            setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
        }
        "read_aloud.chemistry" => flag_row(meta, last, "settings-read-aloud-chemistry", prefs.chemistry, &state, theme, |r, v| r.chemistry = v),
        "read_aloud.citations" => flag_row(meta, last, "settings-read-aloud-citations", prefs.skip_citations, &state, theme, |r, v| r.skip_citations = v),
        "read_aloud.references" => flag_row(meta, last, "settings-read-aloud-references", prefs.skip_references, &state, theme, |r, v| r.skip_references = v),
        "read_aloud.links" => flag_row(meta, last, "settings-read-aloud-links", prefs.shorten_links, &state, theme, |r, v| r.shorten_links = v),
        "read_aloud.highlight_sentence" => flag_row(meta, last, "settings-read-aloud-hl-sentence", prefs.highlight_sentence, &state, theme, |r, v| r.highlight_sentence = v),
        "read_aloud.highlight_word" => flag_row(meta, last, "settings-read-aloud-hl-word", prefs.highlight_word, &state, theme, |r, v| r.highlight_word = v),
        "read_aloud.follow" => flag_row(meta, last, "settings-read-aloud-follow", prefs.follow, &state, theme, |r, v| r.follow = v),
        "read_aloud.replacements" => replacements_row(ui, meta, last, &prefs.replacements, theme, cx),
        id if id.starts_with("read_aloud.provider.") => {
            match ProviderKind::from_id(id.trim_start_matches("read_aloud.provider.")) {
                Some(kind) => provider_row(ui, kind, meta, last, theme, cx),
                None => setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, div().into_any_element(), theme),
            }
        }
        _ => setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, div().into_any_element(), theme),
    }
}

fn flag_row(
    meta: &'static SettingMeta,
    last: bool,
    id: &'static str,
    on: bool,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    set: fn(&mut ra::ReadAloudPrefs, bool),
) -> Div {
    let state = state.clone();
    let ctrl = toggle_switch(id, on, theme)
        .on_click(move |_ev, _window, cx| {
            state.update(cx, |s, cx| s.update_read_aloud(cx, |r| set(r, !on)));
        })
        .into_any_element();
    setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
}

fn note(text: impl Into<SharedString>, color: gpui::Hsla, theme: &ThemeTokens) -> Div {
    div()
        .text_size(px(12. * theme.scale))
        .text_color(color)
        .child(text.into())
}

fn voice_row(
    ui: &ReadAloudUi,
    meta: &'static SettingMeta,
    last: bool,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    // The menus need the list of voices; gathering it again is skipped while it is current.
    ui.state
        .update(cx, |s, cx| s.refresh_read_aloud_voices(false, cx));
    // What the menus need from the voice list, read without copying the list itself (it can
    // hold hundreds of voices, and Settings is drawn again with every key typed).
    let (label, chosen, place, providers, languages, voices, loading, problems, no_voices) = {
        let st = ui.state.read(cx);
        let catalogue = &st.read_aloud_voices;
        let place = st.read_aloud_voice_place();
        let provider = place.as_ref().map(|(kind, _)| *kind);
        let language = place.as_ref().map_or("", |(_, l)| l.as_str());
        let providers: Vec<(ProviderKind, usize)> = catalogue
            .providers()
            .into_iter()
            .map(|kind| (kind, catalogue.voices.iter().filter(|v| v.provider == kind).count()))
            .collect();
        let languages: Vec<(String, usize)> = provider
            .map(|kind| {
                catalogue
                    .languages(kind)
                    .into_iter()
                    .map(|tag| {
                        let n = catalogue.voices_in(kind, &tag).len();
                        (tag, n)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let voices: Vec<(String, String, String)> = provider
            .map(|kind| {
                catalogue
                    .voices_in(kind, language)
                    .into_iter()
                    .map(|v| (v.id.clone(), v.name.clone(), v.detail.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let problems: Vec<String> = catalogue
            .problems
            .iter()
            .map(|(kind, why)| format!("{}: {why}", ra::provider_label(*kind)))
            .collect();
        (
            st.read_aloud_voice_label(),
            st.read_aloud_voice(),
            place,
            providers,
            languages,
            voices,
            catalogue.loading,
            problems,
            catalogue.voices.is_empty(),
        )
    };
    let description = if Speaker::has_system_voices() {
        crate::sections::localized_setting_description(meta)
            .map(|s| s.to_string())
            .unwrap_or_default()
    } else {
        tr(MsgId::SettingsRaNoSystemVoices).to_string()
    };
    let provider = place.as_ref().map(|(kind, _)| *kind);
    let language = place.as_ref().map_or(String::new(), |(_, l)| l.clone());
    let view = cx.entity();
    let toggle = |id: &'static str| {
        let view = view.clone();
        move |_window: &mut gpui::Window, cx: &mut gpui::App| {
            view.update(cx, |this, cx| {
                let open = &mut this.read_aloud.open_menu;
                *open = if *open == Some(id) { None } else { Some(id) };
                cx.notify();
            });
        }
    };
    let close = |view: &Entity<SettingsView>, cx: &mut gpui::App| {
        view.update(cx, |this, cx| {
            this.read_aloud.open_menu = None;
            cx.notify();
        });
    };

    // Who provides the voice.
    let options: Vec<(usize, SharedString, Option<SharedString>)> = providers
        .iter()
        .enumerate()
        .map(|(i, (kind, n))| (i, ra::provider_label(*kind).to_string().into(), Some(voices_count(*n).into())))
        .collect();
    let providers: Vec<ProviderKind> = providers.into_iter().map(|(kind, _)| kind).collect();
    let provider_menu = {
        let view = view.clone();
        let state = ui.state.clone();
        choice_dropdown_list(
            "settings-read-aloud-provider",
            190.,
            provider.map_or_else(
                || tr(MsgId::SettingsChooseEllipsis),
                |k| ra::provider_label(k).to_string().into(),
            ),
            &options,
            providers.iter().position(|k| Some(*k) == provider),
            ui.open_menu == Some("settings-read-aloud-provider"),
            theme,
            toggle("settings-read-aloud-provider"),
            move |i, _window, cx| {
                close(&view, cx);
                if let Some(&kind) = providers.get(i) {
                    state.update(cx, |s, cx| s.choose_read_aloud_provider(kind, cx));
                }
            },
        )
    };

    // Its languages.
    let options: Vec<(usize, SharedString, Option<SharedString>)> = languages
        .iter()
        .enumerate()
        .map(|(i, (tag, n))| (i, ra::language_label(tag).into(), Some(voices_count(*n).into())))
        .collect();
    let languages: Vec<String> = languages.into_iter().map(|(tag, _)| tag).collect();
    // Providers whose voices do not say their language (OpenAI's speak any) get no
    // language menu.
    let has_languages = languages.iter().any(|l| !l.is_empty());
    let language_menu = {
        let view = view.clone();
        let state = ui.state.clone();
        let current = languages.iter().position(|t| *t == language);
        choice_dropdown_list(
            "settings-read-aloud-language",
            if theme.dir.is_rtl() { 215. } else { 170. },
            ra::language_label(&language).into(),
            &options,
            current,
            ui.open_menu == Some("settings-read-aloud-language"),
            theme,
            toggle("settings-read-aloud-language"),
            move |i, _window, cx| {
                close(&view, cx);
                if let Some(tag) = languages.get(i) {
                    state.update(cx, |s, cx| s.choose_read_aloud_language(tag, cx));
                }
            },
        )
    };

    // Its voices in that language.
    let options: Vec<(usize, SharedString, Option<SharedString>)> = voices
        .iter()
        .enumerate()
        .map(|(i, (_, name, detail))| {
            (i, name.clone().into(), (!detail.is_empty()).then(|| detail.clone().into()))
        })
        .collect();
    let current = voices
        .iter()
        .position(|(id, _, _)| Some(id.as_str()) == chosen.as_deref());
    let voice_name = current.map_or(label, |i| voices[i].1.clone());
    let voice_menu = {
        let view = view.clone();
        let state = ui.state.clone();
        choice_dropdown_list(
            "settings-read-aloud-voice",
            210.,
            voice_name.into(),
            &options,
            current,
            ui.open_menu == Some("settings-read-aloud-voice"),
            theme,
            toggle("settings-read-aloud-voice"),
            move |i, _window, cx| {
                close(&view, cx);
                if let Some((id, _, _)) = voices.get(i) {
                    let id = id.clone();
                    state.update(cx, |s, cx| s.update_read_aloud(cx, |r| r.voice = id));
                }
            },
        )
    };

    let menus = div()
        .flex_row_dir(theme.dir)
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(provider_menu)
        .when(has_languages, |d| d.child(language_menu))
        .child(voice_menu);
    let buttons = div()
        .flex_row_dir(theme.dir)
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
            button(
                "settings-read-aloud-sample",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsReadAloudPlaySample),
                Some("volume"),
                ButtonVariant::Ghost,
                28.,
                theme,
            )
            .on_click(cx.listener(|this, _ev, _window, cx| this.read_aloud.play_sample(cx))),
        )
        .child(
            button(
                "settings-read-aloud-refresh-voices",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsReadAloudAskVoices),
                Some("refresh-cw"),
                ButtonVariant::Ghost,
                28.,
                theme,
            )
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.read_aloud
                    .state
                    .update(cx, |s, cx| s.refresh_read_aloud_voices(true, cx));
            })),
        );
    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(menus)
        .child(buttons);
    if loading {
        col = col.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(spinner(12., theme.muted_foreground))
                .child(note(zn_ui_theme::tr(zn_i18n::MsgId::SettingsReadAloudAskingVoices).as_ref(), theme.muted_foreground, theme)),
        );
    }
    for problem in problems {
        col = col.child(note(problem, theme.destructive, theme));
    }
    if no_voices && !loading {
        col = col.child(note(
            tr(MsgId::SettingsRaNoVoicesYet),
            theme.muted_foreground,
            theme,
        ));
    }
    setting_row_block(
        crate::sections::localized_setting_label(meta).as_ref(),
        Some(description.as_str()),
        last,
        col.into_any_element(),
        theme,
    )
}

/// "12 voices", for the voice menus.
fn voices_count(n: usize) -> String {
    let n_s = n.to_string();
    tr_plural(MsgId::SettingsRaVoiceCount, n as u64, &[("n", n_s.as_str())]).to_string()
}

fn replacements_row(
    ui: &ReadAloudUi,
    meta: &'static SettingMeta,
    last: bool,
    rules: &[Replacement],
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let mut col = div().flex().flex_col().gap(px(6.)).w_full();
    for (i, rule) in rules.iter().enumerate() {
        let state = ui.state.clone();
        let mut line = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .text_size(px(12.5 * theme.scale))
            .child(
                div()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(theme.radius_sm))
                    .bg(theme.muted)
                    .font_family(theme.font_mono.clone())
                    .text_color(theme.foreground)
                    .child(rule.find.clone()),
            )
            .child(icon("arrow-right", 12., theme.muted_foreground))
            .child(
                div()
                    .text_color(theme.foreground)
                    .child(if rule.say.is_empty() {
                        tr(MsgId::SettingsRaSkipped)
                    } else {
                        SharedString::from(format!("\u{201c}{}\u{201d}", rule.say))
                    }),
            );
        if rule.regex {
            line = line.child(status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsReadAloudPattern).as_ref(), BadgeTone::Muted, theme));
        }
        if rule.match_case {
            line = line.child(status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsReadAloudMatchCase).as_ref(), BadgeTone::Muted, theme));
        }
        line = line.child(div().flex_1()).child(
            button(
                SharedString::from(format!("settings-read-aloud-remove-rule-{i}")),
                zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
                None,
                ButtonVariant::Ghost,
                24.,
                theme,
            )
            .on_click(move |_ev, _window, cx| {
                state.update(cx, |s, cx| {
                    s.update_read_aloud(cx, |r| {
                        if i < r.replacements.len() {
                            r.replacements.remove(i);
                        }
                    });
                });
            }),
        );
        col = col.child(line);
    }
    let check = |id: &'static str, label: SharedString, on: bool, theme: &ThemeTokens| {
        div()
            .id(id)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .text_size(px(12. * theme.scale))
            .text_color(theme.foreground)
            .child(icon(if on { "square-check" } else { "square" }, 13., theme.muted_foreground))
            .child(label)
    };
    let add = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(div().w(px(170.)).child(ui.find_input.clone()))
        .child(div().w(px(190.)).child(ui.say_input.clone()))
        .child(
            check(
                "settings-read-aloud-new-regex",
                tr(MsgId::SettingsReadAloudPattern),
                ui.new_regex,
                theme,
            )
            .on_click(
                cx.listener(|this, _ev, _window, cx| {
                    this.read_aloud.new_regex = !this.read_aloud.new_regex;
                    cx.notify();
                }),
            ),
        )
        .child(
            check(
                "settings-read-aloud-new-case",
                tr(MsgId::SettingsReadAloudMatchCase),
                ui.new_match_case,
                theme,
            )
            .on_click(
                cx.listener(|this, _ev, _window, cx| {
                    this.read_aloud.new_match_case = !this.read_aloud.new_match_case;
                    cx.notify();
                }),
            ),
        )
        .child(
            button(
                "settings-read-aloud-add-rule",
                zn_ui_theme::tr(zn_i18n::MsgId::CommonAdd),
                Some("plus"),
                ButtonVariant::Outline,
                28.,
                theme,
            )
            .on_click(cx.listener(|this, _ev, _window, cx| this.read_aloud.add_replacement(cx))),
        );
    col = col
        .child(add)
        .child(note(tr(MsgId::SettingsRaPatternRegexHint), theme.muted_foreground, theme));
    setting_row_block(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, col.into_any_element(), theme)
}

fn field(label: &str, input: &Entity<ZnTextInput>, theme: &ThemeTokens) -> Div {
    let label = label.to_owned();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .w_full()
        .child(
            div()
                .w(px(70.))
                .flex_none()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(div().flex_1().max_w(px(360.)).child(input.clone()))
}

fn provider_row(
    ui: &ReadAloudUi,
    kind: ProviderKind,
    meta: &'static SettingMeta,
    last: bool,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let saved = ui
        .state
        .read(cx)
        .read_aloud
        .providers
        .get(kind)
        .cloned()
        .unwrap_or_default();
    let Some(inputs) = ui.inputs(kind) else {
        return setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, div().into_any_element(), theme);
    };
    let state = ui.state.clone();
    let on = saved.enabled;
    let selector = format!("settings-read-aloud-on-{}", kind.id());
    let switch = toggle_switch(SharedString::from(selector.clone()), on, theme)
        .debug_selector(move || selector.clone())
        .on_click(move |_ev, _window, cx| {
            state.update(cx, |s, cx| {
                if !on {
                    s.load_read_aloud_key(kind);
                }
                s.update_read_aloud(cx, |r| {
                    if let Some(p) = r.providers.get_mut(kind) {
                        p.enabled = !on;
                    }
                });
            });
        });
    let status = if !on {
        status_badge(zn_ui_theme::tr(zn_i18n::MsgId::CommonOff).as_ref(), BadgeTone::Muted, theme)
    } else {
        match saved.missing_kind(kind) {
            Some(what) => {
                let text = ra::missing_setting_label(what);
                status_badge(text.as_str(), BadgeTone::Warning, theme)
            }
            None => status_badge(zn_ui_theme::tr(zn_i18n::MsgId::ChromeAddIdReady).as_ref(), BadgeTone::Success, theme),
        }
    };
    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(div().flex().flex_row().items_center().gap(px(10.)).child(switch).child(status));
    if !on {
        return setting_row_block(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, col.into_any_element(), theme);
    }
    if kind.has_address() {
        col = col.child(field(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLabelAddress).as_ref(), &inputs.address, theme));
    }
    if kind == ProviderKind::Azure {
        col = col.child(field(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLabelRegion).as_ref(), &inputs.region, theme));
    }
    if kind.has_model() {
        col = col.child(field(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLabelModel).as_ref(), &inputs.model, theme));
    }
    if matches!(kind, ProviderKind::OpenAi | ProviderKind::Kokoro | ProviderKind::Compatible) {
        col = col.child(field(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLabelVoices).as_ref(), &inputs.voices, theme));
    }
    let dirty = ui.provider_dirty(kind, cx);
    if dirty {
        col = col.child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.))
                .child(
                    button(
                        SharedString::from(format!("settings-read-aloud-save-{}", kind.id())),
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonSave),
                        Some("save"),
                        ButtonVariant::Primary,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.read_aloud.save_provider(kind, cx);
                        cx.notify();
                    })),
                )
                .child(
                    button(
                        SharedString::from(format!("settings-read-aloud-revert-{}", kind.id())),
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtRevert),
                        None,
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.read_aloud.revert_provider(kind, cx);
                        cx.notify();
                    })),
                ),
        );
    }
    if kind.needs_key() || kind == ProviderKind::Compatible {
        let has_key = !saved.api_key.is_empty();
        let mut key_line = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(field(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLabelApiKey).as_ref(), &inputs.key, theme).max_w(px(440.)))
            .child(
                button(
                    SharedString::from(format!("settings-read-aloud-key-{}", kind.id())),
                    if has_key {
                        tr(MsgId::SettingsReplaceKey)
                    } else {
                        tr(MsgId::SettingsSaveKey)
                    },
                    Some("key-round"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.read_aloud.save_key(kind, cx);
                    cx.notify();
                })),
            );
        if has_key {
            key_line = key_line
                .child(status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusKeySaved).as_ref(), BadgeTone::Success, theme))
                .child(
                    button(
                        SharedString::from(format!("settings-read-aloud-unkey-{}", kind.id())),
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsRemoveKey),
                        None,
                        ButtonVariant::Ghost,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.read_aloud.remove_key(kind, cx);
                        cx.notify();
                    })),
                );
        }
        col = col.child(key_line);
    }
    let test = ui.tests.get(&kind).cloned();
    let mut test_line = div().flex().flex_row().items_center().gap(px(8.)).child(
        button(
            SharedString::from(format!("settings-read-aloud-test-{}", kind.id())),
            zn_ui_theme::tr(zn_i18n::MsgId::CommonTestBtn),
            Some("zap"),
            ButtonVariant::Outline,
            28.,
            theme,
        )
        .on_click(cx.listener(move |this, _ev, _window, cx| this.read_aloud.test_provider(kind, cx))),
    );
    test_line = match test {
        Some(TestState::Running) => test_line
            .child(spinner(12., theme.muted_foreground))
            .child(note(zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusChecking).as_ref(), theme.muted_foreground, theme)),
        #[cfg(not(target_arch = "wasm32"))]
        Some(TestState::Passed(msg)) => test_line.child(note(msg, theme.foreground, theme)),
        Some(TestState::Failed(msg)) => test_line.child(note(msg, theme.destructive, theme)),
        None => test_line,
    };
    col = col.child(test_line);
    setting_row_block(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, col.into_any_element(), theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_has_a_settings_row() {
        for kind in ProviderKind::CONFIGURABLE {
            let id = format!("read_aloud.provider.{}", kind.id());
            assert!(
                crate::sections::ALL_SETTINGS.iter().any(|m| m.id == id),
                "missing row {id}"
            );
        }
    }

    #[test]
    fn speeds_are_in_range() {
        for (v, _) in SPEEDS {
            assert!((ra::MIN_SPEED..=ra::MAX_SPEED).contains(v));
        }
    }
}

//! Between the protocol's questions (`zn-chat-acp`) and the sidebar's cards
//! (`zn-chat-ui`): cleaning what the assistant wrote and saying what was answered.

use serde_json::{Map, Value};
use zn_chat_acp::{Question, QuestionField, QuestionFieldKind, QuestionOption, TextFormat};
use zn_chat_ui::{
    PendingQuestionView, QuestionFieldKindView, QuestionFieldView, QuestionOptionView,
    QuestionTextFormat, sanitize_display_text,
};

/// The card of a question. Keys and option values stay as sent; every shown text is cleaned.
pub(crate) fn question_view(id: u64, question: Question) -> PendingQuestionView {
    PendingQuestionView {
        id,
        message: sanitize_display_text(&question.message, question.message.len() + 8, true),
        fields: question.fields.into_iter().map(field_view).collect(),
    }
}

fn shown(text: &str, multi_line: bool) -> Option<String> {
    let clean = sanitize_display_text(text, text.len() + 8, multi_line);
    (!clean.trim().is_empty()).then_some(clean)
}

fn field_view(field: QuestionField) -> QuestionFieldView {
    let kind = match field.kind {
        QuestionFieldKind::Text {
            default,
            min_length,
            max_length,
            format,
            pattern,
        } => QuestionFieldKindView::Text {
            default: default.and_then(|d| shown(&d, false)),
            min_length,
            max_length,
            format: format.map(|f| match f {
                TextFormat::Email => QuestionTextFormat::Email,
                TextFormat::Uri => QuestionTextFormat::Uri,
                TextFormat::Date => QuestionTextFormat::Date,
                TextFormat::DateTime => QuestionTextFormat::DateTime,
            }),
            pattern,
        },
        QuestionFieldKind::Choice { options, default } => QuestionFieldKindView::Choice {
            options: options.into_iter().map(option_view).collect(),
            default,
        },
        QuestionFieldKind::Choices {
            options,
            default,
            min,
            max,
        } => QuestionFieldKindView::Choices {
            options: options.into_iter().map(option_view).collect(),
            default,
            min,
            max,
        },
        QuestionFieldKind::YesNo { default } => QuestionFieldKindView::YesNo { default },
        QuestionFieldKind::Number {
            whole,
            min,
            max,
            default,
        } => QuestionFieldKindView::Number {
            whole,
            min,
            max,
            default,
        },
    };
    QuestionFieldView {
        title: field.title.and_then(|t| shown(&t, false)),
        description: field.description.and_then(|d| shown(&d, true)),
        required: field.required,
        key: field.key,
        kind,
    }
}

fn option_view(option: QuestionOption) -> QuestionOptionView {
    QuestionOptionView {
        title: shown(&option.title, false)
            .or_else(|| shown(&option.value, false))
            .unwrap_or_else(|| "(blank)".to_owned()),
        description: option.description.and_then(|d| shown(&d, true)),
        value: option.value,
    }
}

/// The line that stays in the conversation: the question, then what became of it.
pub(crate) fn question_line(question: &PendingQuestionView, outcome: &str) -> String {
    let q = short(&question.message, 200);
    zn_ui_theme::tr_args(
        zn_i18n::MsgId::AppChatAskedLine,
        &[("question", q.as_str()), ("outcome", outcome)],
    )
    .to_string()
}

/// "You answered: …" for a filled-in form.
pub(crate) fn answered(question: &PendingQuestionView, content: &Map<String, Value>) -> String {
    let several = question.fields.len() > 1;
    let mut parts = Vec::new();
    for field in &question.fields {
        let Some(value) = content.get(&field.key) else {
            continue;
        };
        let value = match (&field.kind, value) {
            (QuestionFieldKindView::Choice { options, .. }, Value::String(v)) => {
                title_of(options, v)
            }
            (QuestionFieldKindView::Choices { options, .. }, Value::Array(values)) => values
                .iter()
                .filter_map(Value::as_str)
                .map(|v| title_of(options, v))
                .collect::<Vec<_>>()
                .join(", "),
            (_, Value::Bool(yes)) => zn_ui_theme::tr(if *yes {
                zn_i18n::MsgId::CommonYes
            } else {
                zn_i18n::MsgId::CommonNo
            })
            .to_string(),
            (_, Value::String(text)) => text.clone(),
            (_, other) => other.to_string(),
        };
        let value = short(&value, 120);
        match field.title.as_deref() {
            Some(title) if several => parts.push(format!("{}: {value}", short(title, 80))),
            _ => parts.push(value),
        }
    }
    if parts.is_empty() {
        zn_ui_theme::tr(zn_i18n::MsgId::AppChatYouAnswered).to_string()
    } else {
        let details = short(&parts.join("; "), 300);
        zn_ui_theme::tr_args(
            zn_i18n::MsgId::AppChatYouAnsweredDetails,
            &[("details", details.as_str())],
        )
        .to_string()
    }
}

fn title_of(options: &[QuestionOptionView], value: &str) -> String {
    options
        .iter()
        .find(|o| o.value == value)
        .map_or_else(|| value.to_owned(), |o| o.title.clone())
}

/// One line of at most `max` characters.
fn short(text: &str, max: usize) -> String {
    let mut words = text.split_whitespace();
    let mut line = words.next().unwrap_or_default().to_owned();
    for word in words {
        line.push(' ');
        line.push_str(word);
    }
    if let Some((end, _)) = line.char_indices().nth(max) {
        line.truncate(end);
        line.push('…');
    }
    line
}

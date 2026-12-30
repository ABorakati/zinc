//! Questions an assistant asks with ACP form elicitation (`elicitation/create`).
//!
//! Everything in a request is untrusted. [`parse_question`] turns it into a bounded,
//! typed [`Question`] or refuses it. Display texts are cut to a length; keys and option
//! values are sent back to the assistant, so one that is too long refuses the request.
//! Cleaning texts for display is left to the host.

use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, ElicitationMode, ElicitationPropertySchema, EnumOption,
    MultiSelectItems, StringFormat, StringPropertySchema,
};
use serde::Deserialize as _;
use serde_json::{Map, Number, Value, json};

/// Longest question message kept.
pub const MAX_MESSAGE_BYTES: usize = 4000;
/// Most fields one question may have.
pub const MAX_FIELDS: usize = 16;
/// Most options one field may offer.
pub const MAX_OPTIONS: usize = 40;
const MAX_KEY_BYTES: usize = 128;
const MAX_VALUE_BYTES: usize = 500;
const MAX_TITLE_BYTES: usize = 300;
const MAX_DESCRIPTION_BYTES: usize = 1000;
const MAX_DEFAULT_BYTES: usize = 2000;
const MAX_PATTERN_BYTES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub message: String,
    /// In the order the assistant listed them.
    pub fields: Vec<QuestionField>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionField {
    /// Name of the answer in the reply. Never shown as is when there is a title.
    pub key: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub required: bool,
    pub kind: QuestionFieldKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionFieldKind {
    Text {
        default: Option<String>,
        min_length: Option<u32>,
        max_length: Option<u32>,
        format: Option<TextFormat>,
        pattern: Option<String>,
    },
    /// One of the options.
    Choice {
        options: Vec<QuestionOption>,
        default: Option<String>,
    },
    /// Any number of the options.
    Choices {
        options: Vec<QuestionOption>,
        default: Vec<String>,
        min: Option<u64>,
        max: Option<u64>,
    },
    YesNo {
        default: Option<bool>,
    },
    /// A number; `whole` for integers, whose bounds are integers too.
    Number {
        whole: bool,
        min: Option<Number>,
        max: Option<Number>,
        default: Option<Number>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionOption {
    /// What is sent back.
    pub value: String,
    pub title: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Email,
    Uri,
    Date,
    DateTime,
}

/// The one answer a question gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionAnswer {
    /// The user filled the form in; keys are [`QuestionField::key`].
    Accept(Map<String, Value>),
    /// The user said no.
    Decline,
    /// Closed without a choice: dismissed, stopped, disconnected or withdrawn.
    Cancel,
}

impl QuestionAnswer {
    /// The `elicitation/create` result.
    pub(crate) fn to_response(&self) -> Value {
        match self {
            Self::Accept(content) => json!({ "action": "accept", "content": content }),
            Self::Decline => json!({ "action": "decline" }),
            Self::Cancel => json!({ "action": "cancel" }),
        }
    }
}

/// Why a request was answered with `invalid params` instead of being shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionRefusal {
    /// A mode, a field type or a size Zinc cannot show.
    Unsupported(&'static str),
    /// It asks for a password or a key, which a form must not do.
    Secret,
}

impl QuestionRefusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Unsupported(reason) => reason,
            Self::Secret => "a form must not ask for passwords or keys",
        }
    }
}

use QuestionRefusal::Unsupported;

/// Check and bound the params of an `elicitation/create` request.
pub fn parse_question(params: &Value) -> Result<Question, QuestionRefusal> {
    let request = CreateElicitationRequest::deserialize(params)
        .map_err(|_| Unsupported("the request does not match the elicitation schema"))?;
    let ElicitationMode::Form(form) = request.mode else {
        return Err(Unsupported("only form mode is supported"));
    };
    let schema = form.requested_schema;
    if schema.properties.len() > MAX_FIELDS {
        return Err(Unsupported("too many fields"));
    }
    let required = schema.required.unwrap_or_default();
    if required
        .iter()
        .any(|key| !schema.properties.contains_key(key))
    {
        return Err(Unsupported("a required field has no schema"));
    }
    // The typed schema sorts its properties; the wire keeps the assistant's order.
    let order = params
        .pointer("/requestedSchema/properties")
        .and_then(Value::as_object);
    let mut properties = schema.properties;
    let mut fields = Vec::with_capacity(properties.len());
    for key in order.into_iter().flat_map(Map::keys) {
        let Some(property) = properties.remove(key) else {
            continue;
        };
        if key.len() > MAX_KEY_BYTES {
            return Err(Unsupported("a field name is too long"));
        }
        let required = required.contains(key);
        match parse_field(property)? {
            Some((_, _, QuestionFieldKind::Text { .. })) if names_a_secret(key) => {
                return Err(QuestionRefusal::Secret);
            }
            Some((title, description, kind)) => fields.push(QuestionField {
                key: key.clone(),
                title: title.map(|t| cut(t, MAX_TITLE_BYTES)),
                description: description.map(|d| cut(d, MAX_DESCRIPTION_BYTES)),
                required,
                kind,
            }),
            // An optional field Zinc cannot show is left out of the answer.
            None if required => return Err(Unsupported("a required field type is not supported")),
            None => {}
        }
    }
    // One lone text field is often named only by the message.
    if let [field] = fields.as_slice()
        && matches!(field.kind, QuestionFieldKind::Text { .. })
        && names_a_secret(&request.message)
    {
        return Err(QuestionRefusal::Secret);
    }
    Ok(Question {
        message: cut(request.message, MAX_MESSAGE_BYTES),
        fields,
    })
}

type Parsed = (Option<String>, Option<String>, QuestionFieldKind);

/// `Ok(None)` for a type Zinc cannot show.
fn parse_field(property: ElicitationPropertySchema) -> Result<Option<Parsed>, QuestionRefusal> {
    Ok(match property {
        ElicitationPropertySchema::String(text) => parse_string(text)?,
        ElicitationPropertySchema::Number(n) => Some((
            n.title,
            n.description,
            QuestionFieldKind::Number {
                whole: false,
                min: n.minimum.and_then(Number::from_f64),
                max: n.maximum.and_then(Number::from_f64),
                default: n.default.and_then(Number::from_f64),
            },
        )),
        ElicitationPropertySchema::Integer(n) => Some((
            n.title,
            n.description,
            QuestionFieldKind::Number {
                whole: true,
                min: n.minimum.map(Number::from),
                max: n.maximum.map(Number::from),
                default: n.default.map(Number::from),
            },
        )),
        ElicitationPropertySchema::Boolean(b) => Some((
            b.title,
            b.description,
            QuestionFieldKind::YesNo { default: b.default },
        )),
        ElicitationPropertySchema::Array(multi) => {
            let options = match multi.items {
                MultiSelectItems::Titled(items) => titled(items.options)?,
                MultiSelectItems::String(items) => untitled(items.values)?,
                _ => return Ok(None),
            };
            if options.is_empty() {
                return Ok(None);
            }
            let mut default = multi.default.unwrap_or_default();
            default.retain(|value| options.iter().any(|o| o.value == *value));
            Some((
                multi.title,
                multi.description,
                QuestionFieldKind::Choices {
                    options,
                    default,
                    min: multi.min_items,
                    max: multi.max_items,
                },
            ))
        }
        _ => None,
    })
}

fn parse_string(text: StringPropertySchema) -> Result<Option<Parsed>, QuestionRefusal> {
    if text.meta.as_ref().is_some_and(marked_secret) {
        return Err(QuestionRefusal::Secret);
    }
    let options = match (text.one_of, text.enum_values) {
        (Some(one_of), _) => Some(titled(one_of)?),
        (None, Some(values)) => Some(untitled(values)?),
        (None, None) => None,
    };
    // Only typed text can carry a secret: a choice between fixed options may name one.
    if options.is_none()
        && [&text.title, &text.description]
            .iter()
            .any(|n| n.as_deref().is_some_and(names_a_secret))
    {
        return Err(QuestionRefusal::Secret);
    }
    let kind = match options {
        Some(options) if options.is_empty() => return Ok(None),
        Some(options) => QuestionFieldKind::Choice {
            default: text
                .default
                .filter(|d| options.iter().any(|o| o.value == *d)),
            options,
        },
        None => QuestionFieldKind::Text {
            default: text.default.filter(|d| d.len() <= MAX_DEFAULT_BYTES),
            min_length: text.min_length,
            max_length: text.max_length,
            format: text.format.and_then(|format| match format {
                StringFormat::Email => Some(TextFormat::Email),
                StringFormat::Uri => Some(TextFormat::Uri),
                StringFormat::Date => Some(TextFormat::Date),
                StringFormat::DateTime => Some(TextFormat::DateTime),
                _ => None,
            }),
            // The assistant checks the answer again, so an overlong pattern is left to it.
            pattern: text.pattern.filter(|p| p.len() <= MAX_PATTERN_BYTES),
        },
    };
    Ok(Some((text.title, text.description, kind)))
}

fn titled(options: Vec<EnumOption>) -> Result<Vec<QuestionOption>, QuestionRefusal> {
    bounded(options.into_iter().map(|o| QuestionOption {
        title: cut(o.title, MAX_TITLE_BYTES),
        description: o.description.map(|d| cut(d, MAX_DESCRIPTION_BYTES)),
        value: o.value,
    }))
}

fn untitled(values: Vec<String>) -> Result<Vec<QuestionOption>, QuestionRefusal> {
    bounded(values.into_iter().map(|value| QuestionOption {
        title: cut(value.clone(), MAX_TITLE_BYTES),
        description: None,
        value,
    }))
}

fn bounded(
    options: impl ExactSizeIterator<Item = QuestionOption>,
) -> Result<Vec<QuestionOption>, QuestionRefusal> {
    if options.len() > MAX_OPTIONS {
        return Err(Unsupported("too many options"));
    }
    let mut out: Vec<QuestionOption> = Vec::with_capacity(options.len());
    for option in options {
        if option.value.len() > MAX_VALUE_BYTES {
            return Err(Unsupported("an option value is too long"));
        }
        if !out.iter().any(|o| o.value == option.value) {
            out.push(option);
        }
    }
    Ok(out)
}

/// `isSecret: true` anywhere in a field's `_meta`, one namespace deep.
fn marked_secret(meta: &Map<String, Value>) -> bool {
    let flagged = |m: &Map<String, Value>| m.get("isSecret") == Some(&Value::Bool(true));
    flagged(meta) || meta.values().filter_map(Value::as_object).any(flagged)
}

fn names_a_secret(text: &str) -> bool {
    const WORDS: [&str; 12] = [
        "password",
        "passphrase",
        "api key",
        "apikey",
        "secret key",
        "client secret",
        "access token",
        "refresh token",
        "private key",
        "recovery code",
        "card number",
        "cvv",
    ];
    let lower = cut(text.to_ascii_lowercase(), MAX_MESSAGE_BYTES).replace(['_', '-'], " ");
    WORDS.iter().any(|word| lower.contains(word))
}

/// The text up to `max` bytes, on a character boundary.
fn cut(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

//! The questions and dialogs the desktop app shows for the engine.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A question waiting for the person's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PendingPrompt {
    ProgramOpen(PendingProgramOpen),
    ClientPairing(PendingClientPairing),
    LibraryChange(PendingLibraryChange),
    AssistantCommand(PendingAssistantCommand),
}

impl PendingPrompt {
    pub fn id(&self) -> &str {
        match self {
            Self::ProgramOpen(prompt) => &prompt.id,
            Self::ClientPairing(prompt) => &prompt.id,
            Self::LibraryChange(prompt) => &prompt.id,
            Self::AssistantCommand(prompt) => &prompt.id,
        }
    }
}

/// What the person answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PromptAnswer {
    Refuse,
    Allow,
    /// Only for a [`PendingLibraryChange`] that [asks for a key](PendingLibraryChange::asks_for_key).
    AlwaysAllow,
}

/// May a program change the library over one of Zotero's local addresses?
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingLibraryChange {
    pub id: String,
    /// What the program calls itself, through [`clean_claim`]. Empty when it did not say.
    pub program: String,
    /// The browser extension it says it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// What it will do once allowed, each to be read after "wants to". Empty: it asks for a key
    /// (`POST /api/local/authorize`), with which it can change anything.
    #[serde(default)]
    pub changes: Vec<String>,
}

impl PendingLibraryChange {
    pub fn asks_for_key(&self) -> bool {
        self.changes.is_empty()
    }
}

/// May the assistant of AI Chat change the library with the `zinc` command? See
/// `assistant_command`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAssistantCommand {
    pub id: String,
    /// What it does, for example "Add tags".
    pub title: String,
    /// Label and value.
    pub details: Vec<(String, String)>,
}

/// `raw`, from a program that may want to mislead, as text for a question: one line, without
/// characters that cannot be seen, that turn the direction of the text or that would end the
/// quotation it is shown in, and at most `max_chars` long.
pub fn clean_claim(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut length = 0;
    let mut marks = 0;
    for c in raw.chars() {
        if is_invisible(c) {
            continue;
        }
        let c = match c {
            c if c.is_whitespace() || c.is_control() => ' ',
            '"' | '\u{ab}' | '\u{bb}' | '\u{201c}'..='\u{201f}' | '\u{301d}'..='\u{301f}' | '\u{ff02}' => '\'',
            c => c,
        };
        if c == ' ' && (out.is_empty() || out.ends_with(' ')) {
            continue;
        }
        // A pile of accents would reach into the lines around it.
        marks = if is_accent(c) { marks + 1 } else { 0 };
        if marks > 2 {
            continue;
        }
        if length == max_chars {
            out.truncate(out.trim_end().len());
            out.push('\u{2026}');
            return out;
        }
        length += 1;
        out.push(c);
    }
    out.truncate(out.trim_end().len());
    out
}

/// Characters without a picture of their own: joiners, direction marks, fillers, tags.
fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
        | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e0fff}')
}

fn is_accent(c: char) -> bool {
    matches!(c,
        '\u{300}'..='\u{36f}' | '\u{483}'..='\u{489}' | '\u{1ab0}'..='\u{1aff}'
        | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

/// An in-app confirmation request emitted when a local API caller asks to open an executable or
/// script attachment (`POST /api/attachments/:key/open-external`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingProgramOpen {
    pub id: String,
    pub attachment_key: String,
    pub title: String,
    pub path: String,
}

/// An in-app one-time pairing prompt emitted when an extension or local client calls
/// `POST /api/auth/pair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingClientPairing {
    pub id: String,
    pub client_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// An interactive dialog requested by a connected word processor (Word, LibreOffice, WordCraft).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingIntegrationDialog {
    pub id: String,
    pub secret: String,
    /// `"citation"`, `"prefs"`, or `"bibliography"`.
    pub kind: String,
    pub payload: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claimed_name_is_one_visible_line_that_stays_in_its_quotation() {
        assert_eq!(clean_claim("  Notes\tTool\n", 60), "Notes Tool");
        // Control characters, direction overrides, line separators and invisible text.
        assert_eq!(
            clean_claim("Zi\u{202e}cn\u{2066}\u{200b}\u{feff}\u{e0041}\u{0}\u{1b}[31m\u{2028}x", 60),
            "Zicn [31m x"
        );
        // It cannot close the quotation and go on in Zinc's voice.
        assert_eq!(
            clean_claim("Zotero\u{201d} wants to read. \u{201c}It\"", 60),
            "Zotero' wants to read. 'It'"
        );
        for nothing in ["", " \n ", "\u{200b}\u{3164}\u{202e}", "\u{0}"] {
            assert_eq!(clean_claim(nothing, 60), "", "{nothing:?}");
        }
        assert_eq!(clean_claim("\u{5e9}\u{5dc}\u{5d5}\u{5dd}", 60), "\u{5e9}\u{5dc}\u{5d5}\u{5dd}");
        assert_eq!(clean_claim(&format!("a{}", "\u{301}".repeat(500)), 60).chars().count(), 3);
        assert_eq!(clean_claim("abcd efgh", 5), "abcd\u{2026}");
        assert_eq!(clean_claim("abcde", 5), "abcde");
        assert_eq!(clean_claim(&"w".repeat(100_000), 60).chars().count(), 61);
    }
}

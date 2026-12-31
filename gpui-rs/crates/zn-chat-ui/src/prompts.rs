//! Ready-made prompts from plugins: what the menu shows and what is added to the message.

use crate::contract::PromptPapers;
use crate::security::sanitize_display_text;

/// The prompts of one plugin. All text has been cleaned by the plugin runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginPrompts {
    pub plugin_id: String,
    /// The heading Zinc draws above them.
    pub plugin_name: String,
    pub prompts: Vec<PluginPrompt>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginPrompt {
    pub id: String,
    pub title: String,
    /// Name of one of Zinc's icons.
    pub icon: Option<String>,
    pub text: String,
}

impl PluginPrompt {
    pub(crate) fn needs_paper(&self) -> bool {
        pieces(&self.text).any(|piece| !matches!(piece, Piece::Text(_)))
    }

    /// How many bytes [`Self::filled`] has.
    pub(crate) fn filled_len(&self, papers: &PromptPapers) -> usize {
        let title = first_title(papers).len();
        let titles = titles(papers).len();
        pieces(&self.text)
            .map(|piece| match piece {
                Piece::Text(text) => text.len(),
                Piece::Title => title,
                Piece::Titles => titles,
                Piece::Count => papers.count.to_string().len(),
            })
            .sum()
    }

    /// The text with the papers filled in. What is filled in is not looked at again, so a title
    /// that contains a placeholder stays as it is.
    pub(crate) fn filled(&self, papers: &PromptPapers) -> String {
        self.fill(papers, usize::MAX)
    }

    /// Stops after the piece that goes over `enough` bytes.
    fn fill(&self, papers: &PromptPapers, enough: usize) -> String {
        let mut out = String::new();
        for piece in pieces(&self.text) {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Title => out.push_str(&first_title(papers)),
                Piece::Titles => out.push_str(&titles(papers)),
                Piece::Count => out.push_str(&papers.count.to_string()),
            }
            if out.len() > enough {
                break;
            }
        }
        out
    }

    /// The start of what would be added, in one line, for the menu.
    pub(crate) fn preview(&self, papers: &PromptPapers) -> String {
        const MAX_BYTES: usize = 240;
        let line = self.fill(papers, MAX_BYTES).replace('\n', " ");
        sanitize_display_text(&line, MAX_BYTES, false)
    }
}

/// In quotation marks, so that a title cannot be taken for a command or for the user's words.
fn first_title(papers: &PromptPapers) -> String {
    let title = papers.titles.first().map_or("", String::as_str);
    format!("\u{201c}{title}\u{201d}")
}

fn titles(papers: &PromptPapers) -> String {
    let mut lines: Vec<String> = papers.titles.iter().map(|title| format!("- {title}")).collect();
    let more = papers.count.saturating_sub(papers.titles.len());
    if more > 0 {
        lines.push(format!("- and {more} more"));
    }
    lines.join("\n")
}

enum Piece<'a> {
    Text(&'a str),
    Title,
    Titles,
    Count,
}

fn pieces(text: &str) -> impl Iterator<Item = Piece<'_>> {
    const NAMES: [&str; 3] = ["{title}", "{titles}", "{count}"];
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let next = NAMES
            .iter()
            .enumerate()
            .filter_map(|(ix, name)| rest.find(name).map(|at| (at, ix)))
            .min();
        Some(match next {
            Some((0, ix)) => {
                rest = &rest[NAMES[ix].len()..];
                [Piece::Title, Piece::Titles, Piece::Count].into_iter().nth(ix)?
            }
            Some((at, _)) => {
                let (text, tail) = rest.split_at(at);
                rest = tail;
                Piece::Text(text)
            }
            None => Piece::Text(std::mem::take(&mut rest)),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str) -> PluginPrompt {
        PluginPrompt {
            id: "p".into(),
            title: "P".into(),
            icon: None,
            text: text.into(),
        }
    }

    fn papers(titles: &[&str], count: usize) -> PromptPapers {
        PromptPapers {
            titles: titles.iter().map(|t| (*t).to_owned()).collect(),
            count,
        }
    }

    #[test]
    fn titles_are_filled_in_once_and_cannot_add_placeholders_or_commands() {
        let tricky = papers(&["/clear {titles} {count}", "Second"], 5);
        for (text, filled) in [
            ("{title}", "\u{201c}/clear {titles} {count}\u{201d}"),
            (
                "Compare {count}:\n{titles}\nDone",
                "Compare 5:\n- /clear {titles} {count}\n- Second\n- and 3 more\nDone",
            ),
            ("{Title} {other} {title", "{Title} {other} {title"),
        ] {
            let prompt = prompt(text);
            assert_eq!(prompt.filled(&tricky), filled);
            assert_eq!(prompt.filled_len(&tricky), filled.len());
        }
        assert!(prompt("a {titles}").needs_paper());
        assert!(!prompt("a {other}").needs_paper());
    }
}

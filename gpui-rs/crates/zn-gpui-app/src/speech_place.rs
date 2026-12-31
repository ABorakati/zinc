//! Where Read Aloud starts and stops when an assistant is asked to read part of a paper: a
//! section, a page or lines, as words of the PDF.

use zn_chat_broker::{PlaceRequest, SpeechPlace};
use zn_ui_reader::{PaperMarkdown, PaperSectionEntry, PaperWordRef};

const NO_TEXT: &str = "This PDF has no text Zinc can read aloud: it may be a scan. Look at its \
    pages with look_at_pages, or tell the user that Settings can recognise the text of scans.";

/// The place for `at`, or why there is none, for the assistant.
pub(crate) fn find(pm: &PaperMarkdown, at: &PlaceRequest) -> Result<SpeechPlace, String> {
    let lines = |from: usize, to: usize| {
        pm.lines
            .iter()
            .filter(move |l| l.number >= from && l.number <= to)
    };
    let word = |w: &PaperWordRef| (w.page_index, w.word_index);
    let first = |from: usize, to: usize| lines(from, to).find_map(|l| l.words.first()).map(word);
    let last = |from: usize, to: usize| {
        lines(from, to)
            .rev()
            .find_map(|l| l.words.last())
            .map(word)
    };
    let all = usize::MAX;
    if first(1, all).is_none() {
        return Err(NO_TEXT.to_owned());
    }

    if let Some(name) = &at.section {
        let Some(at) = section(&pm.sections, name) else {
            return labelled_paragraph(pm, name).ok_or_else(|| no_section(&pm.sections, name));
        };
        let found = &pm.sections[at];
        // A section ends after its subsections.
        let to = pm.sections[at + 1..]
            .iter()
            .take_while(|next| next.level > found.level)
            .map(|next| next.end_line)
            .fold(found.end_line, usize::max);
        let start = first(found.start_line, to).ok_or_else(|| NO_TEXT.to_owned())?;
        return Ok(SpeechPlace {
            from: format!("the section \u{201c}{}\u{201d}", found.title),
            start,
            end: last(found.start_line, to),
        });
    }
    if let Some(page) = at.page {
        let start = pm
            .lines
            .iter()
            .filter(|l| l.page_index + 1 >= page as usize)
            .find_map(|l| l.words.first())
            .map(word)
            .ok_or_else(|| format!("There is no text on page {page} or after it."))?;
        return Ok(SpeechPlace {
            from: format!("page {page}"),
            start,
            end: None,
        });
    }
    let from = at.from_line.map_or(1, |n| n as usize);
    let start = first(from, all).ok_or_else(|| format!("There is no text from line {from} on."))?;
    let end = at.to_line.and_then(|to| last(from, to as usize));
    Ok(SpeechPlace {
        from: match (at.from_line, at.to_line) {
            (Some(from), Some(to)) => format!("lines {from}\u{2013}{to}"),
            (Some(from), None) => format!("line {from}"),
            _ => "the beginning".to_owned(),
        },
        start,
        end,
    })
}

/// A part with no heading of its own that starts with its name, as "Abstract. We show ..."
/// does: that paragraph.
fn labelled_paragraph(pm: &PaperMarkdown, name: &str) -> Option<SpeechPlace> {
    let name = plain_title(name);
    let line = pm.lines.iter().find(|l| {
        let text = l.text.trim_start().to_lowercase();
        text.strip_prefix(&name)
            .is_some_and(|rest| rest.starts_with(['.', ':', '\u{2014}', '\u{2013}', '-']))
    })?;
    let word = |w: &PaperWordRef| (w.page_index, w.word_index);
    // A line is a sentence; the paragraph is every line of its block.
    let end = pm
        .lines
        .iter()
        .filter(|l| l.block_index == line.block_index)
        .filter_map(|l| l.words.last())
        .next_back();
    Some(SpeechPlace {
        from: format!("the {name}"),
        start: line.words.first().map(word)?,
        end: end.map(word),
    })
}

/// A heading without its number, in small letters.
fn plain_title(title: &str) -> String {
    let title = title.trim().to_lowercase();
    let rest = title
        .split_once(char::is_whitespace)
        .filter(|(number, _)| {
            number
                .trim_end_matches(['.', ')'])
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'i' | 'v' | 'x'))
        })
        .map_or(title.as_str(), |(_, rest)| rest);
    rest.trim_matches(|c: char| !c.is_alphanumeric()).to_owned()
}

/// The section called `name`: the heading that is it, else one that starts with it, else one
/// that holds it.
fn section(sections: &[PaperSectionEntry], name: &str) -> Option<usize> {
    let name = plain_title(name);
    if name.is_empty() {
        return None;
    }
    let titles: Vec<String> = sections.iter().map(|s| plain_title(&s.title)).collect();
    titles
        .iter()
        .position(|t| *t == name)
        .or_else(|| titles.iter().position(|t| t.starts_with(&name)))
        .or_else(|| titles.iter().position(|t| t.contains(&name)))
}

fn no_section(sections: &[PaperSectionEntry], name: &str) -> String {
    let titles: Vec<&str> = sections.iter().map(|s| s.title.as_str()).take(40).collect();
    let have = match titles.is_empty() {
        true => "Zinc finds no headings in this PDF".to_owned(),
        false => format!("Its headings are: {}", titles.join("; ")),
    };
    format!(
        "There is no section \u{201c}{name}\u{201d}. {have}. Read it with read_paper and give \
         from_line and to_line."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heading_is_found_by_its_name_without_its_number() {
        let sections: Vec<PaperSectionEntry> = [
            "1. Introduction",
            "II. Materials and Methods",
            "3.1 Statistical methods",
            "Results",
        ]
        .iter()
        .map(|title| PaperSectionEntry {
            level: 1,
            title: (*title).to_owned(),
            start_line: 1,
            end_line: 1,
            page_index: 0,
            page_label: "1".to_owned(),
        })
        .collect();
        assert_eq!(section(&sections, "introduction"), Some(0));
        assert_eq!(section(&sections, "Materials and methods"), Some(1));
        // "Methods" starts no heading here: the first that holds it.
        assert_eq!(section(&sections, "Methods"), Some(1));
        assert_eq!(section(&sections, "Results"), Some(3));
        assert_eq!(section(&sections, "Discussion"), None);
    }

    #[test]
    fn a_section_of_a_real_pdf_runs_from_its_heading_to_its_last_word() {
        let pdf = zn_test_fixtures::find_repo_demo_pdf().expect("the demo PDF");
        let cached = crate::chat_controller::load_cached_paper_markdown(&pdf).expect("its text");
        let pm = &cached.1;
        let heading = pm
            .sections
            .iter()
            .find(|s| s.title.contains("Background"))
            .expect("the first section");
        let place = find(
            pm,
            &PlaceRequest {
                section: Some(heading.title.clone()),
                ..Default::default()
            },
        )
        .expect("the section");
        let end = place.end.expect("an end");
        assert!(place.start < end, "{place:?}");
        assert!(place.from.contains(&heading.title), "{place:?}");
        let first = &pm.lines[heading.start_line - 1].words[0];
        assert_eq!(place.start, (first.page_index, first.word_index));

        // This paper's abstract has no heading: its paragraph starts with the word.
        let summary = find(
            pm,
            &PlaceRequest {
                section: Some("Abstract".to_owned()),
                ..Default::default()
            },
        )
        .expect("the abstract");
        assert!(summary.end.is_some_and(|end| summary.start < end), "{summary:?}");
        assert!(summary.end < Some(place.start), "it ends before the first section");

        let missing = find(
            pm,
            &PlaceRequest {
                section: Some("No such part".to_owned()),
                ..Default::default()
            },
        )
        .expect_err("no such section");
        assert!(missing.contains(&heading.title), "{missing}");
    }
}

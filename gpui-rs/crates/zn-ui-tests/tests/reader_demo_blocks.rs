//! Regression: Reading View blocks built from the real bundled demo PDF. A body paragraph must
//! not lose its first line to a heading, and every real heading must stay a heading.
//!
//! Page 2 of the demo ends with a reference list in a smaller font than the body text. The
//! page's body-text height used to be measured over the references too, so the real body lines
//! looked taller than "body" and the first line of the paragraph under "3. Reporting standards"
//! was shown as a heading.

use zn_test_fixtures::find_repo_demo_pdf;
use zn_ui_reader::reading_view::build_structured_blocks;
use zn_ui_reader::{PdfDocumentData, ReflowBlock};

/// The demo article's page count and the Reading View blocks of all its pages.
fn demo_pages_and_blocks() -> (usize, Vec<ReflowBlock>) {
    let pdf = find_repo_demo_pdf().expect("demo-article.pdf must exist in the repository");
    let doc = PdfDocumentData::load(pdf.to_str(), "Repo Demo Article");
    (doc.page_count(), build_structured_blocks(&doc))
}

fn headings_on(blocks: &[ReflowBlock], page: usize) -> Vec<(u8, &str)> {
    blocks
        .iter()
        .filter_map(|b| match b {
            ReflowBlock::Heading {
                page_index,
                level,
                text,
            } if *page_index == page => Some((*level, text.as_str())),
            _ => None,
        })
        .collect()
}

#[test]
fn reader_demo_paragraph_under_reporting_standards_is_one_paragraph() {
    let (_, blocks) = demo_pages_and_blocks();
    let at = blocks
        .iter()
        .position(|b| matches!(b, ReflowBlock::Heading { text, .. } if text == "3. Reporting standards"))
        .expect("the demo has a heading \"3. Reporting standards\"");
    let Some(ReflowBlock::Paragraph { text, .. }) = blocks.get(at + 1) else {
        panic!("the block under \"3. Reporting standards\" must be a paragraph, got {:?}", blocks.get(at + 1));
    };
    assert!(
        text.starts_with(
            "Evaluations should be reported as carefully as any other clinical study: \
             randomised trials following CONSORT [14], prediction models following TRIPOD [15]"
        ),
        "the paragraph must start with its first line, got {text:?}"
    );
}

#[test]
fn reader_demo_references_are_numbered_once_with_their_second_lines() {
    let (_, blocks) = demo_pages_and_blocks();
    let references: Vec<(usize, &str)> = blocks
        .iter()
        .filter_map(|b| match b {
            ReflowBlock::ReferenceListItem { index, text, .. } => Some((*index, text.as_str())),
            _ => None,
        })
        .collect();
    let numbers: Vec<usize> = references.iter().map(|r| r.0).collect();
    assert_eq!(numbers, (1..=18).collect::<Vec<_>>(), "{references:?}");
    assert_eq!(
        references[12].1,
        "Topol EJ. High-performance medicine: the convergence of human and artificial \
         intelligence. Nat Med. 2019;25(1):44–56."
    );
    assert_eq!(
        references[13].1,
        "Schulz KF, Altman DG, Moher D. CONSORT 2010 statement: updated guidelines for reporting \
         parallel group randomised trials. BMJ. 2010;340:c332."
    );
}

#[test]
fn reader_demo_headings_on_every_page_stay_headings() {
    let (page_count, blocks) = demo_pages_and_blocks();
    assert_eq!(page_count, 3, "the demo article has three pages");

    // Page 1: the title wraps over two lines, then two numbered sections.
    let p0 = headings_on(&blocks, 0);
    let (title, numbered) = p0.split_at(p0.len().saturating_sub(2));
    assert_eq!(
        numbered,
        [(1, "1. Background"), (1, "2. Uses in medicine")],
        "page 1 headings: {p0:?}"
    );
    let title_text = title
        .iter()
        .map(|(_, t)| *t)
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(title_text, "Deep learning in clinical research: a short demo review");

    // Page 2: numbered sections and the unnumbered "References", and nothing else.
    assert_eq!(
        headings_on(&blocks, 1),
        [
            (1, "3. Reporting standards"),
            (1, "4. Conclusion"),
            (1, "References"),
        ]
    );

    // Page 3 only continues the reference list.
    assert_eq!(headings_on(&blocks, 2), []);
}

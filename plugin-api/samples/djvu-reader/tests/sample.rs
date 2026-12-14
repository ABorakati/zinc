//! Reads `tests/fixtures/sample.djvu` (made by `cargo run --example make_sample`) with the engine
//! the plugin uses, natively: `cargo test`.

use zinc_djvu_reader::engine::{Doc, Failure, Target};

const SAMPLE: &[u8] = include_bytes!("fixtures/sample.djvu");

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

#[test]
fn opens_the_sample_with_sizes_and_title() {
    let doc = Doc::open(SAMPLE).expect("open");
    assert_eq!(doc.page_count(), 3);
    for (w, h) in doc.page_sizes() {
        assert!(close(w, 612.0) && close(h, 792.0), "US Letter in points, got {w} x {h}");
    }
    assert_eq!(doc.title(), Some("Zinc DjVu sample"));
}

#[test]
fn reads_words_with_their_boxes_and_lines() {
    let doc = Doc::open(SAMPLE).expect("open");
    let words = doc.words(0).expect("words");
    let text: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(&text[..3], ["Zinc", "DjVu", "sample"]);
    assert_eq!(text.len(), 3 + 8 + 6 + 8 + 9);
    // The first word starts at the 150 px margin of a 1275 x 1650 px page.
    let first = &words[0];
    assert!(close(first.frac.x, 150.0 / 1275.0) && close(first.frac.y, 150.0 / 1650.0));
    assert_eq!(first.line, 0);
    assert_eq!(words.last().unwrap().line, 4);

    let page2 = doc.words(1).expect("words");
    assert!(page2.iter().any(|w| w.text == "quokka"));
}

#[test]
fn reads_links_and_outline() {
    let doc = Doc::open(SAMPLE).expect("open");
    let links = doc.links(0).expect("links");
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].target, Target::Uri("https://example.org/".into()));
    assert_eq!(links[1].target, Target::Page(1));
    // The web link covers the word "example.org", the second word of the third line.
    let words = doc.words(0).unwrap();
    let word = words.iter().find(|w| w.text == "example.org").unwrap();
    assert!(close(links[0].frac.x, word.frac.x) && close(links[0].frac.y, word.frac.y));
    assert!(doc.links(1).unwrap().is_empty());

    let outline: Vec<(String, u32, u32)> = doc
        .outline()
        .into_iter()
        .map(|r| (r.title, r.level, r.page))
        .collect();
    assert_eq!(
        outline,
        vec![
            ("Introduction".into(), 0, 0),
            ("Chapter two".into(), 0, 1),
            ("Section 2.1".into(), 1, 2),
        ]
    );
}

#[test]
fn draws_pages_at_the_asked_size() {
    let doc = Doc::open(SAMPLE).expect("open");
    let rgba = doc.render(0, 306, 396).expect("render");
    assert_eq!(rgba.len(), 306 * 396 * 4);
    // A corner is white paper; the first word's blocks are dark.
    assert_eq!(&rgba[..4], &[255, 255, 255, 255]);
    let (x, y) = (40usize, 40usize); // inside "Zinc" at half size (150 px margin -> 36 px)
    let i = (y * 306 + x) * 4;
    assert!(rgba[i] < 128, "expected ink at ({x},{y}), got {:?}", &rgba[i..i + 4]);
    assert!(matches!(doc.render(3, 10, 10), Err(Failure::Invalid(_))));
}

#[test]
fn refuses_files_that_are_not_djvu() {
    assert!(matches!(Doc::open(b"%PDF-1.7\n"), Err(Failure::Invalid(_))));
    assert!(matches!(Doc::open(&SAMPLE[..40]), Err(_)));
}

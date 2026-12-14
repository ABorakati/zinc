//! Writes the test document `tests/fixtures/sample.djvu`: three US Letter pages at 150 dpi,
//! made entirely here (no outside material), with
//!
//! * a text layer on every page (each word drawn as a row of dark blocks, one per letter, so the
//!   word boxes can be checked by eye),
//! * two links on page 1: a web address and a jump to page 2,
//! * an outline: "Introduction" (page 1), "Chapter two" (page 2) with "Section 2.1" (page 3),
//! * the title "Zinc DjVu sample".
//!
//! ```bash
//! cargo run --example make_sample                 # writes tests/fixtures/sample.djvu
//! cargo run --example make_sample -- other.djvu
//! ```

use djvu_rs::annotation::{Annotation, MapArea, Rect as AreaRect, Shape};
use djvu_rs::djvu_encode::{EncodeQuality, PageEncoder};
use djvu_rs::djvu_mut::DjVuDocumentMut;
use djvu_rs::metadata::DjVuMetadata;
use djvu_rs::text::{Rect, TextLayer, TextZone, TextZoneKind};
use djvu_rs::{Bitmap, DjVuBookmark, djvm};

const WIDTH: u32 = 1275;
const HEIGHT: u32 = 1650;
const DPI: u16 = 150;
const MARGIN: u32 = 150;
const LETTER_W: u32 = 14;
const LETTER_GAP: u32 = 3;
const SPACE: u32 = 18;

/// The pages: each is a list of lines; the first line of a page is drawn larger.
const PAGES: &[&[&str]] = &[
    &[
        "Zinc DjVu sample",
        "This file tests the DjVu reader of Zinc.",
        "Visit example.org for the web link.",
        "Or jump to page two inside the file.",
        "Every word has a box in the text layer.",
    ],
    &[
        "Chapter two",
        "The second page has a heading and text.",
        "Search for the word quokka to find it.",
    ],
    &[
        "Section 2.1",
        "The last page closes the outline.",
        "quokka appears here a second time.",
    ],
];

struct Placed {
    text: String,
    rect: Rect,
}

fn draw_line(bm: &mut Bitmap, line: &str, top: u32, scale: u32) -> Vec<Placed> {
    let letter_w = LETTER_W * scale;
    let gap = LETTER_GAP * scale;
    let height = 22 * scale;
    let mut x = MARGIN;
    let mut words = Vec::new();
    for word in line.split_whitespace() {
        let start = x;
        for _ in word.chars() {
            for yy in top..top + height {
                for xx in x..x + letter_w {
                    bm.set_black(xx, yy);
                }
            }
            x += letter_w + gap;
        }
        let end = x - gap;
        words.push(Placed {
            text: word.to_owned(),
            rect: Rect {
                x: start,
                y: top,
                width: end - start,
                height,
            },
        });
        x = end + SPACE * scale;
    }
    words
}

fn bounding(rects: impl Iterator<Item = Rect>) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for r in rects {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.x + r.width);
        y1 = y1.max(r.y + r.height);
    }
    Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

/// Draws one page and returns its single-page DjVu file plus where its words went.
fn make_page(lines: &[&str]) -> (Vec<u8>, Vec<Vec<Placed>>) {
    let mut bm = Bitmap::new(WIDTH, HEIGHT);
    let mut placed = Vec::new();
    let mut top = MARGIN;
    for (i, line) in lines.iter().enumerate() {
        let scale = if i == 0 { 2 } else { 1 };
        placed.push(draw_line(&mut bm, line, top, scale));
        top += 22 * scale + 40;
    }

    let page_text = lines.join("\n");
    let line_zones: Vec<TextZone> = lines
        .iter()
        .zip(&placed)
        .map(|(line, words)| TextZone {
            kind: TextZoneKind::Line,
            rect: bounding(words.iter().map(|w| w.rect.clone())),
            text: (*line).to_owned(),
            children: words
                .iter()
                .map(|w| TextZone {
                    kind: TextZoneKind::Word,
                    rect: w.rect.clone(),
                    text: w.text.clone(),
                    children: Vec::new(),
                })
                .collect(),
        })
        .collect();
    let layer = TextLayer {
        text: page_text.clone(),
        zones: vec![TextZone {
            kind: TextZoneKind::Page,
            rect: Rect {
                x: 0,
                y: 0,
                width: WIDTH,
                height: HEIGHT,
            },
            text: page_text,
            children: line_zones,
        }],
    };

    let bytes = PageEncoder::from_bitmap(&bm)
        .with_dpi(DPI)
        .with_quality(EncodeQuality::Lossless)
        .with_text_layer(layer)
        .encode()
        .expect("encode page");
    (bytes, placed)
}

/// A link area over `word` (page coordinates from the top), in the bottom-left coordinates that
/// DjVu annotations use.
fn area_over(words: &[Placed], from: &str, to: &str, url: &str) -> MapArea {
    let start = words.iter().position(|w| w.text == from).expect("first word");
    let end = words.iter().position(|w| w.text == to).expect("last word");
    let r = bounding(words[start..=end].iter().map(|w| w.rect.clone()));
    MapArea {
        url: url.to_owned(),
        target: None,
        description: String::new(),
        shape: Shape::Rect(AreaRect {
            x: r.x,
            y: HEIGHT - (r.y + r.height),
            width: r.width,
            height: r.height,
        }),
        border: None,
        highlight: None,
        extra: Vec::new(),
    }
}

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| {
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sample.djvu").to_owned()
    });

    let mut pages = Vec::new();
    let mut placed = Vec::new();
    for lines in PAGES {
        let (bytes, words) = make_page(lines);
        pages.push(bytes);
        placed.push(words);
    }
    let refs: Vec<&[u8]> = pages.iter().map(Vec::as_slice).collect();
    let bundled = djvm::merge(&refs).expect("bundle pages");

    let mut doc = DjVuDocumentMut::from_bytes(&bundled).expect("reopen bundle");
    let first_page_lines = &placed[0];
    let areas = vec![
        area_over(&first_page_lines[2], "example.org", "example.org", "https://example.org/"),
        area_over(&first_page_lines[3], "page", "two", "#2"),
    ];
    doc.page_mut(0)
        .expect("page 1")
        .set_annotations(&Annotation::default(), &areas);
    let bookmark = |title: &str, url: &str, children: Vec<DjVuBookmark>| DjVuBookmark {
        title: title.to_owned(),
        url: url.to_owned(),
        children,
    };
    doc.set_bookmarks(&[
        bookmark("Introduction", "#1", Vec::new()),
        bookmark("Chapter two", "#2", vec![bookmark("Section 2.1", "#3", Vec::new())]),
    ])
    .expect("outline");
    doc.set_metadata(&DjVuMetadata {
        title: Some("Zinc DjVu sample".to_owned()),
        ..DjVuMetadata::default()
    })
    .expect("title");
    let bytes = doc.try_into_bytes().expect("write document");

    if let Some(dir) = std::path::Path::new(&out).parent() {
        std::fs::create_dir_all(dir).expect("create folder");
    }
    std::fs::write(&out, &bytes).expect("write file");
    println!("wrote {} ({} bytes)", out, bytes.len());
}

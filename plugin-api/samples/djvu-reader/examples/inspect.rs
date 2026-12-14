//! Print what the plugin reads from a DjVu file, natively (no Zinc needed), and render one page to a PPM image.
//!
//! ```text
//! cargo run --example inspect -- book.djvu [page] [out.ppm]
//! ```

use std::time::Instant;

use zinc_djvu_reader::engine::{Doc, Target};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: inspect <file.djvu> [page] [out.ppm]");
    let page: u32 = args.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let out = args.next();
    let bytes = std::fs::read(&path).expect("read file");
    let t = Instant::now();
    let doc = Doc::open(&bytes).unwrap_or_else(|e| panic!("open: {e:?}"));
    println!("{path}: {} pages, opened in {:?}, title {:?}", doc.page_count(), t.elapsed(), doc.title());
    let sizes = doc.page_sizes();
    println!("page {page} size: {:.1} x {:.1} pt", sizes[page as usize].0, sizes[page as usize].1);
    let words = doc.words(page).unwrap_or_default();
    let lines = words.last().map_or(0, |w| w.line + 1);
    let text: Vec<&str> = words.iter().take(30).map(|w| w.text.as_str()).collect();
    println!("words on page {page}: {} on {lines} lines: {}", words.len(), text.join(" "));
    if let Some(w) = words.first() {
        println!("first word box: {:?} line {}", w.frac, w.line);
    }
    for row in doc.outline().iter().take(15) {
        println!("outline: {}{} -> page {}", "  ".repeat(row.level as usize), row.title, row.page);
    }
    for (i, _) in sizes.iter().enumerate() {
        for l in doc.links(i as u32).unwrap_or_default() {
            let to = match l.target {
                Target::Uri(u) => u,
                Target::Page(p) => format!("page {p}"),
            };
            println!("link on page {i}: {:?} -> {to}", l.frac);
        }
    }
    let (w, h) = (((sizes[page as usize].0) * 2.0) as u32, ((sizes[page as usize].1) * 2.0) as u32);
    let t = Instant::now();
    let rgba = doc.render(page, w, h).unwrap_or_else(|e| panic!("render: {e:?}"));
    println!("rendered page {page} at {w} x {h} in {:?}", t.elapsed());
    if let Some(out) = out {
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for px in rgba.chunks_exact(4) {
            ppm.extend_from_slice(&px[..3]);
        }
        std::fs::write(&out, ppm).expect("write ppm");
        println!("wrote {out}");
    }
}

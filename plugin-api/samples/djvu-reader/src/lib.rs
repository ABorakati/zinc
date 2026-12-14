//! DjVu Reader: opens DjVu files in Zinc's page reader.
//!
//! A `zinc:plugin/document-format@0.1.0` plugin (world `plugin-format`, no permissions). Zinc makes one instance of
//! this component per open document, calls `open` with the file, and then asks for pages, words, the outline and
//! links (see `plugin-api/wit/format.wit`). Decoding is done by `djvu-rs`, a pure-Rust DjVu decoder.
//!
//! What works in Zinc once the plugin is on: pages at any zoom, rotation and page colour; thumbnails; find, text
//! selection, copy, highlights, underlines and notes on the OCR text layer; image and ink annotations on any page;
//! the outline (bookmarks); links inside the book and to the web; Reading View and Read Aloud from the text layer.

pub mod engine;

use std::cell::RefCell;

use engine::{Doc, Failure, Target};
use zinc_plugin::callbacks::document_format as df;
use zinc_plugin::prelude::*;

thread_local! {
    /// The one document of this instance (Zinc makes an instance per document).
    static DOC: RefCell<Option<Doc>> = const { RefCell::new(None) };
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn to_error(f: Failure) -> Error {
    match f {
        Failure::Invalid(m) => Error::InvalidArgument(m),
        Failure::Unsupported(m) => Error::Unavailable(m),
        Failure::Decode(m) => Error::Internal(m),
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn with_doc<T>(f: impl FnOnce(&Doc) -> Result<T, Error>) -> Result<T, Error> {
    DOC.with(|d| match d.borrow().as_ref() {
        Some(doc) => f(doc),
        None => Err(Error::Unavailable("no document is open".into())),
    })
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
struct DjvuReader;

impl Plugin for DjvuReader {
    fn open_document(bytes: Vec<u8>) -> Result<df::DocumentInfo, Error> {
        let doc = Doc::open(&bytes).map_err(to_error)?;
        drop(bytes);
        let info = df::DocumentInfo {
            pages: doc.page_sizes().into_iter().map(|(width, height)| df::PageSize { width, height }).collect(),
            title: doc.title().map(str::to_owned),
        };
        DOC.with(|d| *d.borrow_mut() = Some(doc));
        Ok(info)
    }

    fn render_page(page: u32, width: u32, height: u32) -> Result<df::PageImage, Error> {
        with_doc(|doc| {
            let rgba = doc.render(page, width, height).map_err(to_error)?;
            Ok(df::PageImage { width, height, rgba })
        })
    }

    fn page_words(pages: Vec<u32>) -> Result<Vec<df::PageText>, Error> {
        with_doc(|doc| {
            let mut out = Vec::with_capacity(pages.len());
            for page in pages {
                if page as usize >= doc.page_count() {
                    continue;
                }
                // One unreadable text layer must not lose the others.
                let words = doc.words(page).unwrap_or_default();
                out.push(df::PageText {
                    page,
                    words: words
                        .into_iter()
                        .map(|w| df::Word {
                            text: w.text,
                            x: w.frac.x,
                            y: w.frac.y,
                            width: w.frac.width,
                            height: w.frac.height,
                            line: w.line,
                        })
                        .collect(),
                });
            }
            Ok(out)
        })
    }

    fn outline() -> Result<Vec<df::OutlineEntry>, Error> {
        with_doc(|doc| {
            Ok(doc
                .outline()
                .into_iter()
                .map(|r| df::OutlineEntry { title: r.title, level: r.level, page: r.page, y: None })
                .collect())
        })
    }

    fn page_links(pages: Vec<u32>) -> Result<Vec<df::Link>, Error> {
        with_doc(|doc| {
            let mut out = Vec::new();
            for page in pages {
                if page as usize >= doc.page_count() {
                    continue;
                }
                for link in doc.links(page).unwrap_or_default() {
                    out.push(df::Link {
                        page,
                        x: link.frac.x,
                        y: link.frac.y,
                        width: link.frac.width,
                        height: link.frac.height,
                        target: match link.target {
                            Target::Uri(u) => df::LinkTarget::Uri(u),
                            Target::Page(p) => df::LinkTarget::Page(df::PageTarget { page: p, y: None }),
                        },
                    });
                }
            }
            Ok(out)
        })
    }
}

// The component exports exist only in the WebAssembly build: a native build (tests, the `inspect` example) has no
// host to call them, and macOS's linker cannot export their names.
#[cfg(target_arch = "wasm32")]
zinc_plugin::export_plugin!(DjvuReader);

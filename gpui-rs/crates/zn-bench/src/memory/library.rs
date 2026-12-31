//! A made-up library in a throwaway folder: papers with PDFs of text and with scanned PDFs.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use serde_json::json;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::attachments::insert_attachment_row;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::search::fts::rebuild_search_index;
use zn_ui_reader::pdf_engine::{PageAppearance, rasterize_page_bgra};

use super::Pdfs;

/// Zinc refuses a scripted start outside a folder with this name, see `zn-gpui-app/src/scripted.rs`.
const PREFIX: &str = "zinc-bench-";
/// The library before any Zinc opened it.
pub const MADE: &str = "made";
/// More than the papers that one run moves through.
const PAPERS: usize = 300;
/// Scans with pictures of their own. The other scanned papers use the same pictures again.
const SCANS: usize = 10;
const SCAN_PAGES: usize = 4;
const SCAN_DPI: f32 = 150.0;
const PAGE: (f32, f32) = (612.0, 792.0);

const BODY_FONTS: [&[u8]; 2] = [
    include_bytes!("../../../../assets/fonts/Manrope-Regular.ttf"),
    include_bytes!("../../../../assets/fonts/Literata-Italic.ttf"),
];
const TITLE_FONT: &[u8] = include_bytes!("../../../../assets/fonts/Manrope-Bold.ttf");
const WORDS: [&str; 24] = [
    "the", "of", "model", "results", "language", "analysis", "we", "between", "participants", "data", "effect",
    "significant", "method", "theory", "previous", "condition", "experiment", "estimates", "reading", "evidence",
    "study", "response", "linear", "random",
];

/// The folder with the library, the settings and the data of Zinc. Goes away when dropped.
pub struct Place {
    root: PathBuf,
}

impl Place {
    pub fn new(pdfs: Pdfs) -> Result<Self> {
        let temp = std::env::temp_dir();
        remove_leftovers(&temp)?;
        let root = temp.join(format!("{PREFIX}{}", std::process::id()));
        fs::create_dir(&root).with_context(|| format!("cannot make {}", root.display()))?;
        let place = Self { root };
        fs::create_dir_all(place.storage())?;
        write_library(&place.library(), &place.storage(), pdfs)?;
        place.keep(MADE)?;
        Ok(place)
    }

    pub fn library(&self) -> PathBuf {
        self.root.join("library").join("library.sqlite")
    }

    pub fn config(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn folder(&self) -> PathBuf {
        self.root.join("library")
    }

    fn storage(&self) -> PathBuf {
        self.folder().join("storage")
    }

    /// Keeps the library as it is now, without the PDFs, for [`Self::reset`].
    pub fn keep(&self, name: &str) -> Result<()> {
        copy_folder(&self.folder(), &self.root.join(name), &self.storage())
    }

    /// Every run starts from the library that was kept under this name, and from the same settings.
    pub fn reset(&self, kept: &str) -> Result<()> {
        for folder in [self.config(), self.data()] {
            if folder.exists() {
                fs::remove_dir_all(&folder)?;
            }
            fs::create_dir_all(&folder)?;
        }
        for entry in fs::read_dir(self.folder())? {
            let path = entry?.path();
            if path == self.storage() {
                continue;
            }
            if path.is_dir() { fs::remove_dir_all(&path)? } else { fs::remove_file(&path)? }
        }
        copy_folder(&self.root.join(kept), &self.folder(), &self.storage())?;
        // The previews of the papers around are made on battery too, so that a laptop measures the same.
        let settings = json!({
            "left_open": true,
            "right_open": true,
            "whats_new_enabled": false,
            "prepare_previews": "always",
        });
        fs::write(self.config().join("prefs.json"), settings.to_string())?;
        Ok(())
    }
}

fn copy_folder(from: &Path, to: &Path, except: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let path = entry?.path();
        let Some(name) = path.file_name().filter(|_| path != except) else { continue };
        if path.is_dir() {
            copy_folder(&path, &to.join(name), except)?;
        } else {
            fs::copy(&path, to.join(name))?;
        }
    }
    Ok(())
}

/// Removes the folders of earlier starts that were stopped halfway. The name has the number of the process.
fn remove_leftovers(temp: &Path) -> Result<()> {
    let running = super::usage::running()?;
    for entry in fs::read_dir(temp)?.flatten() {
        let name = entry.file_name();
        let process = name.to_str().and_then(|name| name.strip_prefix(PREFIX)?.parse::<u32>().ok());
        if process.is_some_and(|id| !running.contains(&id)) {
            // It can be the folder of another user.
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    Ok(())
}

impl Drop for Place {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!("could not remove {}: {error}", self.root.display());
        }
    }
}

fn write_library(file: &Path, storage: &Path, pdfs: Pdfs) -> Result<()> {
    let scans = if pdfs == Pdfs::Text { Vec::new() } else { (0..SCANS).map(scanned_pages).collect::<Result<Vec<_>>>()? };
    let path = file.to_str().ok_or_else(|| anyhow!("{} is not valid text", file.display()))?;
    let db = RusqliteBackend::open_library(path)?;
    db.begin_transaction()?;
    for paper in 0..PAPERS {
        let scanned = match pdfs {
            Pdfs::Text => false,
            Pdfs::Scanned => true,
            Pdfs::Mixed => paper % 3 == 0,
        };
        let pdf = if scanned { picture_pdf(&scans[paper % SCANS]) } else { text_pdf(paper, 3 + paper % 10)? };
        let key = format!("AT{paper:06}");
        fs::create_dir(storage.join(&key))?;
        fs::write(storage.join(&key).join("paper.pdf"), pdf)?;
        insert_paper(&db, paper, &key)?;
    }
    db.commit()?;
    rebuild_search_index(&db)?;
    // Otherwise the last changes can be in a second file next to the library.
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    Ok(())
}

fn insert_paper(db: &RusqliteBackend, paper: usize, attachment: &str) -> Result<()> {
    let (key, title, year) = (format!("SY{paper:06}"), title(paper), 2000 + paper % 25);
    let added = format!("2025-01-01T{:02}:{:02}:00Z", paper / 60, paper % 60);
    let mut words = Words(paper as u64);
    let data = json!({
        "key": key,
        "itemType": "journalArticle",
        "title": title,
        "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": format!("Author{paper}") }],
        "publicationTitle": "Journal of Made-up Results",
        "date": year.to_string(),
        "abstractNote": words.line(900),
        "dateAdded": added,
        "dateModified": added,
    });
    let file = json!({
        "key": attachment,
        "itemType": "attachment",
        "parentItem": key,
        "title": "paper.pdf",
        "linkMode": "imported_file",
        "contentType": "application/pdf",
        "dateAdded": added,
        "dateModified": added,
    });
    let text = |s: &str| SqlValue::Text(s.to_owned());
    let insert = "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, \
                  date_added, date_modified, deleted, library_id) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 1)";
    db.execute(
        insert,
        &[
            text(&key),
            text("journalArticle"),
            SqlValue::Null,
            text(&title),
            text(&format!("Author{paper}")),
            SqlValue::Integer(year as i64),
            text("Journal of Made-up Results"),
            text(&data.to_string()),
            text(&added),
            text(&added),
        ],
    )?;
    db.execute(
        insert,
        &[
            text(attachment),
            text("attachment"),
            text(&key),
            text("paper.pdf"),
            text(""),
            SqlValue::Null,
            SqlValue::Null,
            text(&file.to_string()),
            text(&added),
            text(&added),
        ],
    )?;
    insert_attachment_row(db, attachment, "imported_file", Some("application/pdf"), Some("storage:paper.pdf"), None)?;
    Ok(())
}

fn title(paper: usize) -> String {
    format!("Paper {paper:03}")
}

/// Random words and numbers that are the same in every run.
struct Words(u64);

impl Words {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn line(&mut self, letters: usize) -> String {
        let mut line = String::new();
        while line.len() < letters {
            line.push_str(WORDS[(self.next() % WORDS.len() as u64) as usize]);
            line.push(' ');
        }
        line
    }
}

/// The objects of a PDF file, numbered from 1 in the order they are added.
struct Pdf {
    bytes: Vec<u8>,
    places: Vec<usize>,
}

impl Pdf {
    fn new() -> Self {
        Self { bytes: b"%PDF-1.4\n".to_vec(), places: Vec::new() }
    }

    fn object(&mut self, body: &str) -> usize {
        self.places.push(self.bytes.len());
        let id = self.places.len();
        self.bytes.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        id
    }

    fn stream(&mut self, entries: &str, content: &[u8]) -> usize {
        self.places.push(self.bytes.len());
        let id = self.places.len();
        let head = format!("{id} 0 obj\n<< {entries} /Length {} >>\nstream\n", content.len());
        self.bytes.extend_from_slice(head.as_bytes());
        self.bytes.extend_from_slice(content);
        self.bytes.extend_from_slice(b"\nendstream\nendobj\n");
        id
    }

    /// Adds the list of the pages. Each page names the resources and the content stream that it uses.
    fn finish(mut self, pages: &[(String, usize)]) -> Vec<u8> {
        let list = self.places.len() + pages.len() + 1;
        let mut kids = String::new();
        for (resources, content) in pages {
            let id = self.object(&format!(
                "<< /Type /Page /Parent {list} 0 R /MediaBox [0 0 {} {}] /Resources << {resources} >> \
                 /Contents {content} 0 R >>",
                PAGE.0, PAGE.1
            ));
            let _ = write!(kids, "{id} 0 R ");
        }
        self.object(&format!("<< /Type /Pages /Count {} /Kids [{kids}] >>", pages.len()));
        let root = self.object(&format!("<< /Type /Catalog /Pages {list} 0 R >>"));
        let table = self.bytes.len();
        let mut end = format!("xref\n0 {}\n0000000000 65535 f \n", self.places.len() + 1);
        for place in &self.places {
            let _ = writeln!(end, "{place:010} 00000 n ");
        }
        let _ = write!(
            end,
            "trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{table}\n%%EOF\n",
            self.places.len() + 1
        );
        self.bytes.extend_from_slice(end.as_bytes());
        self.bytes
    }

    /// Adds a font with its file inside, as most papers have it.
    fn font(&mut self, name: &str, file: &[u8]) -> Result<usize> {
        let face = ttf_parser::Face::parse(file, 0).with_context(|| format!("cannot read the font {name}"))?;
        let unit = 1000.0 / f32::from(face.units_per_em());
        let size = |units: i16| (f32::from(units) * unit).round();
        let widths = (32..127u8).fold(String::new(), |mut all, letter| {
            let wide = face.glyph_index(char::from(letter)).and_then(|glyph| face.glyph_hor_advance(glyph));
            let _ = write!(all, "{} ", (f32::from(wide.unwrap_or(0)) * unit).round());
            all
        });
        let (up, down, frame) = (size(face.ascender()), size(face.descender()), face.global_bounding_box());
        let frame = [frame.x_min, frame.y_min, frame.x_max, frame.y_max].map(size);
        let data = self.stream(&format!("/Length1 {}", file.len()), file);
        let about = self.object(&format!(
            "<< /Type /FontDescriptor /FontName /{name} /Flags 32 /FontBBox [{} {} {} {}] /ItalicAngle 0 \
             /Ascent {up} /Descent {down} /CapHeight {up} /StemV 80 /FontFile2 {data} 0 R >>",
            frame[0], frame[1], frame[2], frame[3]
        ));
        Ok(self.object(&format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /{name} /Encoding /WinAnsiEncoding /FirstChar 32 \
             /LastChar 126 /Widths [{widths}] /FontDescriptor {about} 0 R >>"
        )))
    }
}

/// Two columns of text with a figure on every page, and a title over a coloured bar on the first one.
fn text_pdf(paper: usize, pages: usize) -> Result<Vec<u8>> {
    let mut pdf = Pdf::new();
    let mut words = Words(paper as u64);
    let body = pdf.font("Body", BODY_FONTS[paper % BODY_FONTS.len()])?;
    let bold = pdf.font("Title", TITLE_FONT)?;
    let mut list = Vec::new();
    for page in 0..pages {
        let mut content = String::new();
        let mut top = 742.0;
        if page == 0 {
            let color = [paper % 3, paper % 4, paper % 5].map(|part| part as f32 * 0.16);
            let _ = write!(
                content,
                "{} {} {} rg 40 702 532 60 re f 1 g BT /F2 30 Tf 60 720 Td ({}) Tj ET 0 g\n",
                color[0],
                color[1],
                color[2],
                title(paper)
            );
            top = 682.0;
        }
        for (column, left) in [40.0, 312.0].into_iter().enumerate() {
            let mut y = top;
            while y > 42.0 {
                if column == 1 && y < top - 200.0 && y > top - 212.0 {
                    for curve in 0..3 {
                        let _ = write!(content, "{} {} 0.5 RG {left} {} m ", curve as f32 * 0.4, 0.3, y - 60.0);
                        for step in 1..40 {
                            let height = (words.next() % 100) as f32;
                            let _ = write!(content, "{} {} l ", left + step as f32 * 6.2, y - 110.0 + height);
                        }
                        content.push_str("S\n");
                    }
                    y -= 130.0;
                }
                let _ = writeln!(content, "BT /F1 8.6 Tf {left} {y} Td ({}) Tj ET", words.line(46));
                y -= 11.5;
            }
        }
        let content = pdf.stream("", content.as_bytes());
        list.push((format!("/Font << /F1 {body} 0 R /F2 {bold} 0 R >>"), content));
    }
    Ok(pdf.finish(&list))
}

struct Picture {
    width: u32,
    height: u32,
    jpeg: Vec<u8>,
}

/// The pages of a paper as a scanner would save them: pictures with some noise.
fn scanned_pages(paper: usize) -> Result<Vec<Picture>> {
    let source = Arc::new(text_pdf(paper, SCAN_PAGES)?);
    let mut noise = Words(paper as u64);
    (0..SCAN_PAGES)
        .map(|page| {
            let (width, height, pixels) =
                rasterize_page_bgra(&source, page, SCAN_DPI / 72.0, 0, PageAppearance::Normal)
                    .ok_or_else(|| anyhow!("cannot draw page {page} of a made-up PDF"))?;
            let rgb: Vec<u8> = pixels
                .chunks_exact(4)
                .flat_map(|pixel| {
                    let darker = (noise.next() % 28) as u8;
                    [pixel[2], pixel[1], pixel[0]].map(|part| part.saturating_sub(darker))
                })
                .collect();
            let mut jpeg = Vec::new();
            JpegEncoder::new_with_quality(&mut jpeg, 80).encode(&rgb, width, height, ExtendedColorType::Rgb8)?;
            Ok(Picture { width, height, jpeg })
        })
        .collect()
}

fn picture_pdf(pages: &[Picture]) -> Vec<u8> {
    let mut pdf = Pdf::new();
    let list: Vec<(String, usize)> = pages
        .iter()
        .map(|page| {
            let entries = format!(
                "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 \
                 /Filter /DCTDecode",
                page.width, page.height
            );
            let picture = pdf.stream(&entries, &page.jpeg);
            let content = pdf.stream("", format!("q {} 0 0 {} 0 0 cm /Im0 Do Q", PAGE.0, PAGE.1).as_bytes());
            (format!("/XObject << /Im0 {picture} 0 R >>"), content)
        })
        .collect();
    pdf.finish(&list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_ui_reader::pdf_engine::PdfDocumentData;

    #[test]
    fn the_made_up_pdfs_have_text_and_scans_have_pictures() {
        let text = PdfDocumentData::from_bytes(text_pdf(7, 3).unwrap()).unwrap();
        assert_eq!(text.page_count(), 3);
        assert!(!text.search_document("Paper 007").is_empty());

        let pages = scanned_pages(7).unwrap();
        let scan = picture_pdf(&pages);
        let document = PdfDocumentData::from_bytes(scan.clone()).unwrap();
        assert_eq!(document.page_count(), SCAN_PAGES);
        assert!(document.search_document("Paper 007").is_empty());
        let (_, _, pixels) = rasterize_page_bgra(&Arc::new(scan), 0, 0.5, 0, PageAppearance::Normal).unwrap();
        let dark = pixels.chunks_exact(4).filter(|pixel| pixel[0] < 150).count();
        assert!(dark > 1000, "the picture is on the page");
    }
}

//! Pure-Rust Zinc GPUI browser/WebAssembly application (`zn-gpui-web`).
//!
//! Compiles directly from the `gpui-rs` desktop crates (`zn-ui-theme`, `zn-cite`, `zn-notes`,
//! `zn-bbt`, `hayro 0.8`) onto Zed's `gpui_web` + `gpui_wgpu` (WebGPU / WebGL2) backend
//! targeting `wasm32-unknown-unknown` — zero SolidJS, zero GPUIX, zero `pdfium.wasm`.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, ImageSource,
    InteractiveElement, IntoElement, ParentElement, Render, RenderImage, SharedString,
    StatefulInteractiveElement, Styled, Window, WindowBounds, WindowOptions, div, img, px, size,
};
use hayro::hayro_interpret::{InterpreterSettings, TransformExt};
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};
use image::{Frame, RgbaImage};
use serde_json::{Value, json};
use smallvec::smallvec;
use zn_cite::hayagriva_format_json;
use zn_notes::html_to_markdown;
use zn_ui_theme::bidi::{auto_bidi, is_rtl};
use zn_ui_theme::{
    ButtonVariant, ColorSchemeId, FontChoice, ThemeMode, ThemeTokens, WhenExt, ZincAssets,
    ZnTextInput, bind_text_input_keys, button, card_surface, count_badge, divider, icon,
    icon_button, register_bundled_fonts, with_alpha,
};

static DEMO_PDF_BYTES: &[u8] = include_bytes!("../../../../gpui-ui/web/demo-article.pdf");
static APA_CSL: &str = include_str!("../../../../core/test/cite/fixtures/apa.csl");
static VANCOUVER_CSL: &str = include_str!("../../../../core/test/cite/fixtures/vancouver.csl");
static LOCALE_EN_US: &str = include_str!("../../../../core/test/cite/fixtures/locales-en-US.xml");

#[derive(Clone, Debug)]
struct DemoItem {
    key: &'static str,
    title: &'static str,
    authors: &'static str,
    first_author_family: &'static str,
    first_author_given: &'static str,
    publication: &'static str,
    year: i32,
    doi: &'static str,
    collection: &'static str,
    tags: &'static [&'static str],
    abstract_text: &'static str,
    note_html: &'static str,
    has_pdf: bool,
    starred: bool,
    language: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveTab {
    Library,
    Reader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailTab {
    Details,
    Cite,
    Notes,
    Bibtex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CiteStyleChoice {
    Apa,
    Vancouver,
}

impl CiteStyleChoice {
    fn label(self) -> &'static str {
        match self {
            Self::Apa => "APA 7th",
            Self::Vancouver => "Vancouver",
        }
    }

    fn csl_xml(self) -> &'static str {
        match self {
            Self::Apa => APA_CSL,
            Self::Vancouver => VANCOUVER_CSL,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageTint {
    Paper,
    Sepia,
    Night,
}

impl PageTint {
    fn label(self) -> &'static str {
        match self {
            Self::Paper => "Paper",
            Self::Sepia => "Sepia",
            Self::Night => "Dark",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Paper => Self::Sepia,
            Self::Sepia => Self::Night,
            Self::Night => Self::Paper,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarFilter {
    All,
    Starred,
    Collection(&'static str),
    Tag(&'static str),
}

fn demo_items() -> Vec<DemoItem> {
    vec![
        DemoItem {
            key: "GVJR3R9N",
            title: "Deep learning in clinical research: a short demo review",
            authors: "Borakati, A., Patel, R., & Chen, L.",
            first_author_family: "Borakati",
            first_author_given: "Aditya",
            publication: "Journal of Clinical AI",
            year: 2026,
            doi: "10.1000/zinc.2026.001",
            collection: "Clinical AI",
            tags: &["clinical", "deep-learning", "review"],
            abstract_text: "A concise overview of modern deep learning architectures applied to clinical trials, diagnostic imaging, and evidence synthesis workflows.",
            note_html: "<h2>Key Takeaways</h2><p>Transformer models improve <strong>screening recall</strong> while preserving transparent audit trails.</p><ul><li>Zero-copy Rust core shared across desktop &amp; browser</li><li>Pure-Rust PDF rendering via <code>hayro</code></li></ul>",
            has_pdf: true,
            starred: true,
            language: "en",
        },
        DemoItem {
            key: "LMFS2020",
            title: "Language Models are Few-Shot Learners",
            authors: "Brown, T., Mann, B., Ryder, N., et al.",
            first_author_family: "Brown",
            first_author_given: "Tom",
            publication: "Advances in Neural Information Processing Systems",
            year: 2020,
            doi: "10.48550/arXiv.2005.14165",
            collection: "Foundation Models",
            tags: &["transformers", "llm", "few-shot"],
            abstract_text: "Scaling up language models greatly improves task-agnostic, few-shot performance across a wide range of NLP benchmarks without gradient updates.",
            note_html: "<h3>Summary</h3><p>Demonstrates emergent in-context learning at 175B parameters.</p>",
            has_pdf: false,
            starred: true,
            language: "en",
        },
        DemoItem {
            key: "TOPO2019",
            title: "High-performance medicine: the convergence of human and artificial intelligence",
            authors: "Topol, E. J.",
            first_author_family: "Topol",
            first_author_given: "Eric J.",
            publication: "Nature Medicine",
            year: 2019,
            doi: "10.1038/s41591-018-0300-7",
            collection: "Clinical AI",
            tags: &["clinical", "medicine", "review"],
            abstract_text: "Reviews the integration of artificial intelligence across medical specialties, emphasizing clinician-AI collaboration and patient safety.",
            note_html: "<p>Foundational review on <em>high-performance medicine</em> and diagnostic accuracy.</p>",
            has_pdf: false,
            starred: false,
            language: "en",
        },
        DemoItem {
            key: "ARAB2025",
            title: "الذكاء الاصطناعي في الطب السريري وتحليل الصور الشعاعية",
            authors: "الحسن، م.، المنصور، س.",
            first_author_family: "Al-Hassan",
            first_author_given: "M.",
            publication: "المجلة العربية للعلوم الطبية",
            year: 2025,
            doi: "10.1000/zinc.ar.2025.04",
            collection: "Multilingual & RTL",
            tags: &["rtl", "arabic", "clinical"],
            abstract_text: "دراسة منهجية حول تطبيقات التعلم العميق في قراءة الصور الطبية وتحسين دقة التشخيص السريري.",
            note_html: "<p dir=\"rtl\">ملاحظة تجريبية لدعم اللغة العربية والاتجاه من اليمين إلى اليسار.</p>",
            has_pdf: false,
            starred: false,
            language: "ar",
        },
        DemoItem {
            key: "HEBR2024",
            title: "מחקר קליני בלמידת מכונה לזיהוי מוקדם של מחלות כבד",
            authors: "כהן, ד., לוי, י.",
            first_author_family: "Cohen",
            first_author_given: "D.",
            publication: "כתב העת הרפואי",
            year: 2024,
            doi: "10.1000/zinc.he.2024.09",
            collection: "Multilingual & RTL",
            tags: &["rtl", "hebrew", "clinical"],
            abstract_text: "הערכת מודלים של למידת מכונה לניבוי מוקדם של סיבוכים קליניים במחקרים רב-מרכזיים.",
            note_html: "<p dir=\"rtl\">הערת מחקר לבדיקת תמיכה מלאה בעברית בתצוגת WebAssembly.</p>",
            has_pdf: false,
            starred: false,
            language: "he",
        },
    ]
}

fn embedded_svg_icons() -> HashMap<String, Vec<u8>> {
    let entries: &[(&str, &str)] = &[
        ("book-open", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 7v14"/><path d="M3 18a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h5a4 4 0 0 1 4 4 4 4 0 0 1 4-4h5a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1h-6a3 3 0 0 0-3 3 3 3 0 0 0-3-3z"/></svg>"##),
        ("library", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m16 6 4 14"/><path d="M12 6v14"/><path d="M8 8v12"/><path d="M4 4v16"/></svg>"##),
        ("star", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2"/></svg>"##),
        ("folder", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/></svg>"##),
        ("tag", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12.586 2.586A2 2 0 0 0 11.172 2H4a2 2 0 0 0-2 2v7.172a2 2 0 0 0 .586 1.414l8.704 8.704a2.426 2.426 0 0 0 3.42 0l6.58-6.58a2.426 2.426 0 0 0 0-3.42z"/><circle cx="7.5" cy="7.5" r=".5" fill="#000"/></svg>"##),
        ("search", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>"##),
        ("file-text", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 9H8"/><path d="M16 13H8"/><path d="M16 17H8"/></svg>"##),
        ("sun", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/></svg>"##),
        ("moon", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>"##),
        ("palette", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="13.5" cy="6.5" r=".5" fill="#000"/><circle cx="17.5" cy="10.5" r=".5" fill="#000"/><circle cx="8.5" cy="7.5" r=".5" fill="#000"/><circle cx="6.5" cy="12.5" r=".5" fill="#000"/><path d="M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.926 0 1.648-.746 1.648-1.688 0-.437-.18-.835-.437-1.125-.29-.289-.438-.652-.438-1.125a1.64 1.64 0 0 1 1.668-1.668h1.996c3.051 0 5.555-2.503 5.555-5.554C21.965 6.012 17.461 2 12 2z"/></svg>"##),
        ("quote", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M16 3a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2 1 1 0 0 1 1 1v1a2 2 0 0 1-2 2 1 1 0 0 0-1 1v2a1 1 0 0 0 1 1 6 6 0 0 0 6-6V5a2 2 0 0 0-2-2z"/><path d="M5 3a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2 1 1 0 0 1 1 1v1a2 2 0 0 1-2 2 1 1 0 0 0-1 1v2a1 1 0 0 0 1 1 6 6 0 0 0 6-6V5a2 2 0 0 0-2-2z"/></svg>"##),
        ("chevron-left", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6"/></svg>"##),
        ("chevron-right", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>"##),
        ("zoom-in", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><line x1="21" x2="16.65" y1="21" y2="16.65"/><line x1="11" x2="11" y1="8" y2="14"/><line x1="8" x2="14" y1="11" y2="11"/></svg>"##),
        ("zoom-out", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><line x1="21" x2="16.65" y1="21" y2="16.65"/><line x1="8" x2="14" y1="11" y2="11"/></svg>"##),
        ("circle-help", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3"/><path d="M12 17h.01"/></svg>"##),
        ("panel-left", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 3v18"/></svg>"##),
        ("panel-right", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M15 3v18"/></svg>"##),
        ("x", r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>"##),
    ];
    entries
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.as_bytes().to_vec()))
        .collect()
}

fn format_item_citation(item: &DemoItem, style: CiteStyleChoice) -> (String, String) {
    let csl_item = json!({
        "id": item.key,
        "type": "article-journal",
        "title": item.title,
        "author": [{ "family": item.first_author_family, "given": item.first_author_given }],
        "container-title": item.publication,
        "issued": { "date-parts": [[item.year]] },
        "DOI": item.doi,
    });
    let bib_req = json!({
        "styleXml": style.csl_xml(),
        "locales": { "en-US": LOCALE_EN_US },
        "lang": "en-US",
        "items": [csl_item.clone()],
        "mode": "bibliography",
        "formats": ["text"]
    });
    let cite_req = json!({
        "styleXml": style.csl_xml(),
        "locales": { "en-US": LOCALE_EN_US },
        "lang": "en-US",
        "items": [csl_item],
        "mode": "citation",
        "formats": ["text"]
    });
    let inline = hayagriva_format_json(&cite_req.to_string())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| format!("({}, {})", item.first_author_family, item.year));
    let bib = hayagriva_format_json(&bib_req.to_string())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| format!("{} ({}). {}. {}.", item.authors, item.year, item.title, item.publication));
    (inline.trim().to_owned(), bib.trim().to_owned())
}

fn generate_citekey(item: &DemoItem) -> String {
    let family: String = item
        .first_author_family
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let slug: String = item
        .title
        .split_whitespace()
        .find(|w| w.len() > 3 && w.chars().all(|c| c.is_ascii_alphabetic()))
        .unwrap_or("paper")
        .to_ascii_lowercase();
    format!("{}{}{}", if family.is_empty() { "ref" } else { &family }, item.year, slug)
}

fn format_bibtex(item: &DemoItem) -> String {
    let key = generate_citekey(item);
    format!(
        "@article{{{key},\n  author = {{{}}},\n  title = {{{}}},\n  journal = {{{}}},\n  year = {{{}}},\n  doi = {{{}}}\n}}",
        item.authors, item.title, item.publication, item.year, item.doi
    )
}

fn render_demo_pdf_page(page_index: usize, scale: f32, tint: PageTint) -> Option<(u32, u32, Arc<RenderImage>, usize)> {
    let bytes = Arc::new(DEMO_PDF_BYTES.to_vec());
    let pdf = Pdf::new(bytes).ok()?;
    let pages = pdf.pages();
    let total_pages = pages.len();
    let page = pages.get(page_index.min(total_pages.saturating_sub(1)))?;
    let (pw, ph) = page.render_dimensions();
    let eff_scale = scale.clamp(0.75, 2.25);
    let fw = ((pw * eff_scale) as u16).max(1);
    let fh = ((ph * eff_scale) as u16).max(1);
    let transform = Affine::scale(eff_scale as f64) * page.initial_transform(true).to_kurbo();

    let cache = RenderCache::new();
    let mut ctx = RenderContext::new(fw, fh);
    render_into(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &mut ctx,
        transform,
    );
    ctx.flush();

    let mut pm = Pixmap::new(ctx.width(), ctx.height());
    ctx.render_with(
        &mut pm,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        },
    );
    let w = pm.width() as u32;
    let h = pm.height() as u32;
    let mut buf = pm.take_rgba8(hayro::vello_cpu::peniko::ImageAlphaType::AlphaPremultiplied);

    // Convert RGBA -> BGRA (GPUI RenderImage expects BGRA8) + apply Paper/Sepia/Night tint
    for px_chunk in buf.chunks_exact_mut(4) {
        let (r, g, b) = match tint {
            PageTint::Paper => (px_chunk[0], px_chunk[1], px_chunk[2]),
            PageTint::Sepia => (
                px_chunk[0],
                ((px_chunk[1] as u16 * 246) / 255) as u8,
                ((px_chunk[2] as u16 * 228) / 255) as u8,
            ),
            PageTint::Night => (
                255u8.saturating_sub(px_chunk[0]).saturating_add(24).min(242),
                255u8.saturating_sub(px_chunk[1]).saturating_add(23).min(238),
                255u8.saturating_sub(px_chunk[2]).saturating_add(21).min(232),
            ),
        };
        px_chunk[0] = b;
        px_chunk[1] = g;
        px_chunk[2] = r;
    }

    let img_buf = RgbaImage::from_raw(w, h, buf)?;
    Some((w, h, Arc::new(RenderImage::new(smallvec![Frame::new(img_buf)])), total_pages))
}

pub struct ZincWebApp {
    focus_handle: FocusHandle,
    mode: ThemeMode,
    scheme: ColorSchemeId,
    active_tab: ActiveTab,
    detail_tab: DetailTab,
    cite_style: CiteStyleChoice,
    filter: SidebarFilter,
    show_sidebar: Option<bool>,
    show_inspector: Option<bool>,
    items: Vec<DemoItem>,
    selected_key: String,
    search_input: Entity<ZnTextInput>,
    pdf_page: usize,
    pdf_total_pages: usize,
    pdf_scale: f32,
    pdf_tint: PageTint,
    pdf_render: Option<(u32, u32, Arc<RenderImage>)>,
}

impl ZincWebApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let items = demo_items();
        let selected_key = items[0].key.to_owned();
        let search_input = cx.new(|cx| ZnTextInput::new("Search titles, authors, tags…", cx));
        Self {
            focus_handle: cx.focus_handle(),
            mode: ThemeMode::Light,
            scheme: ColorSchemeId::Paper,
            active_tab: ActiveTab::Library,
            detail_tab: DetailTab::Details,
            cite_style: CiteStyleChoice::Apa,
            filter: SidebarFilter::All,
            show_sidebar: None,
            show_inspector: None,
            items,
            selected_key,
            search_input,
            pdf_page: 0,
            pdf_total_pages: 3,
            pdf_scale: 1.35,
            pdf_tint: PageTint::Paper,
            pdf_render: None,
        }
    }

    fn apply_theme(&self, cx: &mut Context<Self>) {
        let tokens = ThemeTokens::build(self.mode, self.scheme, "", FontChoice::Inter, 14.0);
        cx.set_global(tokens);
        cx.notify();
    }

    fn ensure_pdf_rendered(&mut self) {
        if self.pdf_render.is_none() {
            if let Some((w, h, img_ref, total)) =
                render_demo_pdf_page(self.pdf_page, self.pdf_scale, self.pdf_tint)
            {
                self.pdf_total_pages = total;
                self.pdf_render = Some((w, h, img_ref));
            }
        }
    }

    fn filtered_items(&self, cx: &Context<Self>) -> Vec<&DemoItem> {
        let q = self.search_input.read(cx).text().trim().to_ascii_lowercase();
        self.items
            .iter()
            .filter(|it| match self.filter {
                SidebarFilter::All => true,
                SidebarFilter::Starred => it.starred,
                SidebarFilter::Collection(col) => it.collection == col,
                SidebarFilter::Tag(tag) => it.tags.contains(&tag),
            })
            .filter(|it| {
                q.is_empty()
                    || it.title.to_ascii_lowercase().contains(&q)
                    || it.authors.to_ascii_lowercase().contains(&q)
                    || it.publication.to_ascii_lowercase().contains(&q)
                    || it.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    fn selected_item(&self) -> Option<&DemoItem> {
        self.items
            .iter()
            .find(|i| i.key == self.selected_key)
            .or_else(|| self.items.first())
    }
}

impl Focusable for ZincWebApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ZincWebApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.active_tab == ActiveTab::Reader {
            self.ensure_pdf_rendered();
        }
        let theme = cx.global::<ThemeTokens>().clone();
        let filtered = self.filtered_items(cx);
        let selected = self.selected_item().cloned();

        let viewport_w: f32 = window.viewport_size().width.into();
        let is_compact = viewport_w < 960.0;
        let is_narrow = viewport_w < 680.0;

        let sidebar_visible = match self.show_sidebar {
            Some(v) => v,
            None => !is_narrow,
        };
        let inspector_visible = match self.show_inspector {
            Some(v) => v,
            None => !is_compact,
        };

        // Ensure the center item list always has breathing room (>= 300px) when multiple panes are open.
        let mut show_left = sidebar_visible;
        let mut show_right = inspector_visible;
        let left_w = if viewport_w < 1100.0 { 196.0 } else { 224.0 };
        let right_w = if viewport_w < 1100.0 { 290.0 } else { 340.0 };
        if show_left && show_right && viewport_w - left_w - right_w < 300.0 {
            if self.show_inspector == Some(true) {
                show_left = false;
            } else {
                show_right = false;
            }
        }
        let left_w = left_w.min((viewport_w * 0.42).max(160.0));
        let right_w = right_w.min((viewport_w * 0.55).max(240.0));

        let top_bar = div()
            .h(px(42.))
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .px(px(10.))
            .bg(theme.topbar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        icon_button(
                            "toggle-sidebar",
                            "panel-left",
                            28.,
                            15.,
                            show_left && self.active_tab == ActiveTab::Library,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.show_sidebar = Some(!show_left);
                            if !show_left && is_compact {
                                this.show_inspector = Some(false);
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(4.))
                            .child(icon("library", 15., theme.primary))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child("Zinc"),
                            ),
                    )
                    .child(
                        button(
                            "tab-library",
                            "Library",
                            Some("book-open"),
                            if self.active_tab == ActiveTab::Library {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            },
                            26.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.active_tab = ActiveTab::Library;
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            "tab-reader",
                            "PDF",
                            Some("file-text"),
                            if self.active_tab == ActiveTab::Reader {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            },
                            26.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.active_tab = ActiveTab::Reader;
                            this.ensure_pdf_rendered();
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        icon_button(
                            "btn-theme",
                            if self.mode == ThemeMode::Dark {
                                "sun"
                            } else {
                                "moon"
                            },
                            28.,
                            15.,
                            false,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.mode = if this.mode == ThemeMode::Dark {
                                ThemeMode::Light
                            } else {
                                ThemeMode::Dark
                            };
                            this.apply_theme(cx);
                        })),
                    )
                    .child(
                        icon_button(
                            "toggle-inspector",
                            "panel-right",
                            28.,
                            15.,
                            show_right && self.active_tab == ActiveTab::Library,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.show_inspector = Some(!show_right);
                            if !show_right && is_compact {
                                this.show_sidebar = Some(false);
                            }
                            cx.notify();
                        })),
                    ),
            );

        let body: gpui::AnyElement = if self.active_tab == ActiveTab::Reader {
            let page_num = self.pdf_page + 1;
            let total_pages = self.pdf_total_pages;
            let zoom_pct = (self.pdf_scale * 100.0).round() as i32;
            let page_view = if let Some((w, h, ref img_ref)) = self.pdf_render {
                div()
                    .rounded(px(6.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .shadow(theme.raised_shadow())
                    .child(
                        img(ImageSource::Render(Arc::clone(img_ref)))
                            .w(px(w as f32 * 0.72))
                            .h(px(h as f32 * 0.72)),
                    )
                    .into_any_element()
            } else {
                div()
                    .p(px(24.))
                    .text_color(theme.muted_foreground)
                    .child("Loading page…")
                    .into_any_element()
            };

            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .bg(theme.canvas)
                .child(
                    div()
                        .h(px(40.))
                        .px(px(14.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(theme.muted)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    button(
                                        "pdf-prev",
                                        "Prev",
                                        Some("chevron-left"),
                                        ButtonVariant::Outline,
                                        26.,
                                        &theme,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.pdf_page > 0 {
                                            this.pdf_page -= 1;
                                            this.pdf_render = None;
                                            this.ensure_pdf_rendered();
                                            cx.notify();
                                        }
                                    })),
                                )
                                .child(
                                    div()
                                        .px(px(8.))
                                        .text_size(px(12.))
                                        .text_color(theme.foreground)
                                        .child(format!("Page {page_num} of {total_pages}")),
                                )
                                .child(
                                    button(
                                        "pdf-next",
                                        "Next",
                                        Some("chevron-right"),
                                        ButtonVariant::Outline,
                                        26.,
                                        &theme,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.pdf_page + 1 < this.pdf_total_pages {
                                            this.pdf_page += 1;
                                            this.pdf_render = None;
                                            this.ensure_pdf_rendered();
                                            cx.notify();
                                        }
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    button(
                                        "pdf-zoom-out",
                                        "-",
                                        Some("zoom-out"),
                                        ButtonVariant::Outline,
                                        26.,
                                        &theme,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pdf_scale = (this.pdf_scale - 0.2).max(0.75);
                                        this.pdf_render = None;
                                        this.ensure_pdf_rendered();
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{zoom_pct}%")),
                                )
                                .child(
                                    button(
                                        "pdf-zoom-in",
                                        "+",
                                        Some("zoom-in"),
                                        ButtonVariant::Outline,
                                        26.,
                                        &theme,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pdf_scale = (this.pdf_scale + 0.2).min(2.2);
                                        this.pdf_render = None;
                                        this.ensure_pdf_rendered();
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    button(
                                        "pdf-tint",
                                        self.pdf_tint.label(),
                                        Some("palette"),
                                        ButtonVariant::Outline,
                                        26.,
                                        &theme,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pdf_tint = this.pdf_tint.next();
                                        this.pdf_render = None;
                                        this.ensure_pdf_rendered();
                                        cx.notify();
                                    })),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("pdf-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(20.))
                        .flex()
                        .justify_center()
                        .items_start()
                        .child(page_view),
                )
                .into_any_element()
        } else {
            // Left Sidebar
            let collections = ["Clinical AI", "Foundation Models", "Multilingual & RTL"];
            let tags = ["clinical", "deep-learning", "transformers", "review", "rtl"];
            let starred_count = self.items.iter().filter(|i| i.starred).count();
            let all_count = self.items.len();

            let mut sidebar = div()
                .w(px(left_w))
                .flex_none()
                .h_full()
                .overflow_hidden()
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(10.))
                .bg(theme.muted)
                .child(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("LIBRARY"),
                )
                .child(self.sidebar_row(
                    "sb-all",
                    "My Library",
                    "library",
                    all_count,
                    self.filter == SidebarFilter::All,
                    SidebarFilter::All,
                    &theme,
                    cx,
                ))
                .child(self.sidebar_row(
                    "sb-starred",
                    "Starred",
                    "star",
                    starred_count,
                    self.filter == SidebarFilter::Starred,
                    SidebarFilter::Starred,
                    &theme,
                    cx,
                ))
                .child(div().my(px(6.)).child(divider(&theme)))
                .child(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("COLLECTIONS"),
                );

            for (idx, col) in collections.iter().enumerate() {
                let c_count = self.items.iter().filter(|i| i.collection == *col).count();
                sidebar = sidebar.child(self.sidebar_row(
                    SharedString::from(format!("sb-col-{idx}")),
                    *col,
                    "folder",
                    c_count,
                    self.filter == SidebarFilter::Collection(col),
                    SidebarFilter::Collection(col),
                    &theme,
                    cx,
                ));
            }

            sidebar = sidebar
                .child(div().my(px(6.)).child(divider(&theme)))
                .child(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("TAGS"),
                );

            let mut tag_wrap = div().flex().flex_wrap().gap(px(4.)).px(px(6.));
            for (idx, tag) in tags.iter().enumerate() {
                let active = self.filter == SidebarFilter::Tag(tag);
                let t = *tag;
                tag_wrap = tag_wrap.child(
                    div()
                        .id(SharedString::from(format!("sb-tag-{idx}")))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded_full()
                        .border_1()
                        .border_color(if active { theme.primary } else { theme.border })
                        .bg(if active { theme.primary_tint } else { theme.card })
                        .text_size(px(11.))
                        .text_color(if active { theme.primary } else { theme.foreground })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.filter = if this.filter == SidebarFilter::Tag(t) {
                                SidebarFilter::All
                            } else {
                                SidebarFilter::Tag(t)
                            };
                            cx.notify();
                        }))
                        .child(format!("#{tag}")),
                );
            }
            sidebar = sidebar.child(tag_wrap);

            // Center Item List
            let mut list_col = div()
                .id("center-list-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.));

            for item in &filtered {
                let is_sel = selected.as_ref().is_some_and(|s| s.key == item.key);
                let key_owned = item.key.to_owned();
                let key_star = item.key.to_owned();
                let title_rtl = is_rtl(item.title);
                let mut card = card_surface(&theme)
                    .id(SharedString::from(format!("card-{}", item.key)))
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .cursor_pointer()
                    .when(is_sel, |d| {
                        d.border_color(theme.primary)
                            .shadow(theme.selected_card_shadow())
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_key = key_owned.clone();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .when(title_rtl, |d| d.text_right())
                                    .child(auto_bidi(item.title)),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("star-{}", item.key)))
                                    .p(px(3.))
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(it) =
                                            this.items.iter_mut().find(|i| i.key == key_star)
                                        {
                                            it.starred = !it.starred;
                                        }
                                        cx.notify();
                                    }))
                                    .child(icon(
                                        "star",
                                        14.,
                                        if item.starred {
                                            theme.orange
                                        } else {
                                            theme.muted_foreground
                                        },
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .when(title_rtl, |d| d.text_right())
                            .child(format!(
                                "{} · {} · {}",
                                auto_bidi(item.authors),
                                auto_bidi(item.publication),
                                item.year
                            )),
                    );

                let mut footer = div().flex().items_center().justify_between().gap(px(6.)).mt(px(2.));
                let mut tag_row = div().flex().flex_wrap().gap(px(4.));
                for tag in item.tags {
                    tag_row = tag_row.child(
                        div()
                            .px(px(6.))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(theme.muted)
                            .text_size(px(10.5))
                            .text_color(theme.muted_foreground)
                            .child(format!("#{tag}")),
                    );
                }
                footer = footer.child(tag_row);
                if item.has_pdf {
                    footer = footer.child(
                        button(
                            SharedString::from(format!("open-pdf-{}", item.key)),
                            "Open PDF",
                            Some("file-text"),
                            ButtonVariant::Outline,
                            24.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.active_tab = ActiveTab::Reader;
                            this.ensure_pdf_rendered();
                            cx.notify();
                        })),
                    );
                }
                card = card.child(footer);
                list_col = list_col.child(card);
            }

            let center_pane = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .bg(theme.canvas)
                .child(
                    div()
                        .h(px(42.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .child(icon("search", 14., theme.muted_foreground))
                        .child(div().flex_1().min_w_0().child(self.search_input.clone()))
                        .child(count_badge(filtered.len() as i64, &theme)),
                )
                .child(list_col);

            // Right Detail Pane
            let mut layout = div().flex_1().min_h_0().flex().flex_row().overflow_hidden();
            if show_left {
                layout = layout
                    .child(sidebar)
                    .child(div().w(px(1.)).h_full().flex_none().bg(theme.border));
            }
            layout = layout.child(center_pane);
            if show_right {
                let right_pane = self.render_detail_pane(selected.as_ref(), right_w, &theme, cx);
                layout = layout
                    .child(div().w(px(1.)).h_full().flex_none().bg(theme.border))
                    .child(right_pane);
            }
            layout.into_any_element()
        };

        div()
            .id("zinc-web-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_sans.clone())
            .child(top_bar)
            .child(body)
    }
}

impl ZincWebApp {
    #[allow(clippy::too_many_arguments)]
    fn sidebar_row(
        &self,
        id: impl Into<gpui::ElementId>,
        label: &'static str,
        icon_name: &'static str,
        count: usize,
        active: bool,
        target: SidebarFilter,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        div()
            .id(id)
            .h(px(30.))
            .px(px(8.))
            .rounded(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .cursor_pointer()
            .when(active, |d| {
                d.bg(theme.card)
                    .border_1()
                    .border_color(theme.border)
                    .shadow(theme.sm_shadow())
            })
            .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.filter = target.clone();
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .min_w_0()
                    .child(icon(
                        icon_name,
                        14.,
                        if active {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(theme.foreground)
                            .child(label),
                    ),
            )
            .child(count_badge(count as i64, theme))
    }

    fn render_detail_pane(
        &self,
        selected: Option<&DemoItem>,
        width_px: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut pane = div()
            .w(px(width_px))
            .flex_none()
            .h_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(theme.background);

        let tabs = [
            (DetailTab::Details, "Details"),
            (DetailTab::Cite, "Cite"),
            (DetailTab::Notes, "Notes"),
            (DetailTab::Bibtex, "BibTeX"),
        ];
        let mut tab_bar = div()
            .h(px(42.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(4.))
            .border_b_1()
            .border_color(theme.border);
        for (tab, label) in tabs {
            let active = self.detail_tab == tab;
            tab_bar = tab_bar.child(
                button(
                    SharedString::from(format!("detail-tab-{label}")),
                    label,
                    None,
                    if active {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    },
                    26.,
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.detail_tab = tab;
                    cx.notify();
                })),
            );
        }
        pane = pane.child(tab_bar);

        let Some(item) = selected else {
            return pane.child(
                div()
                    .p(px(16.))
                    .text_color(theme.muted_foreground)
                    .child("Select an item to view its details."),
            );
        };

        let rtl = is_rtl(item.title);
        let content: gpui::AnyElement = match self.detail_tab {
            DetailTab::Details => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .when(rtl, |d| d.text_right())
                        .child(auto_bidi(item.title)),
                )
                .child(detail_field("Authors", &auto_bidi(item.authors), rtl, theme))
                .child(detail_field("Publication", &auto_bidi(item.publication), rtl, theme))
                .child(detail_field("Year", &item.year.to_string(), false, theme))
                .child(detail_field("DOI", item.doi, false, theme))
                .child(detail_field("Citekey", &generate_citekey(item), false, theme))
                .child(detail_field("Language", item.language, false, theme))
                .child(divider(theme))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("ABSTRACT"),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme.foreground)
                        .when(rtl, |d| d.text_right())
                        .child(auto_bidi(item.abstract_text)),
                )
                .into_any_element(),
            DetailTab::Cite => {
                let (inline, bib) = format_item_citation(item, self.cite_style);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                button(
                                    "cite-apa",
                                    "APA 7th",
                                    Some("quote"),
                                    if self.cite_style == CiteStyleChoice::Apa {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Outline
                                    },
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cite_style = CiteStyleChoice::Apa;
                                    cx.notify();
                                })),
                            )
                            .child(
                                button(
                                    "cite-vancouver",
                                    "Vancouver",
                                    Some("quote"),
                                    if self.cite_style == CiteStyleChoice::Vancouver {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Outline
                                    },
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cite_style = CiteStyleChoice::Vancouver;
                                    cx.notify();
                                })),
                            ),
                    )
                    .child(detail_field(
                        &format!("In-text ({})", self.cite_style.label()),
                        &inline,
                        false,
                        theme,
                    ))
                    .child(
                        div()
                            .p(px(10.))
                            .rounded(px(8.))
                            .bg(theme.card)
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(12.5))
                            .text_color(theme.foreground)
                            .child(bib),
                    )
                    .into_any_element()
            }
            DetailTab::Notes => {
                let md = html_to_markdown(item.note_html);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child("NOTES"),
                    )
                    .child(
                        div()
                            .p(px(10.))
                            .rounded(px(8.))
                            .bg(theme.card)
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(12.5))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.foreground)
                            .when(rtl, |d| d.text_right())
                            .child(md),
                    )
                    .into_any_element()
            }
            DetailTab::Bibtex => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("BIBTEX EXPORT"),
                )
                .child(
                    div()
                        .p(px(10.))
                        .rounded(px(8.))
                        .bg(theme.card)
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(11.5))
                        .font_family(theme.font_mono.clone())
                        .text_color(theme.foreground)
                        .child(format_bibtex(item)),
                )
                .into_any_element(),
        };

        pane.child(
            div()
                .id("detail-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(14.))
                .child(content),
        )
    }
}

fn detail_field(label: &str, value: &str, rtl: bool, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(theme.foreground)
                .when(rtl, |d| d.text_right())
                .child(value.to_owned()),
        )
}

/// Construct the platform-appropriate GPUI `Application`.
///
/// On `wasm32`, uses single-threaded `gpui_web::WebPlatform::new(false)` directly (no `wasm_thread`
/// / `SharedArrayBuffer` / COOP+COEP headers required, compiles on stable Rust).
/// On desktop targets, uses `gpui_platform::application()`.
fn create_application() -> gpui::Application {
    #[cfg(target_arch = "wasm32")]
    {
        let platform = std::rc::Rc::new(gpui_web::WebPlatform::new(false));
        gpui::Application::with_platform(platform)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        gpui_platform::application()
    }
}

/// Launch the shared Rust GPUI app (runs identically on `gpui_web` WASM and desktop platforms).
pub fn run_zinc_web() {
    create_application()
        .with_assets(ZincAssets::from_embedded(embedded_svg_icons()))
        .run(|cx: &mut App| {
            register_bundled_fonts(cx);
            bind_text_input_keys(cx);
            cx.set_global(ThemeTokens::build(
                ThemeMode::Light,
                ColorSchemeId::Paper,
                "",
                FontChoice::Inter,
                14.0,
            ));

            let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
            let _ = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_window, cx| cx.new(ZincWebApp::new),
            );
            cx.activate(true);
        });
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    gpui_web::init_logging();
    run_zinc_web();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hayagriva_formats_demo_items_in_apa_and_vancouver() {
        let items = demo_items();
        let (apa_cite, apa_bib) = format_item_citation(&items[0], CiteStyleChoice::Apa);
        assert!(apa_cite.contains("2026"));
        assert!(apa_bib.contains("Borakati"));

        let (van_cite, van_bib) = format_item_citation(&items[0], CiteStyleChoice::Vancouver);
        assert!(van_cite.contains('1'));
        assert!(van_bib.contains("Journal of Clinical AI"));
    }

    #[test]
    fn hayro_renders_embedded_demo_pdf_page() {
        let rendered = render_demo_pdf_page(0, 1.0, PageTint::Paper);
        let (w, h, _img, total) = rendered.expect("embedded demo PDF should render");
        assert!(w > 100 && h > 100);
        assert_eq!(total, 3);
    }

    #[test]
    fn notes_html_to_markdown_and_rtl_items_present() {
        let items = demo_items();
        assert!(items.iter().any(|i| is_rtl(i.title) && i.language == "ar"));
        assert!(items.iter().any(|i| is_rtl(i.title) && i.language == "he"));
        let md = html_to_markdown(items[0].note_html);
        assert!(md.contains("Key Takeaways"));
        assert!(md.contains("hayro"));
    }
}

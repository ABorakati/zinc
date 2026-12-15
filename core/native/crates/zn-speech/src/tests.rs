//! Whole-document tests: layout, sentences, highlighting links and options together.

use super::*;

/// A word placed on a page by test code.
#[derive(Debug, Clone)]
struct W {
    text: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    line: u32,
}

impl PlacedWord for W {
    fn text(&self) -> &str {
        &self.text
    }
    fn rect(&self) -> (f32, f32, f32, f32) {
        (self.x, self.y, self.w, self.h)
    }
    fn line(&self) -> u32 {
        self.line
    }
}

/// Lay out lines of text on a page: each line is `(x, y, text)`; words are spread evenly
/// over a column 0.8 wide unless the line says otherwise.
fn page(lines: &[(f32, f32, f32, &str)]) -> Vec<W> {
    let mut out = Vec::new();
    for (n, (x0, y, width, text)) in lines.iter().enumerate() {
        let words: Vec<&str> = text.split_whitespace().collect();
        let step = width / words.len().max(1) as f32;
        for (i, word) in words.iter().enumerate() {
            out.push(W {
                text: (*word).to_owned(),
                x: x0 + step * i as f32,
                y: *y,
                w: step * 0.9,
                h: 0.012,
                line: n as u32,
            });
        }
    }
    out
}

fn build(pages: &[Vec<W>], options: &SpeechOptions) -> SpeechDocument {
    SpeechDocument::build(
        pages.iter().enumerate().map(|(i, p)| (i, p.as_slice())),
        options,
    )
}

fn spoken(doc: &SpeechDocument) -> Vec<&str> {
    doc.sentences.iter().map(|s| s.spoken.as_str()).collect()
}

#[test]
fn sentences_split_at_full_stops_but_not_after_abbreviations() {
    let p = page(&[
        (0.1, 0.20, 0.8, "We follow Smith et al. in this work. As shown in Fig. 2 the"),
        (0.1, 0.215, 0.8, "effect is large, e.g. for small samples. J. Smith agreed."),
    ]);
    let doc = build(&[p], &SpeechOptions::default());
    assert_eq!(
        spoken(&doc),
        vec![
            "We follow Smith et al. in this work.",
            "As shown in Fig. 2 the effect is large, e.g. for small samples.",
            "J. Smith agreed."
        ]
    );
}

#[test]
fn headers_footers_and_page_numbers_are_not_read() {
    let mk = |n: usize, body: &str| {
        page(&[
            (0.1, 0.03, 0.5, "Journal of Examples 12 (2024)"),
            (0.1, 0.20, 0.8, body),
            (0.48, 0.95, 0.04, &n.to_string()),
        ])
    };
    let pages = vec![mk(1, "First page text."), mk(2, "Second page text."), mk(3, "Third.")];
    let doc = build(&pages, &SpeechOptions::default());
    assert_eq!(spoken(&doc), vec!["First page text.", "Second page text.", "Third."]);
}

#[test]
fn a_sentence_runs_across_a_page_turn_and_a_hyphenated_word_is_joined() {
    let p1 = page(&[(0.1, 0.80, 0.8, "The method gives a sharp esti-")]);
    let p2 = page(&[(0.1, 0.10, 0.8, "mate of the error. Next sentence here.")]);
    let doc = build(&[p1, p2], &SpeechOptions::default());
    assert_eq!(
        spoken(&doc),
        vec!["The method gives a sharp estimate of the error.", "Next sentence here."]
    );
    let first = &doc.sentences[0];
    // The joined word keeps both halves for highlighting, on both pages.
    assert!(first.words.contains(&WordRef { page: 0, word: 5 }));
    assert!(first.words.contains(&WordRef { page: 1, word: 0 }));
    let est = first.spoken.find("estimate").unwrap_or(0);
    assert_eq!(
        first.words_at(est),
        &[WordRef { page: 0, word: 5 }, WordRef { page: 1, word: 0 }]
    );
}

#[test]
fn pages_can_be_added_one_at_a_time() {
    let mk = |n: usize, body: &str| {
        page(&[
            (0.1, 0.03, 0.5, "Journal of Examples 12 (2024)"),
            (0.1, 0.80, 0.8, body),
            (0.48, 0.95, 0.04, &n.to_string()),
        ])
    };
    let pages = vec![
        mk(1, "One sentence here. The method gives a sharp esti-"),
        mk(2, "mate of the error. Then a last"),
        mk(3, "sentence ends here."),
    ];
    let options = SpeechOptions::default();
    let whole = build(&pages, &options);

    // Start on the second page, as when reading starts there, and add a page at a time.
    let mut stream = SpeechStream::new(&options);
    stream.push_page(1, &pages[1], &[&pages[0], &pages[2]]);
    let mut doc = stream.take();
    // "Then a last" (from word 9; words 0-4 are the running header) may carry on over the
    // page, so it is held back.
    assert_eq!(spoken(&doc), vec!["mate of the error."]);
    assert!(doc.has_page(1) && !doc.has_page(2));
    assert_eq!(doc.sentence_from(WordRef { page: 1, word: 9 }), None);

    stream.push_page(2, &pages[2], &[&pages[0], &pages[1]]);
    doc.append(stream.take());
    stream.finish();
    doc.append(stream.take());
    assert_eq!(spoken(&doc), vec!["mate of the error.", "Then a last sentence ends here."]);
    assert_eq!(doc.sentence_from(WordRef { page: 1, word: 9 }), Some(1));

    // Read from the start, the stream gives what building at once gives.
    let mut stream = SpeechStream::new(&options);
    let mut doc = SpeechDocument::default();
    for (i, p) in pages.iter().enumerate() {
        let nearby: Vec<&[W]> = pages
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, q)| q.as_slice())
            .collect();
        stream.push_page(i, p, &nearby);
        doc.append(stream.take());
    }
    stream.finish();
    doc.append(stream.take());
    assert_eq!(spoken(&doc), spoken(&whole));
    assert_eq!(
        spoken(&whole),
        vec![
            "One sentence here.",
            "The method gives a sharp estimate of the error.",
            "Then a last sentence ends here."
        ]
    );
}

#[test]
fn reading_can_start_partway_through_a_sentence() {
    let p = page(&[
        (0.1, 0.20, 0.8, "Water, H₂O, boils"),
        (0.1, 0.215, 0.8, "at 100 °C at sea level."),
    ]);
    let doc = build(&[p], &SpeechOptions::default());
    let s = &doc.sentences[0];
    assert_eq!(s.spoken, "Water, H 2 O, boils at 100 degrees Celsius at sea level.");
    // From the second line ("at", word 3).
    let (offset, word) = s.cut_at(WordRef { page: 0, word: 3 }).unwrap_or_default();
    assert_eq!(&s.spoken[offset..], "at 100 degrees Celsius at sea level.");
    assert_eq!(word, 3);
    // From the first word there is nothing to cut.
    assert_eq!(s.cut_at(WordRef { page: 0, word: 0 }), None);
    assert_eq!(s.cut_at(WordRef { page: 3, word: 0 }), None);
}

#[test]
fn citations_are_left_out_and_links_shortened() {
    let p = page(&[(
        0.1,
        0.2,
        0.8,
        "This holds [12, 14–16]. Earlier work (Smith et al., 2020; Lee 2019) agrees. Jones (2021) disagrees. See https://example.org/x for code.",
    )]);
    let doc = build(std::slice::from_ref(&p), &SpeechOptions::default());
    assert_eq!(
        spoken(&doc),
        vec![
            "This holds.",
            "Earlier work agrees.",
            "Jones disagrees.",
            "See link for code."
        ]
    );
    let keep = SpeechOptions {
        skip_citations: false,
        shorten_links: false,
        ..SpeechOptions::default()
    };
    let doc = build(&[p], &keep);
    assert_eq!(doc.sentences[0].spoken, "This holds [12, 14–16].");
}

#[test]
fn displayed_equations_are_read_announced_or_skipped() {
    let p = page(&[
        (0.1, 0.20, 0.8, "The energy is given by"),
        (0.35, 0.24, 0.3, "E = mc² (3.1)"),
        (0.1, 0.28, 0.8, "where c is the speed of light."),
    ]);
    let read = build(std::slice::from_ref(&p), &SpeechOptions::default());
    assert_eq!(
        spoken(&read),
        vec!["The energy is given by", "E equals m c squared", "where c is the speed of light."]
    );
    let announce = SpeechOptions {
        math: MathReading::Announce,
        ..SpeechOptions::default()
    };
    assert_eq!(build(std::slice::from_ref(&p), &announce).sentences[1].spoken, "Equation 3.1.");
    let skip = SpeechOptions {
        math: MathReading::Skip,
        ..SpeechOptions::default()
    };
    assert_eq!(build(&[p], &skip).sentences.len(), 2);
}

#[test]
fn inline_mathematics_and_chemistry_are_spoken() {
    let p = page(&[(
        0.1,
        0.2,
        0.8,
        "Let 𝑥 ∈ ℝ with x² ≤ 1. Then 2H₂ + O₂ → 2H₂O releases heat. The Ca²⁺ level rose ~5 μM.",
    )]);
    let doc = build(&[p], &SpeechOptions::default());
    assert_eq!(
        spoken(&doc),
        vec![
            "Let x in R with x squared is less than or equal to 1.",
            "Then 2 H 2 plus O 2 yields 2 H 2 O releases heat.",
            "The C A 2 plus level rose approximately 5 micromolar."
        ]
    );
}

#[test]
fn headings_are_their_own_sentences_and_references_are_skipped() {
    let p = page(&[
        (0.1, 0.10, 0.25, "1 Introduction"),
        (0.1, 0.14, 0.8, "Body text starts here."),
        (0.1, 0.30, 0.2, "References"),
        (0.1, 0.34, 0.8, "[1] A. Author. A title. Journal, 2020."),
    ]);
    let doc = build(std::slice::from_ref(&p), &SpeechOptions::default());
    assert_eq!(spoken(&doc), vec!["1 Introduction", "Body text starts here."]);
    assert_eq!(doc.sentences[0].kind, SentenceKind::Heading);
    let all = SpeechOptions {
        skip_references: false,
        ..SpeechOptions::default()
    };
    assert!(build(&[p], &all).sentences.len() > 3);
}

#[test]
fn replacements_run_first_and_are_spoken_as_typed() {
    let p = page(&[(0.1, 0.2, 0.8, "SARS-CoV-2 was studied by Lee et al. in 2020.")]);
    let options = SpeechOptions {
        replacements: vec![
            Replacement::exact("SARS-CoV-2", "sars cov two"),
            Replacement::exact("et al.", "and colleagues"),
        ],
        ..SpeechOptions::default()
    };
    let doc = build(&[p], &options);
    let s = &doc.sentences[0];
    assert_eq!(s.spoken, "sars cov two was studied by Lee and colleagues in 2020.");
    // The replacement highlights the word it replaced.
    let at = s.spoken.find("cov").unwrap_or(0);
    assert_eq!(s.words_at(at), &[WordRef { page: 0, word: 0 }]);
    let colleagues = s.spoken.find("colleagues").unwrap_or(0);
    assert_eq!(
        s.words_at(colleagues),
        &[WordRef { page: 0, word: 5 }, WordRef { page: 0, word: 6 }]
    );
}

#[test]
fn paragraphs_and_navigation() {
    let p = page(&[
        (0.1, 0.20, 0.8, "First paragraph one. First paragraph two."),
        (0.1, 0.215, 0.4, "Ends here."),
        (0.13, 0.230, 0.77, "Second paragraph starts. And continues."),
    ]);
    let doc = build(&[p], &SpeechOptions::default());
    assert_eq!(doc.sentences.len(), 5);
    assert_eq!(doc.sentences[2].paragraph, doc.sentences[0].paragraph);
    assert_eq!(doc.next_paragraph(0), Some(3));
    assert_eq!(doc.previous_paragraph(4), Some(3));
    assert_eq!(doc.previous_paragraph(3), Some(0));
    assert_eq!(doc.sentence_from(WordRef { page: 0, word: 4 }), Some(1));
}

#[test]
fn long_sentences_are_split_at_punctuation() {
    let clause = "the quick brown fox jumps over the lazy dog again and again,";
    let text = format!("{} {} {} {} {} {} end.", clause, clause, clause, clause, clause, clause);
    let p = page(&[(0.1, 0.2, 0.8, &text)]);
    let doc = build(&[p], &SpeechOptions::default());
    assert!(doc.sentences.len() >= 2);
    assert!(doc.sentences.iter().all(|s| s.spoken.len() <= 320));
}

#[test]
fn speak_text_handles_a_plain_line() {
    assert_eq!(
        speak_text("If α ≥ 0 then H₂O boils at 100°C.", &SpeechOptions::default()),
        "If alpha is greater than or equal to 0 then H 2 O boils at 100 degrees Celsius."
    );
}

#[test]
fn options_round_trip_through_json() {
    let o = SpeechOptions {
        math: MathReading::Announce,
        replacements: vec![Replacement::exact("a", "b")],
        ..SpeechOptions::default()
    };
    let json = serde_json::to_string(&o).unwrap_or_default();
    let back: SpeechOptions = serde_json::from_str(&json).unwrap_or_default();
    assert_eq!(back, o);
    assert_eq!(MathReading::from_pref("skip"), MathReading::Skip);
}

/// The examples in the user guide (docs/user-guide/read-aloud.md) are what is really said.
#[test]
fn user_guide_examples_are_read_as_documented() {
    let o = SpeechOptions::default();
    for (written, said) in [
        ("E = mc²", "E equals m c squared"),
        ("x₁ + x₂ ≤ 2", "x sub 1 plus x sub 2 is less than or equal to 2"),
        ("∀x ∈ A, a ≠ b", "for all x in A, a is not equal to b"),
        ("Aᵀ, A⁻¹, √2", "A transpose, A inverse, the square root of 2"),
        ("∫, ∑, ∂, ∇, ∞", "the integral, the sum, partial, nabla, infinity"),
        ("𝐱, ℝ", "x, R"),
        ("H₂O, Ca(OH)₂", "H 2 O, C A O H 2"),
        ("SO₄²⁻, ¹⁴C", "S O 4 2 minus, C 14"),
        ("CuSO₄·5H₂O", "C U S O 4 dot 5 H 2 O"),
        ("2 H₂ + O₂ → 2 H₂O", "2 H 2 plus O 2 yields 2 H 2 O"),
        ("37 °C, 5 μm, ~10", "37 degrees Celsius, 5 micrometres, approximately 10"),
        ("In, As, CO, DNA, NaN, HeLa", "In, As, CO, DNA, NaN, HeLa"),
    ] {
        assert_eq!(crate::speak_text(written, &o), said, "{written}");
    }
}

#[test]
fn letters_next_to_powers_are_separate_variables() {
    let say = |t: &str| speak_text(t, &SpeechOptions::default());
    assert_eq!(say("E = mc²"), "E equals m c squared");
    assert_eq!(say("E=mc^2"), "E equals m c squared");
    assert_eq!(say("x^2 + y^2"), "x squared plus y squared");
    assert_eq!(say("σ−1 and g−1"), "sigma inverse and g inverse");
    assert_eq!(say("5 km² and 2 cm³ and 3 kg⁻¹"), "5 square kilometres and 2 cubic centimetres and 3 per kilogram");
    // Words with citation numbers are left alone.
    assert_eq!(say("as shown in trials¹²."), "as shown in trials.");
}

#[test]
fn ellipses_composition_and_inverses_in_formulas() {
    let say = |t: &str| crate::speak_text(t, &SpeechOptions::default());
    assert_eq!(say("x1 · · · xn"), "x1 dot dot dot xn");
    assert_eq!(say("a · b"), "a times b");
    assert_eq!(say("δ(y)◦ ResK"), "delta(y) composed with Res K");
    assert_eq!(say("δ(y) ◦ ResK and f ◦ g"), "delta(y) composed with Res K and f composed with g");
    assert_eq!(say("Fruit: ◦ apples • pears"), "Fruit: apples pears");
    assert_eq!(say("xσ\u{2212}1 p"), "x sigma inverse p");
    assert_eq!(say("n\u{2212}1 samples"), "n minus 1 samples");
    assert_eq!(say("GalK and ReLU and IDE"), "Gal K and ReLU and IDE");
}

#[test]
fn subscripts_on_their_own_baseline_stay_in_the_line() {
    // "ΦA − ResB" then a lowered "A" (the PDF gives it a new line number) and the rest.
    let w = |t: &str, x: f32, y: f32, h: f32, line: u32| W {
        text: t.to_owned(),
        x,
        y,
        w: 0.02,
        h,
        line,
    };
    let p = vec![
        w("For", 0.20, 0.2166, 0.0126, 0),
        w("every", 0.23, 0.2166, 0.0126, 0),
        w("A", 0.26, 0.2166, 0.0126, 0),
        w("we", 0.29, 0.2166, 0.0126, 0),
        w("have", 0.32, 0.2166, 0.0126, 0),
        w("ΦA", 0.418, 0.2390, 0.0137, 1),
        w("−", 0.445, 0.2390, 0.0126, 1),
        w("ResB", 0.461, 0.2365, 0.0150, 1),
        w("A", 0.487, 0.2451, 0.0088, 2),
        w("(ΦB", 0.498, 0.2390, 0.0137, 2),
        w(")", 0.528, 0.2390, 0.0126, 2),
        w("∈", 0.539, 0.2390, 0.0126, 2),
        w("M", 0.554, 0.2390, 0.0126, 2),
        w(".", 0.578, 0.2390, 0.0126, 3),
        w("We", 0.20, 0.2623, 0.0126, 4),
        w("make", 0.23, 0.2623, 0.0126, 4),
        w("use", 0.26, 0.2623, 0.0126, 4),
        w("of", 0.29, 0.2623, 0.0126, 4),
        w("it.", 0.32, 0.2623, 0.0126, 4),
    ];
    let doc = build(&[p], &SpeechOptions::default());
    let said = spoken(&doc);
    // No fragment such as "A." on its own: the equation is one piece, and it stays in the
    // paragraph of "For every A we have".
    assert!(said.iter().all(|s| s.split_whitespace().count() > 2), "{said:?}");
    let eq = doc
        .sentences
        .iter()
        .find(|s| s.kind == SentenceKind::Equation)
        .map(|s| s.spoken.as_str());
    assert_eq!(eq, Some("capital phi A minus Res B A (capital phi B) in M."), "{said:?}");
    assert_eq!(doc.sentences[0].paragraph, doc.sentences[1].paragraph, "{said:?}");
    assert_eq!(said.last().copied(), Some("We make use of it."));
}

#[test]
fn prose_with_a_formula_is_not_spelled_out() {
    let p = page(&[(0.1, 0.30, 0.8, "We can now set mJ = ∑ k∈J k and rewrite (2) as follows.")]);
    let doc = build(&[p], &SpeechOptions::default());
    let said = spoken(&doc);
    assert_eq!(doc.sentences[0].kind, SentenceKind::Text, "{said:?}");
    assert!(said[0].starts_with("We can now set m J equals"), "{said:?}");
}

fn push_words(out: &mut Vec<W>, x0: f32, y: f32, width: f32, line: u32, text: &str) -> Vec<usize> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    let step = width / parts.len().max(1) as f32;
    let mut indices = Vec::with_capacity(parts.len());
    for (i, word) in parts.iter().enumerate() {
        indices.push(out.len());
        out.push(W {
            text: (*word).to_owned(),
            x: x0 + step * i as f32,
            y,
            w: step * 0.9,
            h: 0.012,
            line,
        });
    }
    indices
}

#[test]
fn build_analyzed_reorders_interleaved_two_column_words_and_stitches_wrap() {
    // Raw PDF extraction order interleaves left and right columns row-by-row.
    let mut words = Vec::new();
    let l0 = push_words(&mut words, 0.08, 0.12, 0.38, 0, "Left column starts here.");
    let r0 = push_words(&mut words, 0.54, 0.12, 0.38, 0, "continues into right.");
    let l1 = push_words(&mut words, 0.08, 0.14, 0.38, 1, "This wrapping sentence");
    let r1 = push_words(&mut words, 0.54, 0.14, 0.38, 1, "Right column ends.");

    // XY-Cut++ layout lines place the entire left column before the right column.
    let lines = vec![
        LayoutLine {
            word_indices: l0.clone(),
            x0: 0.08,
            y0: 0.12,
            x1: 0.46,
            y1: 0.132,
            text: "Left column starts here.".to_owned(),
            force_break: false,
        },
        LayoutLine {
            word_indices: l1.clone(),
            x0: 0.08,
            y0: 0.14,
            x1: 0.46,
            y1: 0.152,
            // Empty text exercises joining from `word_indices`.
            text: String::new(),
            force_break: false,
        },
        // Empty word_indices line is ignored.
        LayoutLine {
            word_indices: Vec::new(),
            x0: 0.08,
            y0: 0.16,
            x1: 0.46,
            y1: 0.172,
            text: "Ignored empty line.".to_owned(),
            force_break: false,
        },
        LayoutLine {
            // Includes an out-of-bounds index that must be filtered cleanly.
            word_indices: vec![r0[0], 999, r0[1], r0[2]],
            x0: 0.54,
            y0: 0.12,
            x1: 0.92,
            y1: 0.132,
            text: "continues into right.".to_owned(),
            force_break: false,
        },
        LayoutLine {
            word_indices: r1.clone(),
            x0: 0.54,
            y0: 0.14,
            x1: 0.92,
            y1: 0.152,
            text: "Right column ends.".to_owned(),
            force_break: false,
        },
    ];

    let doc = SpeechDocument::build_analyzed(
        [(0usize, words.as_slice(), lines.as_slice())],
        &SpeechOptions::default(),
    );
    assert_eq!(
        spoken(&doc),
        vec![
            "Left column starts here.",
            "This wrapping sentence continues into right.",
            "Right column ends.",
        ]
    );
    assert_eq!(
        doc.sentences[0].words,
        l0.iter()
            .map(|&word| WordRef { page: 0, word })
            .collect::<Vec<_>>()
    );
    let expected_wrap: Vec<WordRef> = l1
        .iter()
        .chain(r0.iter())
        .map(|&word| WordRef { page: 0, word })
        .collect();
    assert_eq!(doc.sentences[1].words, expected_wrap);
    assert_eq!(
        doc.sentences[2].words,
        r1.iter()
            .map(|&word| WordRef { page: 0, word })
            .collect::<Vec<_>>()
    );
    assert_eq!(doc.sentences[1].paragraph, doc.sentences[0].paragraph);
}

#[test]
fn sentence_from_and_cut_at_handle_non_monotonic_word_refs() {
    let mut words = Vec::new();
    let c1_0 = push_words(&mut words, 0.08, 0.12, 0.38, 0, "First sentence.");
    let c2_0 = push_words(&mut words, 0.54, 0.12, 0.38, 0, "finishes cleanly.");
    let c2_eq = push_words(&mut words, 0.60, 0.16, 0.25, 1, "E = mc² (1)");
    let c1_1 = push_words(&mut words, 0.08, 0.14, 0.38, 2, "Second part");
    let c2_1 = push_words(&mut words, 0.54, 0.20, 0.38, 3, "Fourth sentence ends.");

    let lines = vec![
        LayoutLine {
            word_indices: c1_0,
            x0: 0.08,
            y0: 0.12,
            x1: 0.46,
            y1: 0.132,
            text: "First sentence.".to_owned(),
            force_break: false,
        },
        LayoutLine {
            word_indices: c1_1.clone(),
            x0: 0.08,
            y0: 0.14,
            x1: 0.46,
            y1: 0.152,
            text: "Second part".to_owned(),
            force_break: false,
        },
        LayoutLine {
            word_indices: c2_0.clone(),
            x0: 0.54,
            y0: 0.12,
            x1: 0.92,
            y1: 0.132,
            text: "finishes cleanly.".to_owned(),
            force_break: false,
        },
        LayoutLine {
            word_indices: c2_eq.clone(),
            x0: 0.60,
            y0: 0.16,
            x1: 0.85,
            y1: 0.172,
            text: "E = mc² (1)".to_owned(),
            force_break: false,
        },
        LayoutLine {
            word_indices: c2_1.clone(),
            x0: 0.54,
            y0: 0.20,
            x1: 0.92,
            y1: 0.212,
            text: "Fourth sentence ends.".to_owned(),
            force_break: false,
        },
    ];

    let options = SpeechOptions {
        math: MathReading::Skip,
        ..SpeechOptions::default()
    };
    let doc = SpeechDocument::build_analyzed(
        [(0usize, words.as_slice(), lines.as_slice())],
        &options,
    );
    assert_eq!(
        spoken(&doc),
        vec![
            "First sentence.",
            "Second part finishes cleanly.",
            "Fourth sentence ends.",
        ]
    );

    // Sentence 1 has non-monotonic word indices (`c1_1` > `c2_0`).
    let wrapped = &doc.sentences[1];
    assert_eq!(wrapped.cut_at(WordRef { page: 0, word: c1_1[0] }), None);
    let (offset, word_idx) = wrapped
        .cut_at(WordRef {
            page: 0,
            word: c2_0[0],
        })
        .unwrap_or_default();
    assert_eq!(word_idx, 2);
    assert_eq!(&wrapped.spoken[offset..], "finishes cleanly.");

    // Direct lookup for words in col 1 and col 2.
    assert_eq!(
        doc.sentence_from(WordRef {
            page: 0,
            word: c1_1[0],
        }),
        Some(1)
    );
    assert_eq!(
        doc.sentence_from(WordRef {
            page: 0,
            word: c2_0[0],
        }),
        Some(1)
    );
    // Skipped equation word in col 2 has a LOWER raw word index than `c1_1[0]`,
    // yet comes AFTER sentence 1 in reading order and must resolve to sentence 2.
    assert!(c2_eq[1] < c1_1[0]);
    assert_eq!(
        doc.sentence_from(WordRef {
            page: 0,
            word: c2_eq[1],
        }),
        Some(2)
    );
    assert_eq!(
        doc.sentence_from(WordRef {
            page: 0,
            word: c2_1[0],
        }),
        Some(2)
    );
}

#[test]
fn stream_push_analyzed_page_strips_repeated_header_via_nearby_lines() {
    let make_page = |body: &str| {
        let mut words = Vec::new();
        let hdr = push_words(&mut words, 0.10, 0.03, 0.50, 0, "Journal of Testing 42 (2026)");
        let bdy = push_words(&mut words, 0.10, 0.20, 0.80, 1, body);
        let lines = vec![
            LayoutLine {
                word_indices: hdr,
                x0: 0.10,
                y0: 0.03,
                x1: 0.60,
                y1: 0.042,
                text: "Journal of Testing 42 (2026)".to_owned(),
                force_break: false,
            },
            LayoutLine {
                word_indices: bdy,
                x0: 0.10,
                y0: 0.20,
                x1: 0.90,
                y1: 0.212,
                text: body.to_owned(),
                force_break: false,
            },
        ];
        (words, lines)
    };

    let (words0, lines0) = make_page("First page sentence. Carried over");
    let (words1, lines1) = make_page("onto page two. Final sentence.");

    let mut stream = SpeechStream::new(&SpeechOptions::default());
    stream.push_analyzed_page(0, &words0, &lines0, &[lines1.as_slice()]);
    let mut doc = stream.take();
    assert!(doc.has_page(0) && !doc.has_page(1));
    assert_eq!(spoken(&doc), vec!["First page sentence."]);

    stream.push_analyzed_page(1, &words1, &lines1, &[lines0.as_slice()]);
    doc.append(stream.take());
    stream.finish();
    doc.append(stream.take());

    assert!(doc.has_page(1));
    assert_eq!(
        spoken(&doc),
        vec![
            "First page sentence.",
            "Carried over onto page two.",
            "Final sentence.",
        ]
    );
}

#[test]
fn vertical_words_are_skipped_on_push_page() {
    #[derive(Debug, Clone)]
    struct VertW {
        text: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        line: u32,
        vertical: bool,
    }

    impl PlacedWord for VertW {
        fn text(&self) -> &str {
            &self.text
        }
        fn rect(&self) -> (f32, f32, f32, f32) {
            (self.x, self.y, self.w, self.h)
        }
        fn line(&self) -> u32 {
            self.line
        }
        fn is_vertical(&self) -> bool {
            self.vertical
        }
    }

    let words = vec![
        VertW {
            text: "MARGIN".to_owned(),
            x: 0.02,
            y: 0.40,
            w: 0.012,
            h: 0.06,
            line: 0,
            vertical: true,
        },
        VertW {
            text: "STAMP".to_owned(),
            x: 0.02,
            y: 0.47,
            w: 0.012,
            h: 0.06,
            line: 1,
            vertical: true,
        },
        VertW {
            text: "Hello".to_owned(),
            x: 0.15,
            y: 0.20,
            w: 0.08,
            h: 0.012,
            line: 2,
            vertical: false,
        },
        VertW {
            text: "ROTATED".to_owned(),
            x: 0.96,
            y: 0.50,
            w: 0.012,
            h: 0.06,
            line: 3,
            vertical: true,
        },
        VertW {
            text: "world.".to_owned(),
            x: 0.24,
            y: 0.20,
            w: 0.08,
            h: 0.012,
            line: 2,
            vertical: false,
        },
    ];

    let mut stream = SpeechStream::new(&SpeechOptions::default());
    stream.push_page(0, &words, &[]);
    stream.finish();
    let doc = stream.take();
    assert_eq!(spoken(&doc), vec!["Hello world."]);
    assert_eq!(
        doc.sentences[0].words,
        vec![WordRef { page: 0, word: 2 }, WordRef { page: 0, word: 4 }]
    );
}

#[test]
fn layout_line_force_break_starts_new_paragraph() {
    let mut words = Vec::new();
    let l0 = push_words(&mut words, 0.10, 0.20, 0.80, 0, "Main body text continues");
    let l1 = push_words(&mut words, 0.10, 0.215, 0.80, 1, "Sidebar note starts here.");

    let mut lines = vec![
        LayoutLine {
            word_indices: l0,
            x0: 0.10,
            y0: 0.20,
            x1: 0.90,
            y1: 0.212,
            text: "Main body text continues".to_owned(),
            force_break: false,
        },
        LayoutLine {
            word_indices: l1,
            x0: 0.10,
            y0: 0.215,
            x1: 0.90,
            y1: 0.227,
            text: "Sidebar note starts here.".to_owned(),
            force_break: true,
        },
    ];

    let doc = SpeechDocument::build_analyzed(
        [(0usize, words.as_slice(), lines.as_slice())],
        &SpeechOptions::default(),
    );
    assert_eq!(
        spoken(&doc),
        vec!["Main body text continues", "Sidebar note starts here."]
    );
    assert_eq!(doc.sentences.len(), 2);
    assert!(doc.sentences[1].paragraph > doc.sentences[0].paragraph);

    // Without force_break on the same geometry, the two lines stay in one sentence/paragraph.
    lines[1].force_break = false;
    let merged = SpeechDocument::build_analyzed(
        [(0usize, words.as_slice(), lines.as_slice())],
        &SpeechOptions::default(),
    );
    assert_eq!(
        spoken(&merged),
        vec!["Main body text continues Sidebar note starts here."]
    );
    assert_eq!(merged.sentences.len(), 1);
}

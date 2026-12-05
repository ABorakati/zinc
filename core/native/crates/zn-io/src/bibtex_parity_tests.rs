//! Ports of the BibTeX parts of `core/test/io/io.test.ts` ("BibTeX": parser, names, LaTeX helpers) and
//! `core/test/io/import-fixes.test.ts` ("BibTeX names with braces").

use super::*;
use serde_json::Value;

/// The parsed output (`{"items": [...], "errors": [...]}`) of `parse_bibtex_json`.
fn parsed(text: &str) -> Value {
    serde_json::from_str(&parse_bibtex_json(text)).expect("parse_bibtex_json returns JSON")
}

/// Creators of the first item, each as `lastName|firstName` or the single `name`.
fn creators_of(text: &str) -> Vec<String> {
    let v = parsed(text);
    assert_eq!(v["errors"], serde_json::json!([]), "errors for {text}");
    v["items"][0]["data"]["creators"]
        .as_array()
        .expect("the item has creators")
        .iter()
        .map(|c| match c.get("name").and_then(Value::as_str) {
            Some(name) => name.to_owned(),
            None => format!(
                "{}|{}",
                c["lastName"].as_str().unwrap_or(""),
                c["firstName"].as_str().unwrap_or("")
            ),
        })
        .collect()
}

fn authors_of(author: &str) -> Vec<String> {
    creators_of(&format!(
        "@article{{k, title = {{T}}, author = {{{author}}}, year = {{2020}}}}"
    ))
}

#[test]
fn parser_handles_string_concatenation_quotes_parentheses_and_comments() {
    let (records, errors) = parse_bib_records(
        r#"
% a comment
@comment{ignored @article{x, title={no}}}
@string{lancet = "The Lancet"}
@preamble{"\newcommand{\noop}[1]{}"}
@article{a1,
  author = "Smith, John and Doe, Jane",
  title = {A {Nested} Title},
  journal = lancet # " (London)",
  year = 2020,
  month = mar,
}
@book(b1, title = "Quoted {brace} title", year = {2019})
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let keys: Vec<&str> = records.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["a1", "b1"]);
    assert_eq!(records[0].rec_type, "article");
    assert_eq!(records[1].rec_type, "book");
    assert_eq!(records[0].fields["journal"], "The Lancet (London)");
    assert_eq!(records[0].fields["month"], "March");
    assert_eq!(records[0].fields["year"], "2020");
    assert_eq!(records[0].fields["author"], "Smith, John and Doe, Jane");
    assert_eq!(records[0].fields["title"], "A {Nested} Title");
    assert_eq!(records[1].fields["title"], "Quoted {brace} title");
    assert_eq!(records[1].fields["year"], "2019");
}

#[test]
fn imports_names_in_every_bibtex_form() {
    let v = parsed(
        "@article{x, title={T}, year={2020},\n  author={van der Berg, Jan and Jr Smith, Bob and Anna Maria de la Cruz and {Cochrane Collaboration} and others}}",
    );
    assert_eq!(v["errors"], serde_json::json!([]));
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    let creators = v["items"][0]["data"]["creators"].as_array().unwrap();
    let names: Vec<&str> = creators
        .iter()
        .map(|c| {
            c.get("lastName")
                .or_else(|| c.get("name"))
                .and_then(Value::as_str)
                .unwrap()
        })
        .collect();
    assert_eq!(
        names,
        [
            "van der Berg",
            "Jr Smith",
            "de la Cruz",
            "Cochrane Collaboration"
        ]
    );
    assert_eq!(creators[2]["firstName"], "Anna Maria");
    assert_eq!(creators[2]["lastName"], "de la Cruz");
    assert_eq!(creators[2]["creatorType"], "author");
    // "and others" adds no creator
    assert_eq!(creators.len(), 4);
}

#[test]
fn a_braced_institution_with_braces_inside_stays_one_name() {
    assert_eq!(
        authors_of(r#"{Universit{\"a}t Z{\"u}rich}"#),
        ["Universität Zürich"]
    );
    assert_eq!(
        authors_of(r"{Cl{\'e}ment Consortium} and Smith, John"),
        ["Clément Consortium", "Smith|John"]
    );
}

#[test]
fn separately_braced_parts_of_a_name_are_still_split() {
    assert_eq!(authors_of("{Smith}, {John}"), ["Smith|John"]);
    assert_eq!(authors_of("{Smith}, {John {Jr}}"), ["Smith|John Jr"]);
    assert_eq!(authors_of("{Smith} {Jones}"), ["Jones|Smith"]);
}

#[test]
fn the_thesis_type_survives_a_bibtex_read() {
    let v = parsed(
        "@phdthesis{k, title={Machine learning in transplant allocation}, author={Borakati, Aditya}, school={King's College London}, year={2024}}",
    );
    assert_eq!(v["errors"], serde_json::json!([]));
    let data = &v["items"][0]["data"];
    assert_eq!(data["itemType"], "thesis");
    assert_eq!(data["thesisType"], "PhD thesis");
    assert_eq!(data["university"], "King's College London");
}

#[test]
fn latex_helpers_read_accents_specials_and_dashes() {
    use crate::latex::from_latex;
    assert_eq!(
        from_latex(r#"caf\'e na\"{\i}ve {\v C}apek \L\'od\'z J{\"o}rg \o{} --- 1--2"#),
        "café naïve Čapek Łódź Jörg ø — 1–2"
    );
    assert_eq!(
        from_latex(r"{\'{E}}cole \& 50\% \textit{x}"),
        "École & 50% x"
    );
}

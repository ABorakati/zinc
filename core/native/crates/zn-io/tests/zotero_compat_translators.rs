// SPDX-License-Identifier: MIT OR Apache-2.0

use serde_json::{Value, json};
use zn_io::{
    bibtex::parse_bibtex_json, csljson::parse_csl_json, endnote::parse_endnote_xml_json,
    export::export_items_json, mods::parse_mods_json, ris::parse_ris_json,
};

fn parse(import: fn(&str) -> String, source: &str) -> Value {
    serde_json::from_str(&import(source)).unwrap()
}

fn records(import: fn(&str) -> String, source: &str) -> Vec<Value> {
    let result = parse(import, source);
    assert_eq!(result["errors"], json!([]), "{result}");
    result["items"].as_array().unwrap().clone()
}

fn record(import: fn(&str) -> String, source: &str) -> Value {
    let mut items = records(import, source);
    assert_eq!(items.len(), 1, "{items:?}");
    items.pop().unwrap()
}

fn fields(actual: &Value, expected: Value) {
    for (field, expected) in expected.as_object().unwrap() {
        assert_eq!(&actual[field], expected, "{field} in {actual}");
    }
}

#[test]
fn bibtex_expands_macros_and_decodes_accents_before_mapping_journal_fields() {
    let source = r#"
@comment{Draft material with @ signs}
@preamble{"This belongs to the bibliography, outside its entries."}
@string{harbor = "Tidal "}
@STRING{journalKey = HARBOR # "Instrument Review"}
@ARTICLE(auroralTines,
  TITLE = {Tuning {UV} Tines},
  subtitle = "Field notes from the rill",
  author = {Dov{\'e}lane, Ma{\"e}l and {Rill and Quartz Workshop} and others},
  journal = JOURNALKEY,
  shortjournal = "TIR",
  fjournal = "Annual Bulletin of Rill Instruments",
  year = 2036,
  month = FEB,
  day = 29,
  volume = 13,
  number = 6,
  pages = {71--83},
  doi = {https://doi.org/10.5555/tidal.uv-tines},
  pmid = {813204721},
  issn = {2874-3911},
  language = {fr-CA},
  keywords = {rills; coils, rills},
  annotation = {Verify current \& direction}
)
"#;
    let item = record(parse_bibtex_json, source);
    fields(
        &item["data"],
        json!({
            "itemType": "journalArticle", "title": "Tuning UV Tines: Field notes from the rill",
            "publicationTitle": "Tidal Instrument Review", "journalAbbreviation": "TIR",
            "date": "2036-02-29", "volume": "13", "issue": "6",
            "DOI": "10.5555/tidal.uv-tines", "ISSN": "2874-3911", "language": "fr-CA",
            "creators": [
                {"creatorType": "author", "lastName": "Dovélane", "firstName": "Maël"},
                {"creatorType": "author", "name": "Rill and Quartz Workshop"}
            ],
            "tags": [{"tag": "rills"}, {"tag": "coils"}]
        }),
    );
    assert_eq!(item["data"]["pages"], "71–83");
    assert_eq!(item["data"]["PMID"], "813204721");
    assert!(
        item["notes"][0]
            .as_str()
            .unwrap()
            .contains("Verify current &amp; direction")
    );
}

#[test]
fn bibtex_names_and_nested_tex_keep_text_and_creator_boundaries() {
    let item = record(
        parse_bibtex_json,
        r#"
@book{spindle,
  title={\textit{Sable} \textbf{Spindles} and \textsc{Dial Tone}},
  author={von Neral, IV, Peo and Orvinn, ZQ and Cairn at Morren},
  editor={{Mica \& Lens Archive}},
  publisher={Gilt Dunes Press},
  note={Keep \{index\} near the \textbackslash{} mark},
  abstract={Na{\"i}ve thresholds for $\Sigma^2$ and $q_{7}$.},
  edition={Revised},
  pagetotal={276},
  isbn={978-1-947-28635-1}
}
"#,
    );
    fields(
        &item["data"],
        json!({
            "itemType": "book", "title": "Sable Spindles and Dial Tone",
            "publisher": "Gilt Dunes Press", "edition": "Revised", "numPages": "276",
            "ISBN": "978-1-947-28635-1",
            "creators": [
                {"creatorType": "author", "lastName": "von Neral IV", "firstName": "Peo"},
                {"creatorType": "author", "lastName": "Orvinn", "firstName": "ZQ"},
                {"creatorType": "author", "lastName": "at Morren", "firstName": "Cairn"},
                {"creatorType": "editor", "name": "Mica & Lens Archive"}
            ]
        }),
    );
    let abstract_text = item["data"]["abstractNote"].as_str().unwrap();
    assert!(abstract_text.starts_with("Naïve thresholds for "));
    assert!(abstract_text.contains('Σ') || abstract_text.contains("Sigma"));
    assert!(abstract_text.contains("q_"));
    assert!(
        item["data"]["extra"]
            .as_str()
            .unwrap()
            .contains("Keep {index} near the")
    );
}

#[test]
fn bibtex_recovers_after_a_broken_field_without_losing_surrounding_entries() {
    let result = parse(
        parse_bibtex_json,
        r#"
@book{before, title = "Carillons before Frost", year = 2031}
@article{damaged, title = {Ceramic fog} file = {bad.pdf}}
@article{after, title = "Carillons after Frost", year = 2033}
"#,
    );
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["data"]["title"], "Carillons before Frost");
    assert_eq!(items[1]["data"]["title"], "Carillons after Frost");
    let errors = result["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].as_str().unwrap().contains("after value"));
}

#[test]
fn bibtex_trials_distinguish_web_records_preprints_reports_and_theses() {
    let items = records(
        parse_bibtex_json,
        r#"
@misc{catalog, title={Sleet Catalog}, howpublished={\url{https://sleet.example.invalid/~register}}}
@misc{preprint, title={Pressure from Silent Bellows}, archiveprefix={arXiv}, eprint={3107.08261}}
@techreport{trial, title={Thermal Trial of Porous Quills}, institution={Sable Moor Institute},
  number={SMI-62}, type={Test memorandum}, abstract={Measure the vent in three conditions.}}
@mastersthesis{master, title={Voices in a Copper Flume}, school={Lazuli Fen College}, year={2039}}
@phdthesis{doctoral, title={Spectra under Paper Bark}, school={Lazuli Fen College},
  date={2038-08-12}, year=2037, month=jan}
@unpublished{draft, title={Three Residual Echoes}, note={Notebook 17}}
@inbook{section, title={Lantern Arc}, booktitle={Clockwork Fens}, pages={137--146},
  doi={10.5555/fens.lantern}, address={Mire Reach}}
@conference{session, title={Twilight Forks}, booktitle={Proceedings of the Umber Coil Assembly},
  eventtitle={Umber Coil Assembly}, series={Bench Papers}, year={2034}}
"#,
    );
    let expected = [
        json!({"itemType": "webpage", "url": "https://sleet.example.invalid/~register"}),
        json!({"itemType": "preprint", "url": "https://arxiv.org/abs/3107.08261", "repository": "arXiv"}),
        json!({"itemType": "report", "institution": "Sable Moor Institute", "reportNumber": "SMI-62", "reportType": "Test memorandum"}),
        json!({"itemType": "thesis", "university": "Lazuli Fen College", "thesisType": "Master's thesis", "date": "2039"}),
        json!({"itemType": "thesis", "thesisType": "PhD thesis", "date": "2038-08-12"}),
        json!({"itemType": "manuscript", "title": "Three Residual Echoes"}),
        json!({"itemType": "bookSection", "bookTitle": "Clockwork Fens", "place": "Mire Reach"}),
        json!({"itemType": "conferencePaper", "proceedingsTitle": "Proceedings of the Umber Coil Assembly", "conferenceName": "Umber Coil Assembly"}),
    ];
    assert_eq!(items.len(), expected.len());
    for (item, expected) in items.iter().zip(expected) {
        fields(&item["data"], expected);
    }
    assert!(
        items[6]["data"]["extra"]
            .as_str()
            .unwrap_or("")
            .contains("DOI: 10.5555/fens.lantern")
            || items[6]["data"]["DOI"] == "10.5555/fens.lantern"
    );
}

#[test]
fn bibtex_duplicate_fields_and_escaped_literals_have_stable_precedence() {
    let item = record(
        parse_bibtex_json,
        r#"
@article{hinge,
  title = "A \{reed\} hinge" # " on " # "{\TeX}",
  title = {Superseded title},
  journaltitle = {Journal of Reed Hinge Design},
  journal = {Short label},
  shorttitle = {Reed hinge},
  url = {https://hinges.example.invalid/~reed},
  urldate = {2041-02-07}
}
"#,
    );
    fields(
        &item["data"],
        json!({
        "title": "A {reed} hinge on \\TeX", "publicationTitle": "Journal of Reed Hinge Design",
            "shortTitle": "Reed hinge", "accessDate": "2041-02-07",
            "url": "https://hinges.example.invalid/~reed"
        }),
    );
}

#[test]
fn bibliography_export_reimports_keys_roles_and_thesis_metadata_in_both_dialects() {
    let input = json!([
        {"data": {"itemType": "thesis", "title": "Coils above the Brass Fen", "date": "2037-03-16",
            "university": "Orchid Gear Institute", "thesisType": "Master's thesis",
            "citationKey": "fenCoils", "creators": [{"creatorType": "author", "firstName": "Néa", "lastName": "Lornet"}]}},
        {"data": {"itemType": "thesis", "title": "A Second Coil Survey", "date": "2038", "citationKey": "fenCoils"}}
    ]);
    for dialect in ["bibtex", "biblatex"] {
        let text = export_items_json(dialect, &input.to_string(), None).unwrap();
        assert!(text.contains("{fenCoils,"));
        assert!(text.contains("{fenCoilsa,"));
        let items = records(parse_bibtex_json, &text);
        assert_eq!(items.len(), 2);
        fields(
            &items[0]["data"],
            json!({
                "title": "Coils above the Brass Fen", "university": "Orchid Gear Institute",
                "thesisType": "Master's thesis", "creators": input[0]["data"]["creators"]
            }),
        );
        assert_eq!(items[1]["data"]["title"], "A Second Coil Survey");
    }
}

#[test]
fn ris_type_aliases_and_unknown_codes_map_consistently() {
    let groups: &[(&str, &[&str])] = &[
        (
            "journalArticle",
            &["JOUR", "JFULL", "EJOUR", "ABST", "INPR"],
        ),
        ("book", &["BOOK", "EBOOK", "EDBOOK", "SER"]),
        ("bookSection", &["CHAP", "ECHAP"]),
        ("conferencePaper", &["CONF", "CPAPER"]),
        ("report", &["RPRT", "GOVDOC"]),
        ("webpage", &["ELEC", "WEB"]),
        ("manuscript", &["UNPB", "MANSCPT"]),
        ("dataset", &["DATA", "DBASE"]),
        ("map", &["MAP", "CARTO"]),
        ("videoRecording", &["VIDEO", "ADVS"]),
        ("audioRecording", &["SOUND", "MUSIC"]),
        ("artwork", &["ART", "FIGURE"]),
        ("bill", &["BILL", "UNBILL"]),
        ("thesis", &["THES"]),
        ("blogPost", &["BLOG"]),
        ("magazineArticle", &["MGZN"]),
        ("newspaperArticle", &["NEWS"]),
        ("patent", &["PAT"]),
        ("computerProgram", &["COMP"]),
        ("encyclopediaArticle", &["ENCYC"]),
        ("dictionaryEntry", &["DICT"]),
        ("presentation", &["SLIDE"]),
        ("film", &["MPCT"]),
        ("email", &["ICOMM"]),
        ("letter", &["PCOMM"]),
        ("statute", &["STAT"]),
        ("case", &["CASE"]),
        ("hearing", &["HEAR"]),
        ("preprint", &["PPRINT"]),
        ("standard", &["STAND"]),
        ("document", &["GEN", "SENSOR"]),
    ];
    let mut source = String::new();
    let mut expected = Vec::new();
    for &(kind, aliases) in groups {
        for code in aliases {
            source.push_str(&format!(
                "TY  - {code}\nTI  - Lattice register, {code} series\nAU  - Sylvern, Emri\nER  -\n"
            ));
            expected.push(kind);
        }
    }
    let items = records(parse_ris_json, &source);
    assert_eq!(items.len(), expected.len());
    for (item, kind) in items.iter().zip(expected) {
        assert_eq!(item["data"]["itemType"], kind, "{item}");
    }
}

#[test]
fn ris_multiline_fields_date_precedence_and_serial_identifiers_survive_import() {
    let source = "\u{feff}TY  - EJOUR\r\nT1  - Ion reeds under glass\r\n\
        JO  - Quarterly of Drift Circuits\r\nJA  - Q. Drift Circ.\r\n\
        A1  - Merrowell, Ité\r\nVL  - 14\r\nIS  - 8\r\n\
        SP  - 119\r\nEP  - 132\r\nPY  - 2036///\r\nDA  - 2036/02/29/\r\n\
        Y2  - 2036/03/04/\r\nSN  - 2874-3911\r\n\
        UR  - https://doi.org/10.5555/drift.ion-reed\r\n\
        KW  - glass; froth\r\n    ion reeds\r\nKW  - circuits\r\n\
        N2  - First layer.\r\n Second layer.\r\nN1  - Measure R < 5 & keep a log.\r\n\
        ER  -\r\n";
    let item = record(parse_ris_json, source);
    fields(
        &item["data"],
        json!({
            "itemType": "journalArticle", "title": "Ion reeds under glass",
            "publicationTitle": "Quarterly of Drift Circuits", "journalAbbreviation": "Q. Drift Circ.",
            "creators": [{"creatorType": "author", "firstName": "Ité", "lastName": "Merrowell"}],
            "volume": "14", "issue": "8", "pages": "119–132", "date": "2036-02-29",
            "accessDate": "2036-03-04", "ISSN": "2874-3911", "DOI": "10.5555/drift.ion-reed",
            "abstractNote": "First layer.\nSecond layer.",
            "tags": [{"tag": "glass; froth"}, {"tag": "ion reeds"}, {"tag": "circuits"}]
        }),
    );
    assert!(
        item["notes"][0]
            .as_str()
            .unwrap()
            .contains("R &lt; 5 &amp; keep a log.")
    );
}

#[test]
fn ris_book_report_patent_and_conference_fields_resolve_on_their_own_types() {
    let items = records(
        parse_ris_json,
        "\
TY  - BOOK
BT  - The Fen Gear Compendium
A2  - Virell, Ora
A3  - Sinderwell, Av
TA  - Ternell, Iné
SN  - 978-1-947-28635-1
PB  - Copper Basin Press
CY  - Hush Quay
ET  - Revised
SP  - 386
ER  -
TY  - RPRT
TI  - A Gauge for Silver Reeds
PB  - Fen Instruments Office
M1  - FIO-77
M3  - Bench memorandum
M2  - Calibrated after dusk
UR  - https://doi.org/10.5555/gauge.silver-reeds
PY  - 2037
DA  - 2038/11/05/
ER  -
TY  - PAT
TI  - Reinforced Fog Vane
A1  - Neral, Ino
A2  - Halven, Ro
IS  - RP-7842
PY  - 2037/12
ER  -
TY  - CONF
TI  - Resonance in hollow reeds
T2  - Proceedings of the Nacre Exchange
T3  - Acoustics Papers
C3  - Nacre Exchange
SP  - 19-28
EP  - 48
ER  -
",
    );
    assert_eq!(items.len(), 4);
    fields(
        &items[0]["data"],
        json!({
            "title": "The Fen Gear Compendium", "publisher": "Copper Basin Press", "place": "Hush Quay",
            "edition": "Revised", "ISBN": "978-1-947-28635-1", "numPages": "386",
            "creators": [
                {"creatorType":"editor", "firstName":"Ora", "lastName":"Virell"},
                {"creatorType":"seriesEditor", "firstName":"Av", "lastName":"Sinderwell"},
                {"creatorType":"translator", "firstName":"Iné", "lastName":"Ternell"}
            ]
        }),
    );
    fields(
        &items[1]["data"],
        json!({
            "institution": "Fen Instruments Office", "reportNumber": "FIO-77", "reportType": "Bench memorandum",
            "date": "2037", "extra": "Calibrated after dusk"
        }),
    );
    assert!(items[1]["data"].get("DOI").is_none());
    fields(
        &items[2]["data"],
        json!({"patentNumber": "RP-7842", "issueDate": "2037-12"}),
    );
    assert_eq!(items[2]["data"]["creators"][0]["creatorType"], "inventor");
    assert_eq!(
        items[2]["data"]["creators"][1]["creatorType"],
        "contributor"
    );
    fields(
        &items[3]["data"],
        json!({
            "proceedingsTitle": "Proceedings of the Nacre Exchange",
            "conferenceName": "Nacre Exchange", "pages": "19–28"
        }),
    );
}

#[test]
fn ris_export_round_trips_unicode_creators_pages_tags_and_partial_dates() {
    let input = json!([{"data": {
        "itemType": "journalArticle", "title": "Lacquer mirrors above the weir",
        "publicationTitle": "Paper Weir Review", "date": "2040-08", "pages": "217–238",
        "DOI": "10.5555/lacquer.mirror", "creators": [{"creatorType": "author", "firstName": "Aïo", "lastName": "Velren"}]
    }, "tags": ["lacquer", "water optics"], "notes": ["Verify the third mirror."]}]);
    let text = export_items_json("ris", &input.to_string(), None).unwrap();
    let item = record(parse_ris_json, &text);
    fields(&item["data"], input[0]["data"].clone());
    assert_eq!(
        item["data"]["tags"],
        json!([{"tag": "lacquer"}, {"tag": "water optics"}])
    );
    assert!(
        item["notes"][0]
            .as_str()
            .unwrap()
            .contains("Verify the third mirror.")
    );
}

#[test]
fn ris_places_explicit_dataset_dois_and_book_catalog_fields() {
    let items = records(
        parse_ris_json,
        "\
TY  - DATA
TI  - Ledgers of the Copper Reed Observatory
AB  - Three seasons of aperture readings.
PB  - Lorn Drift Data Vault
DO  - doi:10.5555/observatory.apertures
L2  - https://lorn.example.invalid/readings
ER  -
TY  - SER
TI  - Drawing Porcelain Echoes
T3  - Workshop Plates
VL  - 12
CN  - LR-GL.62
DB  - Loom Register
LA  - gl
PP  - Spindle Cove
ST  - Porcelain Echoes
Y1  - 2036/07/
SP  -
EP  - 118
ER  -",
    );
    assert_eq!(items.len(), 2);
    fields(
        &items[0]["data"],
        json!({
            "itemType": "dataset", "abstractNote": "Three seasons of aperture readings.",
            "repository": "Lorn Drift Data Vault", "DOI": "10.5555/observatory.apertures",
            "url": "https://lorn.example.invalid/readings"
        }),
    );
    fields(
        &items[1]["data"],
        json!({
            "itemType": "book", "series": "Workshop Plates", "volume": "12", "callNumber": "LR-GL.62",
            "libraryCatalog": "Loom Register", "language": "gl", "place": "Spindle Cove",
            "shortTitle": "Porcelain Echoes", "date": "2036-07", "numPages": "118"
        }),
    );
}

#[test]
fn csl_export_and_import_keep_annotations_keywords_and_external_ids() {
    let input = json!([{"data": {
        "itemType": "book", "title": "Ash Dials and Hush Springs", "date": "2038",
        "extra": "PMID: 816709425\nPMCID: PMC82941750\nBench log",
        "creators": [{"creatorType": "author", "name": "Dusk Dial Society"}]
    }, "tags": ["dials", "springs", "dials"], "notes": ["Check V<5 & R>2.", "Recheck the springs."]}]);
    let text = export_items_json("csljson", &input.to_string(), None).unwrap();
    let item = record(parse_csl_json, &text);
    fields(
        &item["data"],
        json!({
            "title": "Ash Dials and Hush Springs", "itemType": "book", "date": "2038",
            "creators": input[0]["data"]["creators"], "tags": [{"tag": "dials"}, {"tag": "springs"}]
        }),
    );
    let extra = item["data"]["extra"].as_str().unwrap();
    for line in ["PMID: 816709425", "PMCID: PMC82941750", "Bench log"] {
        assert!(extra.lines().any(|entry| entry == line), "{extra:?}");
    }
    let note = item["notes"][0].as_str().unwrap();
    assert!(note.contains("Check V&lt;5 &amp; R&gt;2."));
    assert!(note.contains("Recheck the springs."));
}

#[test]
fn endnote_numeric_types_and_styles_import_text_without_xml_markup() {
    let source = r#"<xml><records>
  <record><ref-type name="unrecognized">17</ref-type>
    <titles><title><style face="bold">Glass</style> &amp; <style face="italic">Sable</style><style face="superscript">2</style></title>
      <secondary-title>Abbreviated fallback</secondary-title><short-title>Glass Sable</short-title></titles>
    <periodical><full-title>Journal of Thermal Shadows</full-title><abbr-1>J Therm Shadows</abbr-1></periodical>
    <contributors><authors><author>Vellum, Indi P., Sr.</author><author>Rime Loom Bureau</author></authors></contributors>
    <pages>48--74</pages><volume>21</volume><number>3</number>
    <dates><year>2040</year><pub-dates><date>2041 Feb 18</date></pub-dates></dates>
    <isbn>2874-3911</isbn><electronic-resource-num>https://doi.org/10.5555/thermal.sable</electronic-resource-num>
    <urls><related-urls><url>https://thermal.example.invalid/sable</url></related-urls></urls>
    <keywords><keyword>glass; thermals</keyword><keyword>glass</keyword><keyword>rime circuits</keyword></keywords>
    <notes>Ladder &lt; 8.</notes><research-notes>Keep the wafer cool.</research-notes>
  </record>
  <record><ref-type name="Thesis">17</ref-type><titles><title>A Mica Wake</title></titles></record>
</records></xml>"#;
    let items = records(parse_endnote_xml_json, source);
    assert_eq!(items.len(), 2);
    fields(
        &items[0]["data"],
        json!({
            "itemType": "journalArticle", "title": "Glass & Sable2", "shortTitle": "Glass Sable",
            "publicationTitle": "Journal of Thermal Shadows", "journalAbbreviation": "J Therm Shadows",
        "pages": "48––74", "volume": "21", "issue": "3", "date": "2040-02-18", "ISSN": "2874-3911",
            "DOI": "10.5555/thermal.sable", "url": "https://thermal.example.invalid/sable",
            "creators": [
                {"creatorType": "author", "firstName": "Indi P., Sr.", "lastName": "Vellum"},
                {"creatorType": "author", "name": "Rime Loom Bureau"}
            ],
            "tags": [{"tag":"glass"}, {"tag":"thermals"}, {"tag":"rime circuits"}]
        }),
    );
    assert_eq!(items[0]["notes"].as_array().unwrap().len(), 2);
    assert!(
        items[0]["notes"][0]
            .as_str()
            .unwrap()
            .contains("Ladder &lt; 8.")
    );
    fields(
        &items[1]["data"],
        json!({"itemType": "thesis", "thesisType": "Thesis"}),
    );
}

#[test]
fn endnote_chapter_uses_book_title_and_schema_aware_creator_roles() {
    let item = record(
        parse_endnote_xml_json,
        r#"
<xml><records><record>
  <ref-type>5</ref-type><titles><title>Counting Quiet Fins</title><secondary-title>Blue Flume Manual</secondary-title></titles>
  <periodical><full-title>Discarded serial metadata</full-title></periodical>
  <contributors>
    <authors><author>Orren, Lia R.</author></authors>
    <secondary-authors><author>Bell Fen Cartographers</author></secondary-authors>
    <tertiary-authors><author>Argell, Vey</author></tertiary-authors>
    <translated-authors><author>Mallowell, Æda</author></translated-authors>
  </contributors>
  <isbn>9781947286351</isbn><electronic-resource-num>Tray C7</electronic-resource-num>
  <publisher>Gilt Eel Press</publisher><pub-location>Cinnabar Ford</pub-location>
  <dates><year>2034</year><pub-dates><date>unresolved</date></pub-dates></dates>
</record></records></xml>"#,
    );
    fields(
        &item["data"],
        json!({
            "itemType": "bookSection", "bookTitle": "Blue Flume Manual", "publisher": "Gilt Eel Press",
            "place": "Cinnabar Ford", "date": "2034", "ISBN": "9781947286351", "extra": "Tray C7",
            "creators": [
                {"creatorType": "author", "firstName": "Lia R.", "lastName": "Orren"},
                {"creatorType": "editor", "name": "Bell Fen Cartographers"},
                {"creatorType": "seriesEditor", "firstName": "Vey", "lastName": "Argell"},
                {"creatorType": "translator", "firstName": "Æda", "lastName": "Mallowell"}
            ]
        }),
    );
}

#[test]
fn endnote_skips_empty_records_and_accepts_date_only_entries() {
    let result = parse(
        parse_endnote_xml_json,
        "\u{feff}<xml><records>\
        <record/><record><dates><year>2034</year></dates></record>\
        <record><titles><title>Indigo Loom File</title></titles></record></records></xml>",
    );
    assert_eq!(
        result["errors"],
        json!(["record 1 has no title, author or date"])
    );
    assert_eq!(result["items"].as_array().unwrap().len(), 2);
    assert_eq!(result["items"][0]["data"]["date"], "2034");
    assert_eq!(result["items"][1]["data"]["title"], "Indigo Loom File");
}

#[test]
fn mods_namespaced_serial_combines_host_metadata_pages_and_links() {
    let item = record(
        parse_mods_json,
        r#"
<m:mods xmlns:m="http://www.loc.gov/mods/v3">
  <m:titleInfo type="abbreviated"><m:title>Froth maps</m:title></m:titleInfo>
  <m:titleInfo><m:nonSort>The</m:nonSort><m:title>Froth Atlas:</m:title><m:subTitle>Quiet eddies</m:subTitle>
    <m:partNumber>V</m:partNumber><m:partName>Mica Reach</m:partName></m:titleInfo>
  <m:name type="personal"><m:namePart type="family">Serevin</m:namePart><m:namePart type="given">Véna R.</m:namePart>
    <m:role><m:roleTerm type="code" authority="marcrelator">aut</m:roleTerm></m:role></m:name>
  <m:relatedItem type="host"><m:titleInfo><m:title>Annals of Quartz Hydrology</m:title></m:titleInfo>
    <m:titleInfo type="abbreviated"><m:title>Ann Quartz Hydrol</m:title></m:titleInfo>
    <m:identifier type="issn">2874-3911 (online)</m:identifier>
    <m:originInfo><m:issuance>continuing</m:issuance><m:dateIssued>May 2036</m:dateIssued></m:originInfo>
    <m:part><m:detail type="volume"><m:number>6</m:number></m:detail><m:detail type="issue">3</m:detail>
      <m:extent unit="pages"><m:start>61</m:start><m:end>79</m:end></m:extent></m:part></m:relatedItem>
  <m:identifier type="doi">10.5555/froth.atlas</m:identifier>
  <m:location><m:url access="preview">https://atlas.example.invalid/thumb</m:url>
    <m:url>https://atlas.example.invalid/mirror</m:url>
    <m:url usage="primary display" dateLastAccessed="2038-03-07">https://atlas.example.invalid/folio</m:url>
    <m:url access="raw object" displayLabel="Foldout">https://atlas.example.invalid/foldout.pdf</m:url></m:location>
  <m:subject><m:topic>eddies</m:topic><m:topic>eddies</m:topic><m:topic>mica</m:topic></m:subject>
  <m:language><m:languageTerm type="text">English</m:languageTerm><m:languageTerm type="code">eng</m:languageTerm></m:language>
  <m:note type="conservation">Keep folded</m:note>
</m:mods>"#,
    );
    fields(
        &item["data"],
        json!({
            "itemType": "journalArticle", "title": "The Froth Atlas: Quiet eddies. V: Mica Reach", "shortTitle": "Froth maps",
            "publicationTitle": "Annals of Quartz Hydrology", "journalAbbreviation": "Ann Quartz Hydrol",
            "ISSN": "2874-3911", "DOI": "10.5555/froth.atlas", "date": "2036-05", "volume": "6", "issue": "3",
            "pages": "61–79", "url": "https://atlas.example.invalid/folio", "accessDate": "2038-03-07",
            "language": "eng", "tags": [{"tag": "eddies"}, {"tag": "mica"}],
            "creators": [{"creatorType":"author", "firstName":"Véna R.", "lastName":"Serevin"}]
        }),
    );
    fields(
        &item["attachments"][0],
        json!({"title": "Foldout", "url": "https://atlas.example.invalid/foldout.pdf"}),
    );
    assert!(
        item["notes"][0]
            .as_str()
            .unwrap()
            .contains("conservation: Keep folded")
    );
}

#[test]
fn mods_chapter_origin_subjects_and_series_roles_follow_record_structure() {
    let item = record(
        parse_mods_json,
        r#"
<mods>
  <titleInfo><title>Chimes along a tilted quay</title></titleInfo>
  <name type="personal"><namePart>Quellin, Ada N.</namePart><namePart type="date">1983-</namePart></name>
  <name type="corporate"><namePart>Quartz Basin:</namePart><namePart>Field Office</namePart></name>
  <relatedItem type="host">
    <titleInfo><title>Handbook of Moving Quays</title></titleInfo>
    <originInfo><place><placeTerm type="code">xq</placeTerm><placeTerm type="text">Ardent Fen</placeTerm></place>
      <publisher>Marsh Lantern Press</publisher><copyrightDate>2035</copyrightDate><dateIssued>2038</dateIssued></originInfo>
    <identifier type="isbn">978 - 1 - 947 - 28635 - 1 hardback</identifier>
    <part><extent unit="pages"><start>114</start></extent></part>
    <name><namePart type="family">Tendrin</namePart><namePart type="given">Noé</namePart>
      <role><roleTerm type="text">editor</roleTerm></role></name>
  </relatedItem>
  <relatedItem type="series"><titleInfo><title>Harbor Acoustics Papers</title><partNumber>14</partNumber></titleInfo>
    <name type="corporate"><namePart>Brass Flume Bureau</namePart></name></relatedItem>
</mods>"#,
    );
    fields(
        &item["data"],
        json!({
            "itemType": "bookSection", "bookTitle": "Handbook of Moving Quays",
            "publisher": "Marsh Lantern Press", "place": "Ardent Fen", "date": "2035",
            "ISBN": "9781947286351", "pages": "114", "series": "Harbor Acoustics Papers", "seriesNumber": "14",
            "creators": [
                {"creatorType":"author", "firstName":"Ada N.", "lastName":"Quellin"},
                {"creatorType":"author", "name":"Quartz Basin: Field Office"},
                {"creatorType":"editor", "firstName":"Noé", "lastName":"Tendrin"},
                {"creatorType":"seriesEditor", "name":"Brass Flume Bureau"}
            ]
        }),
    );
}

#[test]
fn mods_genres_resource_types_and_creator_roles_cover_mixed_catalogs() {
    let cases = [
        ("<genre authority='local'>hearing</genre>", "hearing"),
        ("<genre>government publication</genre>", "report"),
        ("<genre authority='marcgt'>letter</genre>", "letter"),
        ("<genre authority='local'>bill</genre>", "bill"),
        ("<genre authority='marcgt'>theses</genre>", "thesis"),
        ("<genre authority='dct'>software</genre>", "computerProgram"),
        ("<genre authority='dct'>still image</genre>", "artwork"),
        ("<typeOfResource>cartographic</typeOfResource>", "map"),
        (
            "<typeOfResource>sound recording-musical</typeOfResource>",
            "audioRecording",
        ),
        (
            "<typeOfResource>moving image</typeOfResource>",
            "videoRecording",
        ),
        ("<genre>motion picture</genre>", "film"),
        ("<genre>magazine article</genre>", "magazineArticle"),
        ("<genre>newspaper</genre>", "newspaperArticle"),
        ("<genre>unassigned class</genre>", "document"),
        (
            "<physicalDescription><internetMediaType>text/html</internetMediaType></physicalDescription>",
            "webpage",
        ),
    ];
    let mut source = String::from("<modsCollection>");
    for (index, (metadata, _)) in cases.iter().enumerate() {
        source.push_str(&format!(
            "<mods><titleInfo><title>Fen artifact {index}</title></titleInfo>{metadata}</mods>"
        ));
    }
    source.push_str("</modsCollection>");
    let items = records(parse_mods_json, &source);
    assert_eq!(items.len(), cases.len());
    for (item, (_, kind)) in items.iter().zip(cases) {
        assert_eq!(item["data"]["itemType"], kind, "{item}");
    }

    let item = record(
        parse_mods_json,
        r#"
<mods><genre authority="marcgt">letter</genre><titleInfo><title>Dispatch from the Silt Gimbal</title></titleInfo>
<name><namePart type="family">Cressell</namePart><namePart type="given">Vio</namePart>
<role><roleTerm type="code" authority="marcrelator">rcp</roleTerm></role></name></mods>"#,
    );
    assert_eq!(item["data"]["creators"][0]["creatorType"], "recipient");
}

#[test]
fn mods_export_preserves_sensitive_xml_text_and_normalizes_page_ranges() {
    let input = json!([{"data": {
        "itemType": "bookSection", "title": "Nacre <mist> & glass", "bookTitle": "The Frost Loom Guide",
        "publisher": "Glass & Reed Editions", "pages": "238-257", "date": "2037", "ISBN": "9781947286351",
        "creators": [{"creatorType":"author", "firstName":"Síra", "lastName":"Vellane"}]
    }, "tags": ["cold glass"], "notes": ["Record both facets."]}]);
    let text = export_items_json("mods", &input.to_string(), None).unwrap();
    assert!(text.contains("Nacre &lt;mist&gt; &amp; glass"));
    let item = record(parse_mods_json, &text);
    let mut expected = input[0]["data"].clone();
    expected["pages"] = json!("238–257");
    fields(&item["data"], expected);
    assert_eq!(item["data"]["tags"], json!([{"tag":"cold glass"}]));
    assert!(
        item["notes"][0]
            .as_str()
            .unwrap()
            .contains("Record both facets.")
    );
}

#[test]
fn mods_keeps_unknown_date_text_and_prefers_origin_over_part_dates() {
    let items = records(
        parse_mods_json,
        r#"
<modsCollection>
  <mods><genre>book</genre><titleInfo><title>Frost Spindle Index</title></titleInfo>
    <originInfo><copyrightDate>c2035</copyrightDate><dateIssued>2037</dateIssued></originInfo></mods>
  <mods><genre>map</genre><titleInfo><title>Survey of the Hollow Reed Estuary</title></titleInfo>
    <originInfo><dateIssued>2031-2034</dateIssued></originInfo><part><date>2040</date></part></mods>
  <mods><genre>book</genre><titleInfo><title>Brass Herons of Plume Island</title></titleInfo>
    <originInfo><dateOther>2038</dateOther></originInfo><part><date>2039</date></part></mods>
</modsCollection>"#,
    );
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["data"]["date"], "c2035");
    assert_eq!(items[1]["data"]["date"], "2031-2034");
    assert!(items[2]["data"].get("date").is_none());
}

#[test]
fn mods_physical_extents_locations_and_rights_use_type_specific_fields() {
    let items = records(
        parse_mods_json,
        r#"
<modsCollection>
  <mods><genre>book</genre><titleInfo><title>Two Chime Gardens</title></titleInfo>
    <physicalDescription><extent>xv, 346 pages</extent><extent>2 volumes</extent></physicalDescription>
    <classification>RILL 48.7</classification><location><physicalLocation>Room D</physicalLocation>
      <physicalLocation>Bin 17</physicalLocation></location>
    <abstract>Acoustic survey.</abstract><abstract> Includes winter specimens. </abstract>
    <recordInfo><recordContentSource>Fen Survey Register</recordContentSource></recordInfo>
    <tableOfContents>Lower Garden; Upper Garden</tableOfContents></mods>
  <mods><typeOfResource>sound recording-musical</typeOfResource><titleInfo><title>Bells for Glazed Reeds</title></titleInfo>
    <name><namePart type="family">Glassen</namePart><namePart type="given">Ilo</namePart>
      <role><roleTerm type="code" authority="marcrelator">cmp</roleTerm></role></name>
    <physicalDescription><extent>3 sound discs</extent></physicalDescription>
    <originInfo><publisher>Tarn Bell Records</publisher><dateIssued>p2036</dateIssued></originInfo>
    <accessCondition>Open for listening</accessCondition></mods>
  <mods><genre authority="marcgt">web site</genre><titleInfo><title>Amber Wing Register</title></titleInfo>
    <originInfo><publisher>Umber Meter Registry</publisher></originInfo><accessCondition>Open data</accessCondition>
    <location><url usage="primary">https://umber.example.invalid/amber</url></location></mods>
</modsCollection>"#,
    );
    assert_eq!(items.len(), 3);
    fields(
        &items[0]["data"],
        json!({
            "numPages": "346", "numberOfVolumes": "2", "archiveLocation": "Room D; Bin 17",
            "abstractNote": "Acoustic survey.\n\nIncludes winter specimens.",
            "callNumber": "RILL 48.7", "libraryCatalog": "Fen Survey Register"
        }),
    );
    assert!(
        items[0]["notes"][0]
            .as_str()
            .unwrap()
            .contains("Lower Garden; Upper Garden")
    );
    fields(
        &items[1]["data"],
        json!({
            "itemType": "audioRecording", "numberOfVolumes": "3", "label": "Tarn Bell Records",
            "date": "p2036", "rights": "Open for listening",
            "creators": [{"creatorType":"composer", "firstName":"Ilo", "lastName":"Glassen"}]
        }),
    );
    fields(
        &items[2]["data"],
        json!({
            "itemType": "webpage", "websiteTitle": "Umber Meter Registry", "rights": "Open data",
            "url": "https://umber.example.invalid/amber"
        }),
    );
}

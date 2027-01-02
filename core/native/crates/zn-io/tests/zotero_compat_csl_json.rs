// SPDX-License-Identifier: Apache-2.0

use serde_json::{Value, json};
use zn_io::csljson::{export_csl_json, parse_csl_json};

fn exported(items: Value) -> Value {
    serde_json::from_str(&export_csl_json(&items.to_string()).unwrap()).unwrap()
}

fn export_one(data: Value) -> Value {
    exported(json!([{"data": data}]))[0].clone()
}

fn imported(input: Value) -> Value {
    let result: Value = serde_json::from_str(&parse_csl_json(&input.to_string())).unwrap();
    assert_eq!(result["errors"], json!([]), "{input}");
    result["items"].clone()
}

fn import_one(input: Value) -> Value {
    let items = imported(input);
    assert_eq!(items.as_array().unwrap().len(), 1);
    items[0]["data"].clone()
}

#[test]
fn every_public_item_type_exports_to_an_explicit_csl_type() {
    let types = [
        ("artwork", "graphic"),
        ("attachment", "document"),
        ("audioRecording", "song"),
        ("bill", "bill"),
        ("blogPost", "post-weblog"),
        ("book", "book"),
        ("bookSection", "chapter"),
        ("case", "legal_case"),
        ("computerProgram", "software"),
        ("conferencePaper", "paper-conference"),
        ("dataset", "dataset"),
        ("dictionaryEntry", "entry-dictionary"),
        ("document", "document"),
        ("email", "personal_communication"),
        ("encyclopediaArticle", "entry-encyclopedia"),
        ("film", "motion_picture"),
        ("forumPost", "post"),
        ("hearing", "hearing"),
        ("instantMessage", "personal_communication"),
        ("interview", "interview"),
        ("journalArticle", "article-journal"),
        ("letter", "personal_communication"),
        ("magazineArticle", "article-magazine"),
        ("manuscript", "manuscript"),
        ("map", "map"),
        ("newspaperArticle", "article-newspaper"),
        ("note", "document"),
        ("patent", "patent"),
        ("podcast", "broadcast"),
        ("preprint", "article"),
        ("presentation", "speech"),
        ("radioBroadcast", "broadcast"),
        ("report", "report"),
        ("standard", "standard"),
        ("statute", "legislation"),
        ("thesis", "thesis"),
        ("tvBroadcast", "broadcast"),
        ("videoRecording", "motion_picture"),
        ("webpage", "webpage"),
    ];
    let schema = zn_base::schema::get_schema();
    assert_eq!(types.len(), schema.item_types.len());
    for (item_type, csl_type) in types {
        assert!(zn_base::schema::has_item_type(item_type));
        let title = format!("Catalog of Vapor Instruments, {item_type} folio");
        let title_field = zn_base::schema::field_for(item_type, "title").unwrap_or("title");
        let data = json!({"itemType": item_type, (title_field): title, "date": "2032"});
        let csl = export_one(data);
        assert_eq!(csl["type"], csl_type, "{item_type}");
        assert_eq!(csl["title"], title, "{item_type}");
        let imported = import_one(csl);
        let canonical_item_type = match item_type {
            "attachment" | "note" | "preprint" => "document",
            "email" | "instantMessage" => "letter",
            "podcast" | "radioBroadcast" => "tvBroadcast",
            "videoRecording" => "film",
            _ => item_type,
        };
        assert_eq!(imported["itemType"], canonical_item_type, "{item_type}");
        let imported_title = zn_base::schema::field_for(canonical_item_type, "title").unwrap();
        assert_eq!(imported[imported_title], title, "{item_type}");
    }
}

#[test]
fn citation_metadata_is_stable_across_import_and_export() {
    let original = json!({
        "type": "article-journal",
        "title": "Salt Lanterns in Thin Air",
        "title-short": "Salt Lanterns",
        "container-title": "Journal of Hollow Weather",
        "container-title-short": "J. Hollow Weather",
        "issued": {"date-parts": [["2036", 2, 29]]},
        "accessed": {"date-parts": [[2037, 1, 4]]},
        "volume": 16,
        "issue": 4,
        "page": "52--67",
        "DOI": "https://doi.org/10.5555/hollow-weather.lanterns",
        "URL": "https://weather-ledger.example.invalid/lanterns",
        "abstract": "A survey of instruments suspended above the frost line.",
        "language": "en-NZ",
        "archive": "Cloudhouse Cabinet",
        "archive_location": "Drawers V and VI",
        "call-number": "CHC-Q17",
        "source": "Vapor Index",
        "author": [{"given": "Tera", "family": "Cairnwell"}],
        "editor": [{"literal": "Zephyr Meter Guild"}]
    });
    let data = import_one(original.clone());
    assert_eq!(data["date"], "2036-02-29");
    assert_eq!(data["accessDate"], "2037-01-04");
    assert_eq!(data["pages"], "52–67");
    assert_eq!(data["volume"], "16");
    assert_eq!(data["issue"], "4");
    let csl = export_one(data);
    for field in [
        "type",
        "title",
        "title-short",
        "container-title",
        "container-title-short",
        "accessed",
        "URL",
        "abstract",
        "language",
        "archive",
        "archive_location",
        "call-number",
        "source",
        "author",
    ] {
        assert_eq!(csl[field], original[field], "{field}");
    }
    assert_eq!(csl["editor"], original["editor"]);
    assert_eq!(csl["issued"], json!({"date-parts": [[2036, 2, 29]]}));
    assert_eq!(csl["DOI"], "10.5555/hollow-weather.lanterns");
    assert_eq!(csl["page"], "52–67");
    assert_eq!(csl["volume"], "16");
    assert_eq!(csl["issue"], "4");
    assert_eq!(csl["id"], csl["citation-key"]);
    assert!(!csl["id"].as_str().unwrap().is_empty());
}

#[test]
fn chapter_metadata_and_roles_survive_schema_mapping() {
    let csl = json!({
        "type": "chapter",
        "title": "A Compass for Quiet Valleys",
        "container-title": "Manual of Hushed Instruments",
        "collection-title": "Folio Studies",
        "collection-number": 7,
        "volume": 2,
        "number-of-volumes": 5,
        "edition": 3,
        "ISBN": "9781947286351",
        "publisher": "Shale Reed Press",
        "publisher-place": "Vesper Quay",
        "page": "159–184",
        "issued": {"raw": "May 2038"},
        "container-author": [{"family": "Reedlyn", "given": "Ova"}],
        "editor": [{"family": "Loam", "given": "Suri"}],
        "translator": [{"family": "Mirelyn", "given": "Evin"}]
    });
    let data = import_one(csl.clone());
    assert_eq!(data["bookTitle"], csl["container-title"]);
    assert_eq!(data["date"], "2038-05");
    assert_eq!(data["creators"][0]["creatorType"], "editor");
    assert_eq!(data["creators"][1]["creatorType"], "translator");
    assert_eq!(data["creators"][2]["creatorType"], "bookAuthor");
    let back = export_one(data);
    for field in [
        "title",
        "container-title",
        "collection-title",
        "ISBN",
        "publisher",
        "publisher-place",
        "page",
        "container-author",
        "editor",
        "translator",
    ] {
        assert_eq!(back[field], csl[field], "{field}");
    }
    for (field, number) in [
        ("collection-number", "7"),
        ("volume", "2"),
        ("number-of-volumes", "5"),
        ("edition", "3"),
    ] {
        assert_eq!(back[field], number, "{field}");
    }
    assert_eq!(back["issued"], json!({"date-parts": [[2038, 5]]}));
}

#[test]
fn current_short_title_takes_precedence_and_null_uses_the_legacy_key() {
    for (current, expected) in [
        (Value::Null, "Prism Folio"),
        (json!("Prism Study"), "Prism Study"),
    ] {
        let item = import_one(json!({
            "type": "graphic", "title": "Underside of the Frost Prism",
            "title-short": current, "shortTitle": "Prism Folio"
        }));
        assert_eq!(item["shortTitle"], expected);
        let back = export_one(item);
        assert_eq!(back["title-short"], expected);
        assert!(back.get("shortTitle").is_none());
    }
}

#[test]
fn presentations_keep_event_location_and_allow_it_to_be_absent() {
    let talk = json!({
        "type": "speech", "title": "The Violet Flywheel",
        "event-place": "Ternfall Basin"
    });
    let mut item = import_one(talk);
    assert_eq!(item["place"], "Ternfall Basin");
    item["meetingName"] = json!("Symposium on Quiet Bearings");
    let back = export_one(item);
    assert_eq!(back["event-place"], "Ternfall Basin");
    assert_eq!(back["event"], "Symposium on Quiet Bearings");
    assert_eq!(back["event-title"], "Symposium on Quiet Bearings");
    assert!(back.get("publisher-place").is_none());
    let remote = import_one(json!({"type": "speech", "title": "Ice-lens field call"}));
    assert!(remote.get("place").is_none());
    assert!(export_one(remote).get("event-place").is_none());
}

#[test]
fn conference_import_accepts_both_event_title_spellings() {
    for key in ["event", "event-title"] {
        let item = import_one(json!({
            "type": "paper-conference", "title": "Quill Motion in Still Air",
            (key): "Sable Workshop on Quill Motion", "event-place": "Marshbell Locks",
            "container-title": "Notes from the Sable Workshop"
        }));
        assert_eq!(item["conferenceName"], "Sable Workshop on Quill Motion");
        assert_eq!(item["place"], "Marshbell Locks");
        assert_eq!(item["proceedingsTitle"], "Notes from the Sable Workshop");
        let back = export_one(item);
        assert_eq!(back["event"], "Sable Workshop on Quill Motion");
        assert_eq!(back["event-title"], "Sable Workshop on Quill Motion");
        assert_eq!(back["event-place"], "Marshbell Locks");
    }
}

#[test]
fn literal_names_stay_literal_and_structured_particles_stay_with_their_name_parts() {
    let source = json!({
        "type": "book", "title": "A Primer on Glass Tides",
        "author": [
            {"family": "Veldlyn", "given": "Ané", "dropping-particle": "di", "non-dropping-particle": "van der"},
            {"literal": "The Éclat de Brume Guild", "family": "ignored"},
            null,
            {}
        ]
    });
    let item = import_one(source);
    assert_eq!(
        item["creators"],
        json!([
            {"creatorType": "author", "firstName": "Ané di", "lastName": "van der Veldlyn"},
            {"creatorType": "author", "name": "The Éclat de Brume Guild"}
        ])
    );
    assert_eq!(
        export_one(item)["author"],
        json!([
            {"given": "Ané di", "family": "van der Veldlyn"},
            {"literal": "The Éclat de Brume Guild"}
        ])
    );
}

#[test]
fn standalone_note_titles_use_the_first_content_block_and_keep_unicode_whole() {
    for (html, expected) in [
        (
            "<h2>Quartz &amp; Rime</h2><div>Details for tomorrow</div>",
            "Quartz & Rime",
        ),
        (
            "<section>\n<p>Hush meter<br />calibration</p>\n</section>\n<p>Afterword</p>",
            "Hush meter calibration",
        ),
    ] {
        let csl = export_one(json!({"itemType": "note", "note": html}));
        assert_eq!(csl["type"], "document");
        assert_eq!(csl["title"], expected);
        assert_eq!(import_one(csl)["title"], expected);
    }
    let long = format!("{}z", "霧".repeat(120));
    let csl = export_one(json!({"itemType": "note", "note": long}));
    assert_eq!(csl["title"], "霧".repeat(120));
}

#[test]
fn attachment_and_web_access_dates_preserve_the_written_calendar_day() {
    for (date, day) in [
        ("2036-02-29 23:58:04", 29),
        ("2036-02-01T00:01Z", 1),
        ("2036-02-29T23:59:59.125Z", 29),
    ] {
        let link = "https://starlit-rill.example.invalid/log-scan.pdf";
        let csl = export_one(
            json!({"itemType": "attachment", "title": "Starlit Rill Log", "url": link, "accessDate": date}),
        );
        assert_eq!(csl["type"], "document");
        assert_eq!(csl["title"], "Starlit Rill Log");
        assert_eq!(csl["URL"], link);
        assert_eq!(csl["accessed"], json!({"date-parts": [[2036, 2, day]]}));
        let restored = import_one(csl);
        assert_eq!(restored["title"], "Starlit Rill Log");
        assert_eq!(restored["url"], link);
        assert_eq!(restored["accessDate"], format!("2036-02-{day:02}"));
    }
    let site = export_one(
        json!({"itemType": "webpage", "title": "Frozen Dial Register", "accessDate": "2039-12-31T23:59:59Z"}),
    );
    assert_eq!(site["accessed"], json!({"date-parts": [[2039, 12, 31]]}));
}

#[test]
fn advanced_variables_export_from_dedicated_fields_and_extra() {
    let patent = export_one(json!({
        "itemType": "patent", "patentNumber": "RV-7802", "title": "Self-shading bubble gauge",
        "issuingAuthority": "Ravel Basin Registry", "filingDate": "2033-04-06",
        "issueDate": "2035-02-07", "priorityDate": "2032-01",
        "legalStatus": "Granted", "references": "Relates to RV-6311"
    }));
    assert_eq!(patent["number"], "RV-7802");
    assert_eq!(patent["authority"], "Ravel Basin Registry");
    assert_eq!(patent["references"], "Relates to RV-6311");
    assert_eq!(patent["status"], "Granted");
    assert_eq!(patent["submitted"], json!({"date-parts": [[2033, 4, 6]]}));
    assert_eq!(patent["issued"], json!({"date-parts": [[2035, 2, 7]]}));
    assert_eq!(patent["original-date"], json!({"date-parts": [[2032, 1]]}));

    let source = export_one(json!({
        "itemType": "map", "title": "The Cartography of Hollow Sparks", "scale": "1:18,000",
        "rights": "Open survey", "extra": "Original Publisher: Nacre Survey\nOriginal Publisher Place: Vela Reach\nOriginal Author: Orlen || Iva\nSurveyor remarks"
    }));
    assert_eq!(source["scale"], "1:18,000");
    assert_eq!(source["license"], "Open survey");
    assert_eq!(source["original-publisher"], "Nacre Survey");
    assert_eq!(source["original-publisher-place"], "Vela Reach");
    assert_eq!(
        source["original-author"],
        json!([{"family": "Orlen", "given": "Iva"}])
    );
    assert_eq!(source["note"], "Surveyor remarks");
}

#[test]
fn import_keeps_valid_records_alongside_shape_errors() {
    let source = "\u{feff}{\"items\":[null,{},\
        {\"type\":\"article\",\"title\":\"A Paper Bridge\"},\
        {\"type\":\"article\",\"title\":\"A Lattice of Ice\",\"DOI\":\"10.5555/ice-lattice\"},\
        {\"type\":\"thesis\",\"issued\":{\"literal\":\"early frost\"}}]}";
    let result: Value = serde_json::from_str(&parse_csl_json(source)).unwrap();
    let types: Vec<_> = result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| &item["data"]["itemType"])
        .collect();
    assert_eq!(types, ["document", "preprint", "thesis"]);
    assert_eq!(result["items"][2]["data"]["thesisType"], "Thesis");
    assert_eq!(
        result["errors"],
        json!([
            "entry 1 is not an object",
            "entry 2 has no title, author or date"
        ])
    );
    for source in ["[", "false"] {
        let rejected: Value = serde_json::from_str(&parse_csl_json(source)).unwrap();
        assert_eq!(rejected["items"], json!([]));
        assert_eq!(rejected["errors"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn date_ranges_circa_and_negative_years_survive_csl_json_round_trip() {
    for (issued, expected_field) in [
        (json!({"date-parts": [[2019], [2021]]}), "2019/2021"),
        (
            json!({"date-parts": [[2019, 5], [2021, 6]]}),
            "2019-05/2021-06",
        ),
        (json!({"date-parts": [[1850]], "circa": true}), "c. 1850"),
        (
            json!({"date-parts": [[2019], [2021]], "circa": true}),
            "c. 2019/2021",
        ),
        (json!({"date-parts": [[-429]]}), "-0429"),
        (json!({"date-parts": [[-50]]}), "-0050"),
        (json!({"date-parts": [[-500], [-400]]}), "-0500/-0400"),
        (
            json!({"date-parts": [[-500], [-400]], "circa": true}),
            "c. -0500/-0400",
        ),
    ] {
        let item = import_one(json!({
            "type": "book",
            "title": "Chronicle of Ranges",
            "issued": issued
        }));
        assert_eq!(item["date"], expected_field, "import {issued}");
        let back = export_one(item);
        assert_eq!(back["issued"], issued, "export {expected_field}");
    }

    let patent = import_one(json!({
        "type": "patent",
        "title": "Optical Sensor",
        "issued": {"date-parts": [[2021, 6, 15]]},
        "submitted": {"date-parts": [[2019, 1, 10]]},
        "original-date": {"date-parts": [[2018, 5], [2018, 6]], "circa": true}
    }));
    assert_eq!(patent["issueDate"], "2021-06-15");
    assert_eq!(patent["filingDate"], "2019-01-10");
    assert_eq!(patent["priorityDate"], "c. 2018-05/2018-06");
    let patent_back = export_one(patent);
    assert_eq!(patent_back["issued"], json!({"date-parts": [[2021, 6, 15]]}));
    assert_eq!(patent_back["submitted"], json!({"date-parts": [[2019, 1, 10]]}));
    assert_eq!(
        patent_back["original-date"],
        json!({"date-parts": [[2018, 5], [2018, 6]], "circa": true})
    );

    // Non-patent items preserve `submitted` via `Extra: Submitted: ...` and round-trip it.
    let article = import_one(json!({
        "type": "article-journal",
        "title": "Submitted Preprint",
        "issued": {"date-parts": [[2024]]},
        "submitted": {"date-parts": [[2023, 11, 12]]}
    }));
    assert!(
        article["extra"]
            .as_str()
            .unwrap_or("")
            .contains("Submitted: 2023-11-12")
    );
    let article_back = export_one(article);
    assert_eq!(
        article_back["submitted"],
        json!({"date-parts": [[2023, 11, 12]]})
    );
}

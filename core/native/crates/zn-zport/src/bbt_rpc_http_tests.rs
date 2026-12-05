//! Port of `core/test/bbt/http.test.ts` and `core/test/bbt/rpc-methods.test.ts` onto `handle_bbt_request` / `handle_rpc`.
//!
//! The fixture is the one of the TS test: a Smith article (tag `ml`, in the collection `Thesis`, with a note and a PDF)
//! and a Brown book with the pinned key `brown-anatomy`.

use serde_json::{json, Value};

use super::test_support::*;
use super::{handle_rpc, Pick};

const A: &str = KEY_A;

fn article(key: &str) -> String {
    format!("@article{{{},", key)
}

fn book(key: &str) -> String {
    format!("@book{{{},", key)
}

/// Percent-encode everything that is not a letter or digit (what `encodeURIComponent` does for a JSON text).
fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

// ---------------------------------------------------------------- cayw

#[test]
fn cayw_probe_answers_ready_without_a_picker_for_probe_and_probe_true() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();
    for q in ["?probe", "?probe=true", "?probe=1"] {
        let res = get(&db, &fs, &mut host, &format!("/better-bibtex/cayw{q}"));
        assert_eq!(res.status, 200, "{q}");
        assert_eq!(text(&res), "ready", "{q}");
    }
}

#[test]
fn cayw_explicit_items_in_the_common_formats() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();
    let mut f = |q: &str| {
        text(&get(
            &db,
            &fs,
            &mut host,
            &format!("/better-bibtex/cayw?{q}"),
        ))
    };

    assert_eq!(
        f(&format!("items={A}&format=latex")),
        format!("\\cite{{{}}}", A)
    );
    assert_eq!(
        f(&format!("items={A},brown-anatomy&format=cite")),
        format!("\\cite{{{},brown-anatomy}}", A)
    );
    assert_eq!(
        f(&format!("items={A}&format=citep")),
        format!("\\citep{{{}}}", A)
    );
    assert_eq!(
        f(&format!("items={A}&format=biblatex")),
        format!("\\autocite{{{}}}", A)
    );
    assert_eq!(
        f(&format!("items={A}&format=biblatex&command=parencite")),
        format!("\\parencite{{{}}}", A)
    );
    assert_eq!(
        f(&format!("items={A},brown-anatomy&format=pandoc")),
        format!("@{}; @brown-anatomy", A)
    );
    assert_eq!(
        f(&format!("items={A},brown-anatomy&format=pandoc&brackets=1")),
        format!("[@{}; @brown-anatomy]", A)
    );
    assert_eq!(f("items=brown-anatomy&format=mmd"), "[#brown-anatomy][]");
    assert_eq!(f("items=brown-anatomy&format=typst"), "@brown-anatomy");
    assert!(f("items=brown-anatomy&format=scannable-cite")
        .contains("zotero://select/library/items/BBBBBBB2"));
}

#[test]
fn cayw_an_item_key_works_as_well_as_a_citation_key_and_json_gives_the_pick_data() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();
    let res = get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/cayw?items=BBBBBBB2&format=json",
    );
    assert_eq!(res.status, 200);
    let picks = body_json(&res);
    assert_eq!(picks[0]["citationKey"], "brown-anatomy");
    assert_eq!(picks[0]["itemKey"], "BBBBBBB2");
    assert_eq!(picks[0]["itemData"]["title"], "Surgical anatomy");
}

#[test]
fn cayw_translate_exports_the_picks() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();
    let res = get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/cayw?items=brown-anatomy&format=translate&translator=biblatex",
    );
    assert_eq!(res.status, 200);
    let t = text(&res);
    assert!(t.contains(&book("brown-anatomy")), "{t}");
    assert!(!t.contains("@article"), "only the pick is exported: {t}");
}

#[test]
fn cayw_without_a_picker_and_without_items_the_answer_is_a_clear_503() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();
    let none = get(&db, &fs, &mut host, "/better-bibtex/cayw?format=pandoc");
    assert_eq!(none.status, 503);
    assert!(!text(&none).is_empty());
}

#[test]
fn cayw_with_a_picker_the_picks_are_formatted_with_locator_prefix_and_suffix() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let pick = Pick {
        item_key: "BBBBBBB2".into(),
        citation_key: "brown-anatomy".into(),
        locator: Some("12".into()),
        prefix: Some("see".into()),
        suffix: Some("passim".into()),
        ..Default::default()
    };
    let mut host = Host {
        selected: Vec::new(),
        picker: Some(Some(vec![pick])),
    };
    assert_eq!(
        text(&get(
            &db,
            &fs,
            &mut host,
            "/better-bibtex/cayw?format=pandoc&brackets=1"
        )),
        "[see @brown-anatomy, p. 12 passim]"
    );
    assert_eq!(
        text(&get(
            &db,
            &fs,
            &mut host,
            "/better-bibtex/cayw?format=latex"
        )),
        "\\cite[see][p. 12 passim]{brown-anatomy}"
    );

    // The user closes the picker without choosing: an empty answer, not an error.
    let mut dismissed = Host {
        selected: Vec::new(),
        picker: Some(None),
    };
    let res = get(
        &db,
        &fs,
        &mut dismissed,
        "/better-bibtex/cayw?format=pandoc",
    );
    assert_eq!(res.status, 200);
    assert_eq!(text(&res), "");
}

#[test]
fn cayw_unknown_citation_keys_and_formats_are_errors() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();
    assert_eq!(
        get(&db, &fs, &mut host, "/better-bibtex/cayw?items=nosuchkey").status,
        404
    );
    assert_eq!(
        get(
            &db,
            &fs,
            &mut host,
            &format!("/better-bibtex/cayw?items={A}&format=nonsense")
        )
        .status,
        400
    );
}

// ---------------------------------------------------------------- json-rpc

#[test]
fn rpc_api_ready_and_user_groups() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let r = rpc(&db, &fs, &mut host, "api.ready", json!([]));
    assert_eq!(r["jsonrpc"], "2.0");
    assert_eq!(r["id"], 7);
    assert!(!r["result"]["betterbibtex"].is_null());

    let g = rpc(&db, &fs, &mut host, "user.groups", json!([true]));
    assert_eq!(g["result"][0]["name"], "My Library");
    assert_eq!(g["result"][0]["collections"][0]["name"], "Thesis");
    // Without the flag the collections are left out.
    let plain = rpc(&db, &fs, &mut host, "user.groups", json!([]));
    assert!(plain["result"][0]["collections"].is_null());
}

#[test]
fn rpc_item_search_by_string_returns_csl_with_citekey_and_library() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let r = rpc(&db, &fs, &mut host, "item.search", json!(["radiology"]));
    let found = r["result"].as_array().expect("an array of items");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["citekey"], A);
    assert_eq!(found[0]["library"], "My Library");
    assert_eq!(found[0]["title"], "Deep learning for radiology");
    assert!(found[0]["id"].as_str().unwrap_or("").contains("AAAAAAA1"));

    // It matches citation keys too.
    assert_eq!(
        rpc(&db, &fs, &mut host, "item.search", json!(["brown-anat"]))["result"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    // An empty query returns every regular item (not the note and the PDF).
    assert_eq!(
        rpc(&db, &fs, &mut host, "item.search", json!([""]))["result"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
}

#[test]
fn rpc_item_search_with_condition_tuples() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();
    let citekeys = |v: &Value| -> Vec<String> {
        v["result"]
            .as_array()
            .expect("an array")
            .iter()
            .map(|x| x["citekey"].as_str().unwrap_or("").to_owned())
            .collect()
    };

    let creator = rpc(
        &db,
        &fs,
        &mut host,
        "item.search",
        json!([[["creator", "contains", "brown"]]]),
    );
    assert_eq!(citekeys(&creator), vec!["brown-anatomy".to_owned()]);

    let any = rpc(
        &db,
        &fs,
        &mut host,
        "item.search",
        json!([[
            ["joinMode", "any"],
            ["creator", "contains", "brown"],
            ["title", "contains", "radiology"]
        ]]),
    );
    assert_eq!(any["result"].as_array().map(Vec::len), Some(2));

    // Without joinMode all conditions must hold.
    let all = rpc(
        &db,
        &fs,
        &mut host,
        "item.search",
        json!([[
            ["creator", "contains", "brown"],
            ["title", "contains", "radiology"]
        ]]),
    );
    assert_eq!(all["result"].as_array().map(Vec::len), Some(0));

    let tagged = rpc(
        &db,
        &fs,
        &mut host,
        "item.search",
        json!([[["tag", "is", "ml"]]]),
    );
    assert_eq!(citekeys(&tagged), vec![A.to_owned()]);
}

#[test]
fn rpc_item_citationkey_maps_item_keys_to_citation_keys_and_accepts_object_params() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let r = rpc(
        &db,
        &fs,
        &mut host,
        "item.citationkey",
        json!([["AAAAAAA1", "1:BBBBBBB2", "ZZZZZZZZ"]]),
    );
    assert_eq!(
        r["result"],
        json!({ "AAAAAAA1": A, "1:BBBBBBB2": "brown-anatomy", "ZZZZZZZZ": null })
    );

    let o = rpc(
        &db,
        &fs,
        &mut host,
        "item.citationkey",
        json!({ "item_keys": ["AAAAAAA1"] }),
    );
    assert_eq!(o["result"], json!({ "AAAAAAA1": A }));

    let mut with_selection = Host {
        selected: vec!["BBBBBBB2".to_owned()],
        picker: None,
    };
    let s = rpc(
        &db,
        &fs,
        &mut with_selection,
        "item.citationkey",
        json!(["selected"]),
    );
    assert_eq!(s["result"], json!({ "BBBBBBB2": "brown-anatomy" }));
}

#[test]
fn rpc_item_export_better_biblatex_betterbibtex_unknown_keys_and_the_items_alias() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let r = rpc(
        &db,
        &fs,
        &mut host,
        "item.export",
        json!([[A], "Better BibLaTeX"]),
    );
    assert!(
        r["result"].as_str().unwrap_or("").contains(&article(A)),
        "{r}"
    );

    let c = rpc(
        &db,
        &fs,
        &mut host,
        "item.export",
        json!([["brown-anatomy"], "betterbibtex"]),
    );
    assert!(
        c["result"]
            .as_str()
            .unwrap_or("")
            .contains(&book("brown-anatomy")),
        "{c}"
    );

    let bad = rpc(
        &db,
        &fs,
        &mut host,
        "item.export",
        json!([["nope", A], "biblatex"]),
    );
    assert_eq!(bad["error"]["code"], -32602);
    assert!(
        bad["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("not found: nope"),
        "{bad}"
    );

    // The items.* alias, with Better CSL JSON.
    let csl = rpc(
        &db,
        &fs,
        &mut host,
        "items.export",
        json!([[A], "Better CSL JSON"]),
    );
    let parsed: Value =
        serde_json::from_str(csl["result"].as_str().expect("CSL JSON text")).expect("valid JSON");
    assert_eq!(parsed[0]["id"], A);
}

#[test]
fn rpc_item_attachments_notes_and_collections() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    assert_eq!(
        rpc(&db, &fs, &mut host, "item.attachments", json!([A]))["result"],
        json!([{ "open": "zotero://open-pdf/library/items/ATT00001", "path": "C:/x/p.pdf" }])
    );
    assert_eq!(
        rpc(&db, &fs, &mut host, "item.notes", json!([[A]]))["result"][A],
        json!(["<p>my note</p>"])
    );
    assert_eq!(
        rpc(&db, &fs, &mut host, "item.collections", json!([[A]]))["result"][A][0]["name"],
        "Thesis"
    );

    // Unknown citation keys are an error (-32602), not an empty answer.
    let missing = rpc(
        &db,
        &fs,
        &mut host,
        "item.attachments",
        json!(["nosuchkey"]),
    );
    assert_eq!(missing["error"]["code"], -32602);
}

#[test]
fn rpc_item_regenerate_key_answers_null_for_unknown_keys_and_makes_a_fresh_key_for_known_ones() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let unknown = rpc(
        &db,
        &fs,
        &mut host,
        "item.regenerate_key",
        json!([[A, "unknownkey"]]),
    );
    let result = unknown["result"].as_object().expect("an object");
    assert!(result.get("unknownkey").is_some_and(Value::is_null));
    assert_eq!(
        result.get(A).and_then(Value::as_str),
        Some(A),
        "the key is made again from the same fields"
    );

    set_setting(&db, "citekeyFormat", json!("auth.lower + year"));
    let again = rpc(&db, &fs, &mut host, "item.regenerate_key", json!([[A]]));
    assert_eq!(again["result"][A], "smith2020");
    assert_eq!(key_of(&db, "AAAAAAA1").as_deref(), Some("smith2020"));
}

#[test]
fn rpc_errors_unknown_method_invalid_request_parse_error_batches_and_unknown_library() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    assert_eq!(
        rpc(&db, &fs, &mut host, "no.such", json!([]))["error"]["code"],
        -32601
    );

    let invalid = body_json(&call(
        &db,
        &fs,
        &mut host,
        "POST",
        "/better-bibtex/json-rpc",
        Some(br#"{"method":"x"}"#),
    ));
    assert_eq!(invalid["error"]["code"], -32600);

    let parse = body_json(&call(
        &db,
        &fs,
        &mut host,
        "POST",
        "/better-bibtex/json-rpc",
        Some(b"{not json"),
    ));
    assert_eq!(parse["error"]["code"], -32700);

    let batch = body_json(&call(
        &db,
        &fs,
        &mut host,
        "POST",
        "/better-bibtex/json-rpc",
        Some(
            br#"[{"jsonrpc":"2.0","method":"api.ready","id":1},{"jsonrpc":"2.0","method":"user.groups","id":2}]"#,
        ),
    ));
    let ids: Vec<i64> = batch
        .as_array()
        .expect("a batch answers with an array")
        .iter()
        .map(|b| b["id"].as_i64().expect("id echoed"))
        .collect();
    assert_eq!(ids, vec![1, 2]);

    let lib = rpc(
        &db,
        &fs,
        &mut host,
        "item.search",
        json!(["x", "Some Group"]),
    );
    assert!(
        lib["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("could not find library"),
        "{lib}"
    );
}

#[test]
fn rpc_get_with_the_request_in_the_query_string() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let q =
        percent_encode(&json!({ "jsonrpc": "2.0", "method": "api.ready", "id": 3 }).to_string());
    let r = body_json(&get(
        &db,
        &fs,
        &mut host,
        &format!("/better-bibtex/json-rpc?{q}"),
    ));
    assert_eq!(r["id"], 3);
    assert!(!r["result"]["betterbibtex"].is_null());

    // A method that changes data is refused on GET.
    let q = percent_encode(
        &json!({ "jsonrpc": "2.0", "method": "item.regenerate_key", "params": [[A]], "id": 4 })
            .to_string(),
    );
    let refused = body_json(&get(
        &db,
        &fs,
        &mut host,
        &format!("/better-bibtex/json-rpc?{q}"),
    ));
    assert_eq!(refused["error"]["code"], -32600);
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("POST"),
        "{refused}"
    );
}

// ---------------------------------------------------------------- pull exports

#[test]
fn pull_export_of_the_library_in_every_format_and_an_unknown_extension() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let r = get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/export/library?/0/library.biblatex",
    );
    assert_eq!(r.status, 200);
    let t = text(&r);
    assert!(t.contains(&article(A)));
    assert!(t.contains(&book("brown-anatomy")));

    let bibtex = text(&get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/library?/1/library.bibtex",
    ));
    assert!(bibtex.contains(&book("brown-anatomy")));

    let json_items: Value = serde_json::from_str(&text(&get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/export/library?/0/library.json",
    )))
    .expect("Better CSL JSON");
    assert_eq!(json_items.as_array().map(Vec::len), Some(2));

    let yaml = text(&get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/export/library?/0/library.yaml",
    ));
    assert!(yaml.starts_with("---\nreferences:"), "{yaml}");

    assert_eq!(
        get(
            &db,
            &fs,
            &mut host,
            "/better-bibtex/export/library?/0/library.nonsense"
        )
        .status,
        404
    );
}

#[test]
fn pull_export_of_a_collection_by_key_and_by_path() {
    let (db, thesis) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let by_key = text(&get(
        &db,
        &fs,
        &mut host,
        &format!("/better-bibtex/export/collection?/0/{thesis}.biblatex"),
    ));
    assert!(by_key.contains(&article(A)));
    assert!(!by_key.contains("brown-anatomy"));

    let by_path = text(&get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/collection?/1/My%20Library/Thesis.bibtex",
    ));
    assert!(by_path.contains(&article(A)), "{by_path}");
    assert!(!by_path.contains("brown-anatomy"));

    assert_eq!(
        get(
            &db,
            &fs,
            &mut host,
            "/better-bibtex/export/collection?/0/NoSuchColl.bib"
        )
        .status,
        404
    );
}

#[test]
fn pull_export_of_items_by_citation_key_as_text_and_as_pandoc_filter_data() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let plain = text(&get(
        &db,
        &fs,
        &mut host,
        &format!("/better-bibtex/export/item?libraryID=1&citationKeys={A}&translator=biblatex"),
    ));
    assert!(plain.contains(&article(A)), "{plain}");
    assert!(!plain.contains("brown-anatomy"));

    let filter: Value = serde_json::from_str(&text(&get(
        &db,
        &fs,
        &mut host,
        &format!("/better-bibtex/export/item?libraryID=1&citationKeys={A},missing&translator=json&pandocFilterData=true"),
    )))
    .expect("pandoc filter data is JSON");
    assert_eq!(filter["errors"]["missing"], "not found");
    assert_eq!(filter["items"][A]["title"], "Deep learning for radiology");
    assert_eq!(filter["zotero"][A]["itemID"], "AAAAAAA1");
}

#[test]
fn pull_export_of_the_selection_and_the_download_url_form() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host {
        selected: vec!["BBBBBBB2".to_owned()],
        picker: None,
    };

    let selected = text(&get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/export/selected?biblatex",
    ));
    assert!(selected.contains(&book("brown-anatomy")), "{selected}");
    assert!(!selected.contains("@article"));

    let download = get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/export?/library;id:1/My%20Library.bibtex",
    );
    assert_eq!(download.status, 200);
    let disposition = download
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    assert!(disposition.contains("My Library.bibtex"), "{disposition}");
    assert!(text(&download).contains("@article{"));

    // Nothing selected: a clear 404, not an empty file.
    let mut nothing = Host::plain();
    assert_eq!(
        get(
            &db,
            &fs,
            &mut nothing,
            "/better-bibtex/export/selected?biblatex"
        )
        .status,
        404
    );
}

#[test]
fn pull_export_with_export_notes_writes_the_child_notes() {
    let (db, _) = http_fixture();
    let fs = MemFs::new();
    let mut host = Host::plain();

    let with_notes = text(&get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/export/library?/0/library.biblatex&exportNotes=true",
    ));
    assert!(with_notes.contains("note = {my note}"), "{with_notes}");

    let without = text(&get(
        &db,
        &fs,
        &mut host,
        "/better-bibtex/export/library?/0/library.biblatex",
    ));
    assert!(!without.contains("my note"), "{without}");
}

// ---------------------------------------------------------------- rpc-methods.test.ts

fn handle(db: &dyn zn_base::traits::SqlBackend, method: &str, params: Value) -> Value {
    let fs = MemFs::new();
    let mut host = Host::plain();
    let body = json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": 1 });
    handle_rpc(db, &fs, &mut host, &body, false)
}

#[test]
fn inherited_object_names_are_method_not_found_with_a_list_and_with_named_params() {
    let db = mem();
    for name in [
        "constructor",
        "toString",
        "valueOf",
        "hasOwnProperty",
        "__proto__",
        "isPrototypeOf",
    ] {
        for params in [json!([]), json!({ "a": 1 })] {
            let r = handle(&db, name, params.clone());
            assert!(r.get("result").is_none(), "{name} with {params}: {r}");
            assert_eq!(r["error"]["code"], -32601, "{name} with {params}");
        }
    }
}

#[test]
fn a_real_method_still_answers_and_so_does_its_items_alias_with_named_params() {
    let db = mem();
    assert!(handle(&db, "api.ready", json!([])).get("error").is_none());

    let r = handle(&db, "items.search", json!({ "terms": "x" }));
    assert!(r.get("error").is_none(), "{r}");
    assert!(r["result"].is_array());
}

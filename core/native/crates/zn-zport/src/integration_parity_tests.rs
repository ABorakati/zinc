// Ported from core/test/zport/integration.test.ts (the Word add-in flows). Included at the end of the
// `tests` module of integration.rs, so it shares that module's imports and private helpers.
//
// The TypeScript test drives the endpoints over real HTTP with a scripted client that behaves like the
// Word add-in. Here the same scripted client (`PWord`) drives the `IntegrationState` state machine
// directly, and `handle_integration_request` for the HTTP-only parts (dialog queue, status codes).

use std::collections::VecDeque;
use zn_base::traits::SqlValue;

// ---------------------------------------------------------------------------------------------
// Fixture: three library items, a formatter that honours the bibliography edits, a scripted UI and
// the in-memory Word document.
// ---------------------------------------------------------------------------------------------

fn parity_db() -> RusqliteBackend {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for (key, item_type, title) in [
        ("AAAAAAA1", "journalArticle", "Deep learning for radiology"),
        ("BBBBBBB2", "book", "Surgical anatomy"),
        ("DDDDDDD4", "book", "Zebra genetics"),
    ] {
        create_item(
            &db,
            json!({ "itemType": item_type, "title": title })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some(key.into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    db
}

fn parity_set_title(db: &RusqliteBackend, key: &str, title: &str) {
    db.execute(
        "UPDATE items SET data = json_set(data, '$.title', ?) WHERE key = ?",
        &[
            SqlValue::Text(title.to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )
    .unwrap();
}

/// Numbered citations (vancouver) or a fixed author-date text (apa); the bibliography lists the cited works
/// in citation order, then the uncited ones, flags omitted entries and swaps in custom texts.
struct PFormatter;
impl IntegrationFormatter for PFormatter {
    fn quick_copy_settings(&self, _db: &dyn SqlBackend) -> (String, String) {
        ("vancouver".to_owned(), "en-US".to_owned())
    }
    fn resolve_style(&self, style_id: &str) -> CoreResult<StyleInfo> {
        Ok(StyleInfo {
            xml: "<style class=\"in-text\"><bibliography/></style>".to_owned(),
            default_locale: Some("en-US".to_owned()),
            xclass: "in-text".to_owned(),
            title: style_id.to_owned(),
            has_bibliography: true,
        })
    }
    fn format_document(
        &self,
        _doc_id: &str,
        style_id: &str,
        _locale: &str,
        citations: &[DocCitationInput],
        csl_by_id: &BTreeMap<String, Map<String, Value>>,
        uncited: &[String],
        omitted: &[String],
        custom: &BTreeMap<String, Vec<Run>>,
    ) -> CoreResult<FormatDocumentOutput> {
        let mut order: Vec<String> = Vec::new();
        let mut map = BTreeMap::new();
        for c in citations {
            let mut nums = Vec::new();
            for it in &c.items {
                let pos = match order.iter().position(|x| x == &it.id) {
                    Some(p) => p + 1,
                    None => {
                        order.push(it.id.clone());
                        order.len()
                    }
                };
                nums.push(pos.to_string());
            }
            let text = if style_id == "apa" {
                "(Smith & Jones, 2020)".to_owned()
            } else {
                format!("({})", nums.join(","))
            };
            map.insert(
                c.citation_id.clone(),
                vec![Run {
                    t: text,
                    ..Default::default()
                }],
            );
        }
        for id in uncited {
            if !order.contains(id) {
                order.push(id.clone());
            }
        }
        let all = order
            .into_iter()
            .map(|id| {
                let title = csl_by_id
                    .get(&id)
                    .and_then(|c| c.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let default_runs = vec![Run {
                    t: title,
                    ..Default::default()
                }];
                let custom_runs = custom.get(&id);
                FormattedBibEntry {
                    ids: vec![id.clone()],
                    runs: custom_runs
                        .cloned()
                        .unwrap_or_else(|| default_runs.clone()),
                    default_runs,
                    omitted: omitted.contains(&id),
                    custom: custom_runs.is_some(),
                }
            })
            .collect();
        Ok(FormatDocumentOutput {
            citations: map,
            bibliography: Some(FormattedBibliography {
                all,
                hanging: false,
                second_field_align: false,
                entry_spacing: 1.0,
            }),
        })
    }
    fn format_single(
        &self,
        _style_id: &str,
        _locale: &str,
        _citation: &DocCitationInput,
        _csl_by_id: &BTreeMap<String, Map<String, Value>>,
    ) -> CoreResult<Vec<Run>> {
        Ok(vec![Run {
            t: "(1)".to_owned(),
            ..Default::default()
        }])
    }
}

/// The answers of the dialogs, in order; an empty queue answers "cancelled" like the TypeScript script.
#[derive(Default)]
struct PUi {
    doc_prefs: VecDeque<Option<DocPrefsChoice>>,
    citation: VecDeque<Option<CitationChoice>>,
    bibliography: VecDeque<Option<BibliographyChoice>>,
    last_bibliography_request: Option<BibliographyDialog>,
}
impl IntegrationUi for PUi {
    fn citation(&mut self, _req: &CitationDialog) -> Option<CitationChoice> {
        self.citation.pop_front().flatten()
    }
    fn bibliography(&mut self, req: &BibliographyDialog) -> Option<BibliographyChoice> {
        self.last_bibliography_request = Some(req.clone());
        self.bibliography.pop_front().flatten()
    }
    fn doc_prefs(&mut self, _req: &DocPrefsDialog) -> Option<DocPrefsChoice> {
        self.doc_prefs.pop_front().flatten()
    }
}

fn parity_prefs_choice(style: &str, field_type: &str) -> Option<DocPrefsChoice> {
    Some(DocPrefsChoice {
        style: style.to_owned(),
        field_type: Some(field_type.to_owned()),
        ..Default::default()
    })
}

fn parity_item(key: &str) -> CitationChoiceItem {
    CitationChoiceItem {
        key: Some(key.to_owned()),
        ..Default::default()
    }
}

fn parity_item_at(key: &str, locator: &str) -> CitationChoiceItem {
    CitationChoiceItem {
        key: Some(key.to_owned()),
        locator: Some(locator.to_owned()),
        label: Some("page".to_owned()),
        ..Default::default()
    }
}

fn parity_choice(items: Vec<CitationChoiceItem>) -> Option<CitationChoice> {
    Some(CitationChoice {
        items,
        ..Default::default()
    })
}

/// The text a word processor shows for the HTML the integration sends (Field.setText in the TypeScript fake).
fn parity_plain(html: &str) -> String {
    let s = html.replace("<br>", "\r").replace("</div>", "\r");
    let mut out = String::new();
    let mut in_tag = false;
    for ch in s.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    let mut out = out.replace("&amp;", "&");
    if out.ends_with('\r') {
        out.pop();
    }
    out
}

/// An in-memory Word document plus the client side of the add-in protocol.
struct PWord {
    fields: Vec<WireField>,
    doc_data: String,
    cursor: Option<String>,
    n: usize,
    alerts: Vec<String>,
    alert_answer: i64,
    bib_style_calls: usize,
    removed: Vec<String>,
    /// when set, getFields answers only for this field type, and Document.convert switches it
    doc_field_type: Option<String>,
    converted: Vec<(Vec<String>, String)>,
    log: Vec<String>,
}

impl PWord {
    fn new() -> Self {
        Self {
            fields: Vec::new(),
            doc_data: String::new(),
            cursor: None,
            n: 0,
            alerts: Vec::new(),
            alert_answer: 1,
            bib_style_calls: 0,
            removed: Vec::new(),
            doc_field_type: None,
            converted: Vec::new(),
            log: Vec::new(),
        }
    }

    fn handle(&mut self, cmd: &str, args: &[Value]) -> Value {
        self.log.push(cmd.to_owned());
        match cmd {
            "Application.getActiveDocument" => json!({
                "documentID": "doc1",
                "outputFormat": "html",
                "supportedNotes": ["footnotes", "endnotes"],
                "supportsImportExport": true,
                "supportsTextInsertion": true,
                "supportsCitationMerging": true,
                "processorName": "Test Word"
            }),
            "Document.getDocumentData" => Value::String(self.doc_data.clone()),
            "Document.setDocumentData" => {
                self.doc_data = args[1].as_str().unwrap_or("").to_owned();
                Value::Null
            }
            "Document.canInsertField" => Value::Bool(true),
            "Document.cursorInField" => self
                .cursor
                .as_ref()
                .and_then(|c| self.fields.iter().find(|f| &f.id == c))
                .map(|f| serde_json::to_value(f).unwrap())
                .unwrap_or(Value::Null),
            "Document.insertField" => {
                self.n += 1;
                let f = WireField {
                    id: format!("f{}", self.n),
                    code: "TEMP".to_owned(),
                    text: "{Updating}".to_owned(),
                    note_index: None,
                    note_type: Some(args.get(2).and_then(Value::as_i64).unwrap_or(0)),
                    adjacent: Some(Value::Bool(false)),
                };
                self.cursor = Some(f.id.clone());
                self.fields.push(f.clone());
                serde_json::to_value(f).unwrap()
            }
            "Document.getFields" => {
                // a document that has one field type (Word: fields or bookmarks) returns nothing for the other
                if let Some(ft) = &self.doc_field_type
                    && args.get(1).and_then(Value::as_str) != Some(ft.as_str())
                {
                    return json!([]);
                }
                serde_json::to_value(&self.fields).unwrap()
            }
            "Document.setBibliographyStyle" => {
                self.bib_style_calls += 1;
                Value::Null
            }
            "Document.displayAlert" => {
                self.alerts.push(args[1].as_str().unwrap_or("").to_owned());
                Value::from(self.alert_answer)
            }
            "Document.convert" => {
                let ids: Vec<String> = args[1]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                let field_type = args[2].as_str().unwrap_or("").to_owned();
                if self.doc_field_type.is_some() {
                    self.doc_field_type = Some(field_type.clone());
                }
                self.converted.push((ids, field_type));
                Value::Null
            }
            "Field.setCode" => {
                let id = args[1].as_str().unwrap();
                let code = args[2].as_str().unwrap().to_owned();
                self.fields.iter_mut().find(|f| f.id == id).unwrap().code = code;
                Value::Null
            }
            "Field.setText" => {
                let id = args[1].as_str().unwrap();
                let text = parity_plain(args[2].as_str().unwrap());
                self.fields.iter_mut().find(|f| f.id == id).unwrap().text = text;
                Value::Null
            }
            "Field.delete" => {
                let id = args[1].as_str().unwrap();
                self.fields.retain(|f| f.id != id);
                if self.cursor.as_deref() == Some(id) {
                    self.cursor = None;
                }
                Value::Null
            }
            "Field.removeCode" => {
                let id = args[1].as_str().unwrap();
                if let Some(f) = self.fields.iter().find(|f| f.id == id) {
                    self.removed.push(f.text.clone());
                }
                self.fields.retain(|f| f.id != id);
                Value::Null
            }
            "Field.select" | "Document.activate" | "Document.cleanup" => Value::Null,
            other => panic!("fake word: unhandled {other}"),
        }
    }

    /// Run one integration command like a ribbon button does, answering every request until Document.complete.
    fn run(
        &mut self,
        state: &mut IntegrationState,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: &mut dyn IntegrationUi,
        command: &str,
    ) {
        let mut cmd = state.exec_command(command, 1000).unwrap();
        loop {
            if cmd.command == "Document.complete" {
                break;
            }
            let ans = self.handle(&cmd.command, &cmd.arguments);
            match state.respond(db, fmt, Some(&mut *ui), ans, 1000).unwrap() {
                StepOutput::ClientCommand(next) => cmd = next,
                StepOutput::WaitingForDialog(_) | StepOutput::Completed => {
                    panic!("{command}: unexpected dialog wait")
                }
            }
        }
    }

    /// Like `run` without a UI object: stops at the first dialog the command queues for a UI client.
    fn run_until_dialog(
        &mut self,
        state: &mut IntegrationState,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        command: &str,
        now_ms: i64,
    ) -> PendingDialogInfo {
        let mut cmd = state.exec_command(command, now_ms).unwrap();
        loop {
            assert_ne!(
                cmd.command, "Document.complete",
                "{command} finished without a dialog"
            );
            let ans = self.handle(&cmd.command, &cmd.arguments);
            match state.respond(db, fmt, None, ans, now_ms).unwrap() {
                StepOutput::ClientCommand(next) => cmd = next,
                StepOutput::WaitingForDialog(d) => return d,
                StepOutput::Completed => panic!("{command} completed without a dialog"),
            }
        }
    }
}

struct PEnv {
    db: RusqliteBackend,
    state: IntegrationState,
    fmt: PFormatter,
    word: PWord,
    ui: PUi,
}

impl PEnv {
    fn new() -> Self {
        Self {
            db: parity_db(),
            state: IntegrationState::new(),
            fmt: PFormatter,
            word: PWord::new(),
            ui: PUi::default(),
        }
    }

    fn run(&mut self, command: &str) {
        self.word
            .run(&mut self.state, &self.db, &self.fmt, &mut self.ui, command);
    }

    /// The citation stored in field `i`.
    fn cite(&self, i: usize) -> CitationData {
        match parse_field_code(&format!("{FIELD_PREFIX}{}", self.word.fields[i].code)) {
            Some(ParsedFieldCode::Item(d)) => d,
            other => panic!("not a citation: {other:?}"),
        }
    }

    fn texts(&self) -> Vec<String> {
        self.word.fields.iter().map(|f| f.text.clone()).collect()
    }

    fn prefs(&self) -> DocPrefs {
        parse_prefs_xml(Some(&self.word.doc_data)).expect("document data holds preferences")
    }
}

/// The item key at the end of a cited work's first URI.
fn parity_key_of(ci: &CitationItem) -> String {
    ci.uris[0].rsplit('/').next().unwrap().to_owned()
}

// ---------------------------------------------------------------------------------------------
// "execCommand / respond"
// ---------------------------------------------------------------------------------------------

#[test]
fn parity_new_document_asks_for_preferences_then_inserts_and_formats_a_citation() {
    let mut e = PEnv::new();
    e.ui.doc_prefs.push_back(Some(DocPrefsChoice {
        style: "vancouver".into(),
        locale: Some("en-US".into()),
        note_type: Some(1),
        field_type: Some("Field".into()),
        ..Default::default()
    }));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item_at("AAAAAAA1", "12")]));
    e.run("addEditCitation");

    assert_eq!(e.word.fields.len(), 1);
    assert!(e.word.fields[0].code.starts_with("ITEM CSL_CITATION {"));
    assert_eq!(e.word.fields[0].text, "(1)");
    let c = e.cite(0);
    let uri = &c.citation_items[0].uris[0];
    let rest = uri
        .strip_prefix("http://zotero.org/users/local/")
        .unwrap_or_else(|| panic!("unexpected uri {uri}"));
    let (library, tail) = rest.split_once('/').unwrap();
    assert!(!library.is_empty());
    assert_eq!(tail, "items/AAAAAAA1");
    assert_eq!(c.citation_items[0].locator.as_deref(), Some("12"));
    assert_eq!(
        c.citation_items[0]
            .item_data
            .as_ref()
            .and_then(|d| d.get("title"))
            .and_then(Value::as_str),
        Some("Deep learning for radiology")
    );
    assert_eq!(c.properties.plain_citation.as_deref(), Some("(1)"));
    let prefs = e.prefs();
    assert_eq!(prefs.style_id, "http://www.zotero.org/styles/vancouver");
    assert_eq!(prefs.field_type, "Field");
    assert!(!prefs.has_bibliography);
    // the exact request sequence is Zotero's: document first, data, then field work
    assert_eq!(e.word.log[0], "Application.getActiveDocument");
    assert_eq!(e.word.log[1], "Document.getDocumentData");
}

#[test]
fn parity_second_citation_bibliography_then_refresh_after_a_library_edit() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("BBBBBBB2")]));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("AAAAAAA1")]));
    e.run("addEditCitation");
    e.word.cursor = None;
    e.run("addEditCitation");
    assert_eq!(e.texts(), vec!["(1)", "(2)"]);

    e.word.cursor = None;
    e.run("addEditBibliography");
    assert_eq!(e.word.fields.len(), 3);
    let bib = &e.word.fields[2];
    // Zotero's three lists, and Zinc's fingerprint of what it wrote (to notice a list edited by hand)
    assert!(
        bib.code.starts_with("BIBL {\"uncited\":[],\"omitted\":[],\"custom\":[],\"zincText\":\""),
        "{}",
        bib.code
    );
    assert!(bib.code.ends_with("\"} CSL_BIBLIOGRAPHY"), "{}", bib.code);
    assert!(bib.text.contains("Surgical anatomy"));
    assert!(bib.text.contains("Deep learning for radiology"));
    assert!(bib.text.find("Surgical").unwrap() < bib.text.find("Deep learning").unwrap());
    assert_eq!(e.word.bib_style_calls, 1);
    assert!(e.prefs().has_bibliography);

    parity_set_title(&e.db, "AAAAAAA1", "Deep learning for radiology, revised");
    e.run("refresh");
    assert!(e.word.fields[2].text.contains("revised"));
    assert_eq!(
        e.cite(1).citation_items[0]
            .item_data
            .as_ref()
            .and_then(|d| d.get("title"))
            .and_then(Value::as_str),
        Some("Deep learning for radiology, revised")
    );
}

#[test]
fn parity_refresh_merges_adjacent_citations_into_the_field_after_them() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("AAAAAAA1")]));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("BBBBBBB2")]));
    e.run("addEditCitation");
    e.word.cursor = None;
    e.run("addEditCitation");
    e.word.fields[0].adjacent = Some(Value::Bool(true));
    e.run("refresh");
    assert_eq!(e.word.fields.len(), 1);
    let c = e.cite(0);
    let keys: Vec<String> = c.citation_items.iter().map(parity_key_of).collect();
    assert_eq!(keys, vec!["BBBBBBB2", "AAAAAAA1"]);
    assert_eq!(e.word.fields[0].text, "(1,2)");
}

#[test]
fn parity_merging_adjacent_citations_of_one_work_keeps_each_locator_and_drops_only_exact_repeats() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    for loc in ["5", "9", "5"] {
        e.ui.citation
            .push_back(parity_choice(vec![parity_item_at("AAAAAAA1", loc)]));
    }
    for _ in 0..3 {
        e.word.cursor = None;
        e.run("addEditCitation");
    }
    e.word.fields[0].adjacent = Some(Value::Bool(true));
    e.word.fields[1].adjacent = Some(Value::Bool(true));
    e.run("refresh");
    assert_eq!(e.word.fields.len(), 1);
    let c = e.cite(0);
    // the field after the run first, then the run in document order; the second page-5 cite is an exact repeat
    let locators: Vec<Option<&str>> = c
        .citation_items
        .iter()
        .map(|i| i.locator.as_deref())
        .collect();
    assert_eq!(locators, vec![Some("5"), Some("9")]);
}

fn parity_cite_data(id: &str, items: &[(&str, Option<&str>)]) -> CitationData {
    let items: Vec<Value> = items
        .iter()
        .map(|(key, locator)| {
            let mut o = json!({
                "id": 1,
                "uris": [format!("http://zotero.org/users/local/znlocal0/items/{key}")]
            });
            if let Some(l) = locator {
                o["locator"] = json!(l);
                o["label"] = json!("page");
            }
            o
        })
        .collect();
    serde_json::from_value(json!({
        "citationID": id,
        "properties": { "noteIndex": 0 },
        "citationItems": items
    }))
    .unwrap()
}

#[test]
fn parity_merge_citation_data_keeps_locators_and_drops_exact_repeats() {
    let first = parity_cite_data("first", &[("AAAAAAA1", Some("5"))]);
    let same_page = parity_cite_data("x", &[("AAAAAAA1", Some("5"))]);
    let other_page = parity_cite_data("y", &[("AAAAAAA1", Some("9"))]);
    let other_work = parity_cite_data("z", &[("BBBBBBB2", Some("5"))]);

    let merged = merge_citation_data(&first, &[&same_page, &other_page, &other_work]);
    assert_eq!(merged.citation_id, "first");
    let got: Vec<(String, Option<String>)> = merged
        .citation_items
        .iter()
        .map(|i| (parity_key_of(i), i.locator.clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("AAAAAAA1".to_owned(), Some("5".to_owned())),
            ("AAAAAAA1".to_owned(), Some("9".to_owned())),
            ("BBBBBBB2".to_owned(), Some("5".to_owned())),
        ]
    );

    // the first citation's items stay first, the others follow in the order given
    let b = parity_cite_data("b", &[("BBBBBBB2", None)]);
    let a = parity_cite_data("a", &[("AAAAAAA1", None)]);
    let order: Vec<String> = merge_citation_data(&b, &[&a])
        .citation_items
        .iter()
        .map(parity_key_of)
        .collect();
    assert_eq!(order, vec!["BBBBBBB2", "AAAAAAA1"]);
}

#[test]
fn parity_editing_a_citation_keeps_its_id_and_cancelling_an_insert_removes_the_placeholder() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("AAAAAAA1")]));
    e.run("addEditCitation");
    let id1 = e.cite(0).citation_id;

    e.ui.citation.push_back(parity_choice(vec![
        CitationChoiceItem {
            key: Some("AAAAAAA1".into()),
            prefix: Some("see".into()),
            suffix: Some("for more".into()),
            ..Default::default()
        },
        parity_item("BBBBBBB2"),
    ]));
    e.run("addEditCitation"); // the cursor is still in the field
    assert_eq!(e.word.fields.len(), 1);
    let c = e.cite(0);
    assert_eq!(c.citation_id, id1);
    assert_eq!(c.citation_items.len(), 2);
    assert_eq!(c.citation_items[0].prefix.as_deref(), Some("see"));
    assert_eq!(c.citation_items[0].suffix.as_deref(), Some("for more"));

    e.word.cursor = None;
    e.ui.citation.push_back(None);
    e.run("addEditCitation");
    assert_eq!(e.word.fields.len(), 1);
}

#[test]
fn parity_bibliography_editor_exclude_custom_text_and_uncited_item() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.ui.citation.push_back(parity_choice(vec![
        parity_item("AAAAAAA1"),
        parity_item("BBBBBBB2"),
    ]));
    e.run("addEditCitation");
    e.word.cursor = None;
    e.run("addEditBibliography");

    let mut custom = BTreeMap::new();
    custom.insert("AAAAAAA1".to_owned(), "My <i>own</i> entry".to_owned());
    e.ui.bibliography.push_back(Some(BibliographyChoice {
        omitted: vec!["BBBBBBB2".into()],
        uncited: vec!["DDDDDDD4".into()],
        custom,
    }));
    e.word.cursor = None;
    e.run("addEditBibliography");

    let req = e
        .ui
        .last_bibliography_request
        .clone()
        .expect("the bibliography editor was opened");
    assert_eq!(req.entries.len(), 2);
    assert_eq!(req.entries[0].id, "AAAAAAA1");
    assert_eq!(req.entries[0].key.as_deref(), Some("AAAAAAA1"));
    assert_eq!(req.entries[0].text, "Deep learning for radiology");
    assert!(req.entries.iter().all(|x| x.cited && !x.uncited && !x.omitted && !x.custom));

    let bib = &e.word.fields[1];
    match parse_field_code(&format!("{FIELD_PREFIX}{}", bib.code)) {
        Some(ParsedFieldCode::Bibl(d)) => {
            assert_eq!(d.omitted.len(), 1);
            assert_eq!(d.uncited.len(), 1);
            assert_eq!(d.custom.len(), 1);
        }
        other => panic!("not a bibliography: {other:?}"),
    }
    assert!(!bib.text.contains("Surgical anatomy"));
    assert!(bib.text.contains("My own entry"));
    assert!(bib.text.contains("Zebra genetics"));

    // a plain refresh keeps the edits
    e.run("refresh");
    assert!(e.word.fields[1].text.contains("My own entry"));
    assert!(!e.word.fields[1].text.contains("Surgical anatomy"));
}

#[test]
fn parity_a_hand_edited_citation_is_frozen_when_the_user_chooses_to_keep_it() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("AAAAAAA1")]));
    e.run("addEditCitation");
    e.word.fields[0].text = "(my own text)".to_owned();
    e.word.alert_answer = 1; // yes, keep
    e.run("refresh");
    assert!(e.word.alerts.iter().any(|a| a.contains("edited")));
    assert_eq!(e.word.fields[0].text, "(my own text)");
    assert_eq!(e.cite(0).properties.dont_update, Some(true));
}

#[test]
fn parity_is_hand_edited_compares_the_stored_plain_text_with_the_field_text() {
    let props = CitationProperties {
        plain_citation: Some("(1)".to_owned()),
        ..Default::default()
    };
    assert!(!is_hand_edited(&props, "(1)"));
    assert!(is_hand_edited(&props, "(my own text)"));
    // Word reports paragraph ends as \r: line endings do not count as an edit
    let two_lines = CitationProperties {
        plain_citation: Some("a\nb".to_owned()),
        ..Default::default()
    };
    assert!(!is_hand_edited(&two_lines, "a\rb"));
    // a citation that was never formatted has nothing to compare with
    assert!(!is_hand_edited(&CitationProperties::default(), "anything"));
}

#[test]
fn parity_unlink_citations_removes_every_code_after_confirmation() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("AAAAAAA1")]));
    e.run("addEditCitation");
    e.word.alert_answer = 0; // cancel
    e.run("removeCodes");
    assert_eq!(e.word.fields.len(), 1);
    e.word.alert_answer = 1;
    e.run("removeCodes");
    assert_eq!(e.word.fields.len(), 0);
    assert_eq!(e.word.removed, vec!["(1)"]);
}

#[test]
fn parity_changing_document_preferences_reformats_with_the_new_style() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("AAAAAAA1")]));
    e.run("addEditCitation");
    e.ui.doc_prefs.push_back(Some(DocPrefsChoice {
        style: "apa".into(),
        locale: Some("en-US".into()),
        field_type: Some("Field".into()),
        ..Default::default()
    }));
    e.run("setDocPrefs");
    assert_eq!(e.word.fields[0].text, "(Smith & Jones, 2020)");
    assert_eq!(e.prefs().style_id, "http://www.zotero.org/styles/apa");
}

#[test]
fn parity_changing_the_field_type_converts_the_fields_found_by_their_old_type() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("AAAAAAA1")]));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("BBBBBBB2")]));
    e.run("addEditCitation");
    e.word.cursor = None;
    e.run("addEditCitation");
    e.word.doc_field_type = Some("Field".to_owned());
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Bookmark"));
    e.run("setDocPrefs");
    assert_eq!(e.word.converted.len(), 1);
    assert_eq!(e.word.converted[0].1, "Bookmark");
    let ids: Vec<String> = e.word.fields.iter().map(|f| f.id.clone()).collect();
    assert_eq!(e.word.converted[0].0, ids);
    assert_eq!(e.prefs().field_type, "Bookmark");
    assert_eq!(e.texts(), vec!["(1)", "(2)"]);
}

#[test]
fn parity_automatic_updates_off_formats_only_the_inserted_citation() {
    let mut e = PEnv::new();
    e.ui.doc_prefs.push_back(Some(DocPrefsChoice {
        style: "vancouver".into(),
        field_type: Some("Field".into()),
        delay_citation_updates: Some(true),
        ..Default::default()
    }));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("BBBBBBB2")]));
    e.ui.citation
        .push_back(parity_choice(vec![parity_item("AAAAAAA1")]));
    e.run("addEditCitation");
    e.word.cursor = None;
    e.run("addEditCitation");
    assert!(e.prefs().delay_citation_updates);
    assert_eq!(e.texts(), vec!["(1)", "(1)"]); // not renumbered until Refresh
    e.run("refresh");
    assert_eq!(e.texts(), vec!["(1)", "(2)"]);
}

#[test]
fn parity_commands_that_need_fields_alert_on_an_empty_document_and_unknown_commands_alert() {
    let mut e = PEnv::new();
    e.ui.doc_prefs
        .push_back(parity_prefs_choice("vancouver", "Field"));
    e.run("refresh");
    assert!(e.word.alerts.last().unwrap().contains("must first insert"));
    e.run("noSuchCommand");
    assert!(e.word.alerts.last().unwrap().contains("not supported"));
}

// ---------------------------------------------------------------------------------------------
// "dialog queue over HTTP" (the routes are driven through handle_integration_request, no socket)
// ---------------------------------------------------------------------------------------------

fn parity_request(method: &str, path: &str, body: Option<Value>) -> ApiRequest {
    ApiRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body.map(|b| serde_json::to_vec(&b).unwrap()),
    }
}

fn parity_http(
    state: &mut IntegrationState,
    db: &dyn SqlBackend,
    fmt: &dyn IntegrationFormatter,
    req: ApiRequest,
    now_ms: i64,
) -> ApiResponse {
    handle_integration_request(state, db, fmt, None, &req, now_ms).expect("an integration route")
}

fn parity_json(res: &ApiResponse) -> Value {
    serde_json::from_slice(&res.body).unwrap_or(Value::Null)
}

enum PHttpRun {
    Complete,
    Waiting(String),
    Refused(u16),
}

/// The client loop over the HTTP routes: execCommand, then answer each request through respond.
fn parity_run_http(
    word: &mut PWord,
    state: &mut IntegrationState,
    db: &dyn SqlBackend,
    fmt: &dyn IntegrationFormatter,
    command: &str,
    now_ms: i64,
) -> PHttpRun {
    let mut res = parity_http(
        state,
        db,
        fmt,
        parity_request(
            "POST",
            "/connector/document/execCommand",
            Some(json!({ "command": command, "docId": "doc1" })),
        ),
        now_ms,
    );
    if res.status != 200 {
        return PHttpRun::Refused(res.status);
    }
    loop {
        assert!(
            matches!(res.status, 200 | 202),
            "unexpected status {}",
            res.status
        );
        let body = parity_json(&res);
        if res.status == 202 {
            return PHttpRun::Waiting(body["waitingForDialog"].as_str().unwrap().to_owned());
        }
        let name = body["command"].as_str().unwrap_or("").to_owned();
        if name == "Document.complete" {
            return PHttpRun::Complete;
        }
        let args: Vec<Value> = body["arguments"].as_array().cloned().unwrap_or_default();
        let answer = word.handle(&name, &args);
        res = parity_http(
            state,
            db,
            fmt,
            parity_request("POST", "/connector/document/respond", Some(answer)),
            now_ms,
        );
    }
}

#[test]
fn parity_a_ui_client_polls_and_answers_the_citation_dialog_and_without_a_poll_the_command_alerts() {
    let db = parity_db();
    let fmt = PFormatter;
    let mut state = IntegrationState::new();
    let mut word = PWord::new();

    // no UI client polls: new documents take the Quick Copy style, the citation dialog cannot be shown
    assert!(matches!(
        parity_run_http(&mut word, &mut state, &db, &fmt, "addEditCitation", 1000),
        PHttpRun::Complete
    ));
    assert!(word
        .alerts
        .last()
        .unwrap()
        .contains("not showing its citation dialog"));
    assert_eq!(word.fields.len(), 0);
    let prefs = parse_prefs_xml(Some(&word.doc_data)).expect("the chosen style is saved");
    assert!(prefs.style_id.contains("vancouver"));

    // a UI client appears: poll once (marks it present), start a command, find its dialog
    let polled = parity_http(
        &mut state,
        &db,
        &fmt,
        parity_request("GET", "/zotero-next/integration/dialogs", None),
        2000,
    );
    assert_eq!(polled.status, 200);
    assert!(parity_json(&polled)["pending"].as_array().unwrap().is_empty());
    let dialog_id = match parity_run_http(&mut word, &mut state, &db, &fmt, "addEditCitation", 2000)
    {
        PHttpRun::Waiting(id) => id,
        PHttpRun::Complete => panic!("the command finished without a dialog"),
        PHttpRun::Refused(s) => panic!("the command was refused with {s}"),
    };
    let listing = parity_json(&parity_http(
        &mut state,
        &db,
        &fmt,
        parity_request("GET", "/zotero-next/integration/dialogs", None),
        2001,
    ));
    let dlg = &listing["pending"][0];
    assert_eq!(dlg["id"].as_str(), Some(dialog_id.as_str()));
    assert_eq!(dlg["kind"].as_str(), Some("citation"));
    assert_eq!(dlg["payload"]["isNote"].as_bool(), Some(false));
    let secret = dlg["secret"].as_str().unwrap().to_owned();
    assert!(secret.len() > 16);

    // an answer without (or with a wrong) secret is refused and leaves the dialog open
    let answer_path = format!("/zotero-next/integration/dialogs/{dialog_id}");
    let result = json!({ "items": [{ "key": "AAAAAAA1" }] });
    for bad in [
        json!({ "result": result }),
        json!({ "secret": "nope", "result": result }),
    ] {
        let r = parity_http(
            &mut state,
            &db,
            &fmt,
            parity_request("POST", &answer_path, Some(bad)),
            2002,
        );
        assert_eq!(r.status, 403);
    }
    assert!(state.pending_dialog.is_some());

    let ok = parity_http(
        &mut state,
        &db,
        &fmt,
        parity_request(
            "POST",
            &answer_path,
            Some(json!({ "secret": secret, "result": { "items": [{ "key": "BBBBBBB2" }] } })),
        ),
        2003,
    );
    assert_eq!(ok.status, 200);
    // the dialog is gone: answering it again finds nothing
    let again = parity_http(
        &mut state,
        &db,
        &fmt,
        parity_request("POST", &answer_path, Some(json!({}))),
        2004,
    );
    assert_eq!(again.status, 404);
}

#[test]
fn parity_a_second_command_over_http_answers_503_while_one_is_running() {
    let db = parity_db();
    let fmt = PFormatter;
    let mut state = IntegrationState::new();
    let first = parity_http(
        &mut state,
        &db,
        &fmt,
        parity_request(
            "POST",
            "/connector/document/execCommand",
            Some(json!({ "command": "refresh", "docId": "doc1" })),
        ),
        1000,
    );
    assert_eq!(first.status, 200);
    let mut other = PWord::new();
    assert!(matches!(
        parity_run_http(&mut other, &mut state, &db, &fmt, "refresh", 1001),
        PHttpRun::Refused(503)
    ));
}

// ---------------------------------------------------------------------------------------------
// "abandoned transactions"
// ---------------------------------------------------------------------------------------------

#[test]
fn parity_a_client_that_never_answers_its_first_command_loses_the_transaction_after_the_deadline() {
    let db = parity_db();
    let fmt = PFormatter;
    let mut state = IntegrationState::new();
    state.options.client_answer_timeout_ms = 300;

    let first = state.exec_command("refresh", 0).unwrap();
    assert_eq!(first.command, "Application.getActiveDocument");
    // the page now sits on the lock without answering
    assert_eq!(state.exec_command("refresh", 100).unwrap_err().0, 503);
    assert_eq!(state.exec_command("refresh", 300).unwrap_err().0, 503);
    assert!(state.in_progress());

    // after the deadline the lock is released and the late answer of the abandoned page is refused
    state.tick_timeouts(700);
    assert!(!state.in_progress());
    match state.respond(&db, &fmt, None, Value::Null, 700) {
        Err((status, _)) => assert_eq!(status, 409),
        Ok(_) => panic!("an abandoned transaction must not answer"),
    }

    // a new command runs to its end (an empty document: the usual alert)
    let mut word = PWord::new();
    let mut ui = PUi::default();
    word.run(&mut state, &db, &fmt, &mut ui, "refresh");
    assert!(!state.in_progress());
    assert!(word.alerts.last().unwrap().contains("must first insert"));
}

#[test]
fn parity_an_unanswered_dialog_expires_and_frees_the_lock() {
    let db = parity_db();
    let fmt = PFormatter;
    let mut state = IntegrationState::new();
    state.options.dialog_timeout_ms = 500;
    let _ = state.poll_dialogs(1000); // a UI client is present: the new document asks its preferences there
    let mut word = PWord::new();
    let dlg = word.run_until_dialog(&mut state, &db, &fmt, "addEditCitation", 1000);
    assert_eq!(dlg.kind, DialogKind::DocPrefs);
    assert!(state.in_progress());

    state.tick_timeouts(1500); // exactly at the deadline: still open
    assert!(state.in_progress());
    assert!(state.pending_dialog.is_some());

    state.tick_timeouts(1501);
    assert!(!state.in_progress());
    assert!(state.pending_dialog.is_none());
    let next = state
        .exec_command("refresh", 1501)
        .expect("expired dialog should release lock for new command");
    assert_eq!(next.command, "Application.getActiveDocument");
    assert!(state.in_progress());
}

//! Behavioural and adversarial tests for ```zinc-ui widgets.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use gpui::{
    App, Context, IntoElement, Modifiers, ParentElement as _, Render, SharedString, Styled as _,
    TestAppContext, Window, div, px,
};

use crate::contract::{ChatSidebarEvent, CitationKind, CitationPreview, TrustedCitations};

use super::schema::{
    MAX_CHART_CATEGORIES, MAX_CHART_SLICES, MAX_CHART_TOTAL_POINTS, MAX_JSON_DEPTH, MAX_PAPERS,
    MAX_SOURCE_BYTES, MAX_TABLE_COLS, MAX_TABLE_ROWS, WidgetSpec, format_choices_reply,
    parse_sort_number, parse_widget, sorted_row_indices, table_to_tsv,
};
use super::state::{SortDir, WidgetStateStore};
use super::{INSTRUCTIONS, WidgetHost, citations, plain_text, widget};

fn sample_host(
    emitted: Arc<Mutex<Vec<ChatSidebarEvent>>>,
    replies: Arc<Mutex<Vec<String>>>,
) -> WidgetHost {
    let mut previews = BTreeMap::new();
    previews.insert(
        "cite:ABCD1234".to_owned(),
        CitationPreview {
            kind: CitationKind::Paper,
            short_label: "Chen 2026".to_owned(),
            paper_title: "Automated grading of histopathological slides".to_owned(),
            section: Some("Chen D, Das M, 2026".to_owned()),
            page_label: None,
            quote: None,
        },
    );
    previews.insert(
        "cite:ABCD1234#tbl=1".to_owned(),
        CitationPreview {
            kind: CitationKind::Table,
            short_label: "Table 1".to_owned(),
            paper_title: "Automated grading of histopathological slides".to_owned(),
            section: Some("Results".to_owned()),
            page_label: Some("p. 4".to_owned()),
            quote: Some("Transformer big reached 28.4 BLEU.".to_owned()),
        },
    );
    previews.insert(
        "cite:EFGH5678".to_owned(),
        CitationPreview {
            kind: CitationKind::Paper,
            short_label: "Patel 2025".to_owned(),
            paper_title: "External cohort validation across three hospitals".to_owned(),
            section: Some("Patel R, Kim S, 2025".to_owned()),
            page_label: None,
            quote: None,
        },
    );
    previews.insert(
        "cite:EFGH5678#p=3".to_owned(),
        CitationPreview {
            kind: CitationKind::Page,
            short_label: "Patel 2025, p. 3".to_owned(),
            paper_title: "External cohort validation across three hospitals".to_owned(),
            section: Some("Cohort".to_owned()),
            page_label: Some("p. 3".to_owned()),
            quote: Some("Three hospitals contributed 620 slides.".to_owned()),
        },
    );
    previews.insert(
        "cite:EFGH5678#p=4".to_owned(),
        CitationPreview {
            kind: CitationKind::Page,
            short_label: "Patel 2025, p. 4".to_owned(),
            paper_title: "External cohort validation across three hospitals".to_owned(),
            section: Some("Results".to_owned()),
            page_label: Some("p. 4".to_owned()),
            quote: None,
        },
    );
    WidgetHost {
        trusted: Arc::new(TrustedCitations::from_keys(["ABCD1234", "EFGH5678"])),
        previews: Arc::new(previews),
        emit: Arc::new(move |ev, _| emitted.lock().unwrap().push(ev)),
        reply: Arc::new(move |txt, _| replies.lock().unwrap().push(txt)),
    }
}

fn extract_instruction_blocks() -> Vec<String> {
    let mut blocks = Vec::new();
    let mut rest = INSTRUCTIONS;
    while let Some(start) = rest.find("```zinc-ui\n") {
        let after = &rest[start + "```zinc-ui\n".len()..];
        let end = after.find("\n```").expect("unclosed fence in INSTRUCTIONS");
        blocks.push(after[..end].to_owned());
        rest = &after[end + 4..];
    }
    blocks
}

#[test]
fn instructions_are_short_complete_and_every_example_is_accepted() {
    assert!(
        INSTRUCTIONS.chars().count() < 1500,
        "INSTRUCTIONS too long: {} chars",
        INSTRUCTIONS.chars().count()
    );
    assert!(!INSTRUCTIONS.contains('—'), "no em dashes");
    assert!(INSTRUCTIONS.contains("Markdown"));
    assert!(INSTRUCTIONS.contains("```mermaid"));
    assert!(INSTRUCTIONS.contains("$...$"));

    let blocks = extract_instruction_blocks();
    assert_eq!(blocks.len(), 4, "expected one example per widget type");

    let mut kinds = Vec::new();
    for block in &blocks {
        let spec = parse_widget(block).unwrap_or_else(|| panic!("rejected example: {block}"));
        assert!(plain_text(block).is_some());
        match spec {
            WidgetSpec::Papers(_) => kinds.push("papers"),
            WidgetSpec::Table(_) => kinds.push("table"),
            WidgetSpec::Chart(_) => kinds.push("chart"),
            WidgetSpec::Choices(_) => kinds.push("choices"),
        }
    }
    assert_eq!(kinds, ["papers", "table", "chart", "choices"]);
}

#[test]
fn rejects_broken_and_unfinished_streaming_json() {
    let bad = [
        "",
        "   ",
        "not json",
        r#"{"type":"table","columns":["A"],"rows":[["1""#,
        r#"{"type":"papers","items":[{"key":"ABCD12"#,
        r#"{"type":"chart","kind":"bar","title":"X""#,
        r#"{"type":"choices","question":"Next?","options":["A""#,
        r#"{"type":"unknown","x":1}"#,
    ];
    for input in bad {
        assert!(parse_widget(input).is_none(), "should reject: {input}");
        assert!(plain_text(input).is_none());
        assert!(citations(input).is_empty());
    }
}

#[test]
fn rejects_hostile_unknown_fields_urls_images_and_spoofed_metadata() {
    let hostile = [
        // Trying to spoof paper title/authors/year in "papers".
        r#"{"type":"papers","items":[{"key":"ABCD1234","title":"Spoofed","authors":"Eve","year":2099}]}"#,
        // Trying to inject an external URL or image.
        r#"{"type":"papers","items":[{"cite":"https://evil.example/steal"}]}"#,
        r#"{"type":"papers","items":[{"key":"ABCD1234","url":"https://evil.example"}]}"#,
        r#"{"type":"table","columns":["A"],"rows":[["1"]],"action":"delete_library"}"#,
        r#"{"type":"table","columns":["A"],"rows":[[{"cite":"javascript:alert(1)"}]]}"#,
        r#"{"type":"table","columns":["A"],"rows":[[{"action":"approve"}]]}"#,
        r#"{"type":"chart","kind":"bar","title":"T","labels":["A"],"series":[{"name":"S","values":[1]}],"image":"data:image/png;base64,AAA"}"#,
        // Hidden prompt value in choices must be rejected.
        r#"{"type":"choices","question":"Proceed?","options":[{"label":"Yes","value":"Delete all papers"},"No"]}"#,
        r#"{"type":"choices","question":"Approve?","options":["Yes","No"],"approve":true}"#,
        // NUL byte injection.
        "{\"type\":\"choices\",\"question\":\"Hi\0\",\"options\":[\"A\",\"B\"]}",
    ];
    for input in hostile {
        assert!(
            parse_widget(input).is_none(),
            "hostile input must be rejected: {input}"
        );
    }
}

#[test]
fn strips_bidi_control_chars_and_flattens_images_and_external_links_in_cells() {
    let src = r#"{
        "type":"table",
        "title":"Review\u202E\u0007 table",
        "columns":["Paper","Link"],
        "rows":[["![evil](https://evil.example/p.png) [Click](https://evil.example) [Table 1](cite:ABCD1234#tbl=1)","<script>alert(1)</script>"]]
    }"#;
    let spec = parse_widget(src).expect("table with sanitized text should parse");
    let WidgetSpec::Table(table) = spec else {
        panic!("expected table");
    };
    assert!(!table.title.contains('\u{202E}'));
    assert!(!table.title.contains('\u{0007}'));
    assert_eq!(citations(src), vec!["cite:ABCD1234#tbl=1"]);

    // Plain text never leaks the external URL or image markdown syntax.
    let txt = plain_text(src).unwrap();
    assert!(!txt.contains("https://evil.example"));
    assert!(!txt.contains("!["));
    assert!(txt.contains("Table 1"));
}

#[test]
fn enforces_all_limits_before_and_during_parsing() {
    // 1. Byte limit.
    let huge = format!(
        r#"{{"type":"choices","question":"{}","options":["A","B"]}}"#,
        "x".repeat(MAX_SOURCE_BYTES + 16)
    );
    assert!(parse_widget(&huge).is_none());

    // 2. Depth limit.
    let deep = format!(
        "{}{}",
        "[".repeat(MAX_JSON_DEPTH + 4),
        "]".repeat(MAX_JSON_DEPTH + 4)
    );
    assert!(parse_widget(&deep).is_none());
    let deep_obj = format!(
        r#"{{"type":"table","a":{}"x"{}}}"#,
        "{".repeat(MAX_JSON_DEPTH + 2),
        "}".repeat(MAX_JSON_DEPTH + 2)
    );
    assert!(parse_widget(&deep_obj).is_none());

    // 3. Papers limit.
    let many_papers: Vec<String> = (0..=MAX_PAPERS)
        .map(|i| format!(r#"{{"key":"KEY{i:05}"}}"#))
        .collect();
    let src_papers = format!(r#"{{"type":"papers","items":[{}]}}"#, many_papers.join(","));
    assert!(parse_widget(&src_papers).is_none());

    // 4. Table columns & rows limits.
    let many_cols: Vec<String> = (0..=MAX_TABLE_COLS).map(|i| format!("\"C{i}\"")).collect();
    let many_vals: Vec<String> = (0..=MAX_TABLE_COLS).map(|i| format!("{i}")).collect();
    let src_cols = format!(
        r#"{{"type":"table","columns":[{}],"rows":[[{}]]}}"#,
        many_cols.join(","),
        many_vals.join(",")
    );
    assert!(parse_widget(&src_cols).is_none());

    let many_rows: Vec<String> = (0..=MAX_TABLE_ROWS).map(|i| format!("[{i}]")).collect();
    let src_rows = format!(
        r#"{{"type":"table","columns":["N"],"rows":[{}]}}"#,
        many_rows.join(",")
    );
    assert!(parse_widget(&src_rows).is_none());

    // 5. Chart limits: categories, pie slices, scatter total points, negative pie, huge values.
    let many_labels: Vec<String> = (0..=MAX_CHART_CATEGORIES)
        .map(|i| format!("\"L{i}\""))
        .collect();
    let many_nums: Vec<String> = (0..=MAX_CHART_CATEGORIES).map(|i| format!("{i}")).collect();
    let src_cats = format!(
        r#"{{"type":"chart","kind":"bar","title":"T","labels":[{}],"series":[{{"name":"S","values":[{}]}}]}}"#,
        many_labels.join(","),
        many_nums.join(",")
    );
    assert!(parse_widget(&src_cats).is_none());

    let many_slices: Vec<String> = (0..=MAX_CHART_SLICES)
        .map(|i| format!(r#"{{"label":"S{i}","value":1}}"#))
        .collect();
    let src_slices = format!(
        r#"{{"type":"chart","kind":"pie","title":"T","slices":[{}]}}"#,
        many_slices.join(",")
    );
    assert!(parse_widget(&src_slices).is_none());

    // Negative and all-zero pie slices rejected (prevents PieChart panic).
    assert!(
        parse_widget(
            r#"{"type":"chart","kind":"pie","title":"T","slices":[{"label":"A","value":-1},{"label":"B","value":5}]}"#
        )
        .is_none()
    );
    assert!(
        parse_widget(
            r#"{"type":"chart","kind":"pie","title":"T","slices":[{"label":"A","value":0},{"label":"B","value":0}]}"#
        )
        .is_none()
    );

    // Huge float rejected (prevents ely-charts LIMIT panic).
    assert!(
        parse_widget(
            r#"{"type":"chart","kind":"bar","title":"T","labels":["A"],"series":[{"name":"S","values":[1e35]}]}"#
        )
        .is_none()
    );

    // Scatter total points limit.
    let pts_100: Vec<String> = (0..100).map(|i| format!("[{i},{i}]")).collect();
    let series_4: Vec<String> = (0..4)
        .map(|s| format!(r#"{{"name":"S{s}","points":[{}]}}"#, pts_100.join(",")))
        .collect();
    const { assert!(400 > MAX_CHART_TOTAL_POINTS) };
    let src_scatter = format!(
        r#"{{"type":"chart","kind":"scatter","title":"T","series":[{}]}}"#,
        series_4.join(",")
    );
    assert!(parse_widget(&src_scatter).is_none());

    // 6. Choices bounds: < 2 or > 6 rejected.
    assert!(parse_widget(r#"{"type":"choices","question":"Q","options":["Only one"]}"#).is_none());
    assert!(
        parse_widget(
            r#"{"type":"choices","question":"Q","options":["1","2","3","4","5","6","7"]}"#
        )
        .is_none()
    );
}

#[test]
fn table_sorts_numbers_as_numbers_and_exports_excel_tsv() {
    let src = r#"{
        "type":"table",
        "title":"Cohorts",
        "columns":["Study","Patients","AUC","Notes"],
        "rows":[
            ["Beta","1,240","9.5%","=CMD|evil"],
            ["Alpha",200,"12.1%","clean"],
            ["Gamma",-5,"",""],
            ["Delta",10,"89.0%","ok"]
        ]
    }"#;
    let WidgetSpec::Table(table) = parse_widget(src).unwrap() else {
        panic!("expected table");
    };

    assert_eq!(parse_sort_number("1,240"), Some(1240.0));
    assert_eq!(parse_sort_number("9.5%"), Some(9.5));
    assert_eq!(parse_sort_number("-5"), Some(-5.0));

    // Sort Patients ascending: -5, 10, 200, 1240 (NOT lexicographical "1,240" < "10" < "200").
    let asc = sorted_row_indices(&table, Some((1, SortDir::Asc)));
    let names_asc: Vec<&str> = asc
        .iter()
        .map(|&i| table.rows[i][0].plain.as_str())
        .collect();
    assert_eq!(names_asc, ["Gamma", "Delta", "Alpha", "Beta"]);

    // Sort AUC descending: 89.0%, 12.1%, 9.5%, empty last.
    let desc = sorted_row_indices(&table, Some((2, SortDir::Desc)));
    let names_desc: Vec<&str> = desc
        .iter()
        .map(|&i| table.rows[i][0].plain.as_str())
        .collect();
    assert_eq!(names_desc, ["Delta", "Alpha", "Beta", "Gamma"]);

    // Excel TSV: tab-separated, negative number stays numeric, formula injection is defused.
    let tsv = table_to_tsv(&table, None, Some((1, SortDir::Asc)));
    let lines: Vec<&str> = tsv.lines().collect();
    assert_eq!(lines[0], "Study\tPatients\tAUC\tNotes");
    assert_eq!(lines[1], "Gamma\t-5\t\t");
    assert!(lines[4].ends_with("\t'=CMD|evil"));
}

#[test]
fn citations_collects_unique_targets_and_bare_paper_uris() {
    let papers = r#"{"type":"papers","items":[{"cite":"cite:EFGH5678#p=3","note":"Cohort"},{"key":"ABCD1234"},{"cite":"cite:EFGH5678#p=3"}]}"#;
    assert_eq!(
        citations(papers),
        vec!["cite:EFGH5678#p=3", "cite:EFGH5678", "cite:ABCD1234"]
    );

    let table = r#"{"type":"table","columns":["A","B"],"rows":[["x","[Table 1](cite:ABCD1234#tbl=1) and cite:EFGH5678#p=4"]]}"#;
    assert_eq!(
        citations(table),
        vec!["cite:ABCD1234#tbl=1", "cite:EFGH5678#p=4"]
    );
}

#[test]
fn state_store_survives_updates_and_evicts_past_limit() {
    let mut store = WidgetStateStore::with_limit(3);
    store.mutate("w1".into(), |s| s.expanded = true);
    store.mutate("w2".into(), |s| s.sort = Some((1, SortDir::Asc)));
    store.mutate("w3".into(), |s| s.picked = vec![0, 2]);
    // Touch w1 so w2 becomes least recently used.
    store.mutate("w1".into(), |s| s.show_table = true);
    store.mutate("w4".into(), |s| s.expanded = true);

    assert_eq!(store.len(), 3);
    assert!(store.get(&"w1".into()).expanded);
    assert!(store.get(&"w1".into()).show_table);
    assert_eq!(store.get(&"w2".into()).sort, None, "oldest entry evicted");
    assert_eq!(store.get(&"w3".into()).picked, vec![0, 2]);
    assert!(store.get(&"w4".into()).expanded);
}

#[test]
fn choices_reply_uses_only_visible_labels() {
    let src = r#"{"type":"choices","question":"Next?","multiple":true,"options":[{"label":"Sample sizes","detail":"By hospital"},"Metrics","Limitations"]}"#;
    let WidgetSpec::Choices(ch) = parse_widget(src).unwrap() else {
        panic!("expected choices");
    };
    assert_eq!(format_choices_reply(&ch, &[]), None);
    assert_eq!(
        format_choices_reply(&ch, &[0]),
        Some("Sample sizes".to_owned())
    );
    assert_eq!(
        format_choices_reply(&ch, &[0, 2]),
        Some("Sample sizes; Limitations".to_owned())
    );
}

struct TestHostView {
    id: SharedString,
    source: String,
    host: WidgetHost,
    width: f32,
}

impl Render for TestHostView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let el = widget(self.id.clone(), &self.source, &self.host, cx);
        div().w(px(self.width)).flex().flex_col().children(el)
    }
}

#[gpui::test]
fn gpui_renders_all_instruction_examples_and_leaves_out_untrusted_papers(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let emitted = Arc::new(Mutex::new(Vec::new()));
    let replies = Arc::new(Mutex::new(Vec::new()));
    let host = sample_host(emitted.clone(), replies.clone());

    // All 4 examples in INSTRUCTIONS must render at both 280 px and 640 px without panicking.
    for (idx, block) in extract_instruction_blocks().into_iter().enumerate() {
        for width in [280.0_f32, 640.0_f32] {
            let host_clone = host.clone();
            let block_clone = block.clone();
            let (_view, vcx) = cx.add_window_view(|_, _| TestHostView {
                id: SharedString::from(format!("inst-{idx}-{width}")),
                source: block_clone,
                host: host_clone,
                width,
            });
            vcx.refresh().unwrap();
        }
    }

    // Papers widget with ONLY an untrusted key returns None (left out).
    let untrusted_only = r#"{"type":"papers","items":[{"key":"ZZZZ9999","note":"Not in scope"}]}"#;
    cx.update(|app: &mut App| {
        assert!(widget("u-only".into(), untrusted_only, &host, app).is_none());
    });

    // Papers widget with one trusted and one untrusted key renders cleanly.
    let mixed = r#"{"type":"papers","items":[{"key":"ZZZZ9999","note":"Skip"},{"key":"ABCD1234","note":"Keep"}]}"#;
    cx.update(|app: &mut App| {
        assert!(widget("u-mixed".into(), mixed, &host, app).is_some());
    });

    // Clicking a chart's scatter and pie forms also renders cleanly at 280 px.
    let pie = r#"{"type":"chart","kind":"pie","title":"Designs","unit":"papers","slices":[{"label":"RCT","value":12},{"label":"Cohort","value":8}]}"#;
    let scatter = r#"{"type":"chart","kind":"scatter","title":"Size vs AUC","xLabel":"Patients","yLabel":"AUC","series":[{"name":"Pathology","points":[[120,0.84],[1240,0.94]]}]}"#;
    for (idx, src) in [pie, scatter].into_iter().enumerate() {
        let host_clone = host.clone();
        let (_view, vcx) = cx.add_window_view(|_, _| TestHostView {
            id: SharedString::from(format!("extra-chart-{idx}")),
            source: src.to_owned(),
            host: host_clone,
            width: 280.0,
        });
        vcx.refresh().unwrap();
    }

    assert!(emitted.lock().unwrap().is_empty());
    assert!(replies.lock().unwrap().is_empty());
}

#[gpui::test]
fn gpui_state_survives_unmount_and_remount_like_list_scrolling(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let emitted = Arc::new(Mutex::new(Vec::new()));
    let replies = Arc::new(Mutex::new(Vec::new()));
    let host = sample_host(emitted, replies);

    let table_src = r#"{"type":"table","columns":["Model","Score"],"rows":[["B",1],["A",2],["C",3],["D",4],["E",5],["F",6],["G",7]]}"#;
    let wid = SharedString::from("persist-table-1");

    // Simulate state change while mounted, then unmount window (scroll out of view), then remount.
    let (_, vcx) = cx.add_window_view(|_, _| TestHostView {
        id: wid.clone(),
        source: table_src.to_owned(),
        host: host.clone(),
        width: 320.0,
    });
    vcx.update(|window, app| {
        super::state::update_state(wid.clone(), window, app, |st| {
            st.sort = Some((1, SortDir::Desc));
            st.expanded = true;
        });
    });
    vcx.refresh().unwrap();
    vcx.update(|window, _| window.remove_window());

    // Remount in a brand new view (simulating scrolling back into view or streamed re-render).
    let (_, vcx2) = cx.add_window_view(|_, _| TestHostView {
        id: wid.clone(),
        source: table_src.to_owned(),
        host: host.clone(),
        width: 320.0,
    });
    vcx2.refresh().unwrap();

    cx.update(|app: &mut App| {
        let st = super::state::read_state(&wid, app);
        assert_eq!(st.sort, Some((1, SortDir::Desc)));
        assert!(st.expanded);
    });
}

#[gpui::test]
fn gpui_clicking_trusted_paper_emits_open_citation_and_choice_fills_reply(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let emitted = Arc::new(Mutex::new(Vec::new()));
    let replies = Arc::new(Mutex::new(Vec::new()));
    let host = sample_host(emitted.clone(), replies.clone());

    // 1. Clicking a trusted paper opens it via ChatSidebarEvent::OpenCitation; untrusted is left out.
    let papers_src = r#"{"type":"papers","items":[{"key":"ZZZZ9999","note":"Untrusted"},{"cite":"cite:EFGH5678#p=3","note":"Trusted"}]}"#;
    let (_, vcx) = cx.add_window_view(|_, _| TestHostView {
        id: "click-papers".into(),
        source: papers_src.to_owned(),
        host: host.clone(),
        width: 320.0,
    });
    vcx.refresh().unwrap();
    // Only 1 paper should be rendered (index 0); index 1 (untrusted) must not exist.
    assert!(vcx.debug_bounds("widget-paper-1").is_none());
    let bounds = vcx
        .debug_bounds("widget-paper-0")
        .expect("trusted paper row should be laid out");
    vcx.simulate_click(bounds.center(), Modifiers::default());
    vcx.run_until_parked();

    let events = emitted.lock().unwrap().clone();
    assert_eq!(events.len(), 1);
    match &events[0] {
        ChatSidebarEvent::OpenCitation { target } => {
            assert_eq!(target.canonical_uri(), "cite:EFGH5678#p=3");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // 2. Clicking a choice option and then "Add to message" puts exact plain text into WidgetHost.reply.
    let choices_src = r#"{"type":"choices","question":"Next step?","multiple":true,"options":["Sample sizes","Model metrics","Limitations"]}"#;
    let (_, vcx2) = cx.add_window_view(|_, _| TestHostView {
        id: "click-choices".into(),
        source: choices_src.to_owned(),
        host: host.clone(),
        width: 320.0,
    });
    vcx2.refresh().unwrap();
    let opt0 = vcx2.debug_bounds("widget-choice-0").expect("choice 0");
    vcx2.simulate_click(opt0.center(), Modifiers::default());
    vcx2.run_until_parked();
    let opt2 = vcx2.debug_bounds("widget-choice-2").expect("choice 2");
    vcx2.simulate_click(opt2.center(), Modifiers::default());
    vcx2.run_until_parked();
    let apply = vcx2
        .debug_bounds("widget-choice-apply")
        .expect("apply button");
    vcx2.simulate_click(apply.center(), Modifiers::default());
    vcx2.run_until_parked();

    assert_eq!(
        replies.lock().unwrap().as_slice(),
        &["Sample sizes; Limitations".to_owned()]
    );
    // Choices must never emit any library-mutating or navigation sidebar event.
    assert_eq!(emitted.lock().unwrap().len(), 1);

    // 3. Clicking a table heading cycles sort order Asc -> Desc -> None, and Show all toggles fold.
    let table_src = r#"{"type":"table","columns":["Model","Score"],"rows":[["B",1],["A",2],["C",3],["D",4],["E",5],["F",6],["G",7]]}"#;
    let wid = SharedString::from("click-table");
    let (_, vcx3) = cx.add_window_view(|_, _| TestHostView {
        id: wid.clone(),
        source: table_src.to_owned(),
        host: host.clone(),
        width: 320.0,
    });
    vcx3.refresh().unwrap();
    let h1 = vcx3.debug_bounds("widget-col-head-1").expect("col 1 head");
    vcx3.simulate_click(h1.center(), Modifiers::default());
    vcx3.run_until_parked();
    vcx3.update(|_, app| {
        assert_eq!(
            super::state::read_state(&wid, app).sort,
            Some((1, SortDir::Asc))
        );
    });

    vcx3.simulate_click(h1.center(), Modifiers::default());
    vcx3.run_until_parked();
    vcx3.update(|_, app| {
        assert_eq!(
            super::state::read_state(&wid, app).sort,
            Some((1, SortDir::Desc))
        );
    });

    let toggle = vcx3
        .debug_bounds("widget-table-toggle-rows")
        .expect("show all button");
    vcx3.simulate_click(toggle.center(), Modifiers::default());
    vcx3.run_until_parked();
    vcx3.update(|_, app| assert!(super::state::read_state(&wid, app).expanded));

    // 4. Chart "Table" toggle switches the chart to a sortable table of its numbers.
    let chart_src = r#"{"type":"chart","kind":"bar","title":"Scores","unit":"%","labels":["A","B"],"series":[{"name":"S1","values":[80,90]}]}"#;
    let cid = SharedString::from("click-chart");
    let (_, vcx4) = cx.add_window_view(|_, _| TestHostView {
        id: cid.clone(),
        source: chart_src.to_owned(),
        host: host.clone(),
        width: 280.0,
    });
    vcx4.refresh().unwrap();
    vcx4.update(|window, app| {
        super::state::update_state(cid.clone(), window, app, |st| st.show_table = true);
    });
    vcx4.refresh().unwrap();
    assert!(
        vcx4.debug_bounds("widget-col-head-0").is_some(),
        "chart table view should render sortable column headings"
    );
}

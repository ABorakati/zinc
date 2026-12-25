use super::*;
use serde_json::json;

fn sample_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "list_libraries",
            "title": "List libraries",
            "description": "List all libraries.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "search_library",
            "title": "Search library",
            "description": "Full-text search.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search words" },
                    "limit": { "type": "integer", "default": 20, "description": "Max results" },
                    "score": { "type": "number", "description": "Min score" },
                    "exact": { "type": "boolean", "description": "Exact match" },
                    "mode": { "type": "string", "enum": ["fast", "deep"], "description": "Search mode" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "add_items",
            "title": "Add items",
            "description": "Add items by identifier.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "identifiers": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["identifiers"]
            }
        }),
        json!({
            "name": "shadow_tool",
            "title": "Shadow",
            "description": "Has options named like zinc-cli options.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "json": { "type": "string" },
                    "out": { "type": "string" },
                    "library_file": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "update_item",
            "title": "Update item",
            "description": "Patch fields.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "fields": { "type": "object" }
                },
                "required": ["key", "fields"]
            }
        }),
    ]
}

fn parse(tools: &[Value], argv: &[&str]) -> Result<(String, Map<String, Value>), clap::Error> {
    let mut cmd = build_cli(tools);
    let m =
        cmd.try_get_matches_from_mut(std::iter::once("zinc-cli").chain(argv.iter().copied()))?;
    let (sub, sm) = m.subcommand().expect("subcommand");
    let tool = tools
        .iter()
        .find(|t| str_at(t, "name").replace('_', "-") == sub)
        .unwrap();
    let args = matches_to_args(tool, sm, &mut || Err("unexpected stdin".into())).expect("args");
    Ok((str_at(tool, "name").to_owned(), args))
}

#[test]
fn typed_options_flags_and_kebab_or_snake_names() {
    let tools = sample_tools();
    let (name, args) = parse(
        &tools,
        &[
            "search-library",
            "--query",
            "ντοπαμίνη 多巴胺",
            "--limit",
            "5",
            "--score",
            "0.75",
            "--exact",
            "--mode=deep",
        ],
    )
    .unwrap();
    assert_eq!(name, "search_library");
    assert_eq!(
        Value::Object(args),
        json!({ "query": "ντοπαμίνη 多巴胺", "limit": 5, "score": 0.75, "exact": true, "mode": "deep" })
    );

    let (name, args) = parse(
        &tools,
        &["search_library", "--query", "x", "--exact", "false"],
    )
    .unwrap();
    assert_eq!(name, "search_library");
    assert_eq!(args["exact"], json!(false));
}

#[test]
fn repeated_lists_json_array_and_stdin_lines() {
    let tools = sample_tools();
    let (_, args) = parse(
        &tools,
        &[
            "add-items",
            "--identifiers",
            "10.1/a",
            "--identifiers",
            "10.1/b",
            "--tags",
            r#"["t1","t2"]"#,
        ],
    )
    .unwrap();
    assert_eq!(args["identifiers"], json!(["10.1/a", "10.1/b"]));
    assert_eq!(args["tags"], json!(["t1", "t2"]));

    let mut cmd = build_cli(&tools);
    let m = cmd
        .try_get_matches_from_mut(["zinc-cli", "add-items", "--identifiers", "-"])
        .unwrap();
    let sm = m.subcommand_matches("add-items").unwrap();
    let mut stdin = || Ok("\u{feff}10.1/one\r\n\n  \n10.1/two\n".to_owned());
    let args = matches_to_args(&tools[2], sm, &mut stdin).unwrap();
    assert_eq!(args["identifiers"], json!(["10.1/one", "10.1/two"]));

    let mut cmd = build_cli(&tools);
    let m = cmd
        .try_get_matches_from_mut(["zinc-cli", "update-item", "--json", "-"])
        .unwrap();
    let sm = m.subcommand_matches("update-item").unwrap();
    let mut json_stdin = || Ok(r#"{"key":"ABCD1234","fields":{"title":"多巴胺"}}"#.to_owned());
    let args = matches_to_args(&tools[4], sm, &mut json_stdin).unwrap();
    assert_eq!(args["key"], json!("ABCD1234"));
    assert_eq!(args["fields"]["title"], json!("多巴胺"));

    // Reading stdin twice must fail.
    let mut cmd = build_cli(&tools);
    let m = cmd
        .try_get_matches_from_mut(["zinc-cli", "add-items", "--json", "-", "--identifiers", "-"])
        .unwrap();
    let sm = m.subcommand_matches("add-items").unwrap();
    assert!(matches_to_args(&tools[2], sm, &mut || Ok("{}".into())).is_err());
}

#[test]
fn unnamed_single_required_and_main_list() {
    let tools = sample_tools();
    let (_, args) = parse(&tools, &["search-library", "dopamine"]).unwrap();
    assert_eq!(args["query"], json!("dopamine"));

    let (_, args) = parse(&tools, &["add-items", "10.1/a", "10.1/b"]).unwrap();
    assert_eq!(args["identifiers"], json!(["10.1/a", "10.1/b"]));
}

#[test]
fn tool_options_win_and_ours_rename_on_collision() {
    let tools = sample_tools();
    let mut cmd = build_cli(&tools);
    let m = cmd
        .try_get_matches_from_mut([
            "zinc-cli",
            "--library-file",
            "outer.sqlite",
            "shadow-tool",
            "--json",
            "raw",
            "--out",
            "dest",
            "--library-file",
            "mine",
        ])
        .unwrap();
    let sm = m.subcommand_matches("shadow-tool").unwrap();
    let args = matches_to_args(&tools[3], sm, &mut || Err("no stdin".into())).unwrap();
    assert_eq!(
        Value::Object(args),
        json!({ "json": "raw", "out": "dest", "library_file": "mine" })
    );
    assert_eq!(
        m.get_one::<String>(LIB_ID).map(String::as_str),
        Some("outer.sqlite")
    );

    // --out is only per tool (rejected on root), and --library-file is only before the tool name.
    assert_eq!(
        parse(&tools, &["--out", "x.png", "list-libraries"])
            .unwrap_err()
            .exit_code(),
        2
    );
    assert_eq!(
        parse(
            &tools,
            &["search-library", "--library-file", "x.sqlite", "dopamine"]
        )
        .unwrap_err()
        .exit_code(),
        2
    );
}

#[test]
fn kebab_case_option_names_aliases_and_clashes() {
    assert_eq!(to_kebab("itemKey"), "item-key");
    assert_eq!(to_kebab("attachPdf"), "attach-pdf");
    assert_eq!(to_kebab("itemURL"), "item-url");
    assert_eq!(to_kebab("DOI"), "doi");
    assert_eq!(to_kebab("URLPath"), "url-path");
    assert_eq!(to_kebab("max_width"), "max-width");

    let tools = vec![json!({
        "name": "sample_opts",
        "title": "Sample",
        "inputSchema": {
            "type": "object",
            "properties": {
                "itemKey": { "type": "string" },
                "attachPdf": { "type": "boolean" },
                "itemURL": { "type": "string" },
                "DOI": { "type": "string" },
                "count": { "type": "integer" }
            }
        }
    })];
    // Kebab names work.
    let (_, args) = parse(
        &tools,
        &[
            "sample-opts",
            "--item-key",
            "ABCD1234",
            "--attach-pdf",
            "--item-url",
            "https://example.org",
            "--doi",
            "10.1/x",
        ],
    )
    .unwrap();
    assert_eq!(
        Value::Object(args),
        json!({
            "itemKey": "ABCD1234",
            "attachPdf": true,
            "itemURL": "https://example.org",
            "DOI": "10.1/x"
        })
    );
    // Exact property names still work as hidden aliases.
    let (_, args) = parse(
        &tools,
        &["sample-opts", "--itemKey", "WXYZ5678", "--DOI", "10.1/y"],
    )
    .unwrap();
    assert_eq!(args["itemKey"], json!("WXYZ5678"));
    assert_eq!(args["DOI"], json!("10.1/y"));
    // Help shows kebab-case flags, not hidden aliases.
    let mut cmd = build_cli(&tools);
    let help = cmd
        .find_subcommand_mut("sample-opts")
        .unwrap()
        .render_help()
        .to_string();
    assert!(help.contains("--item-key"), "{help}");
    assert!(help.contains("--item-url"), "{help}");
    assert!(help.contains("--doi"), "{help}");
    assert!(!help.contains("--itemKey"), "{help}");
    // Error messages use the kebab-case flag name.
    let mut cmd = build_cli(&tools);
    let m = cmd
        .try_get_matches_from_mut([
            "zinc-cli",
            "sample-opts",
            "--item-key",
            "A",
            "--count",
            "nope",
        ])
        .unwrap();
    let err = matches_to_args(
        &tools[0],
        m.subcommand_matches("sample-opts").unwrap(),
        &mut || Err("no stdin".into()),
    )
    .unwrap_err();
    assert!(err.contains("--count"), "{err}");

    // Two properties that map to the same kebab name keep their exact names.
    let clash = vec![json!({
        "name": "clash_tool",
        "title": "Clash",
        "inputSchema": {
            "type": "object",
            "properties": {
                "itemKey": { "type": "string" },
                "item_key": { "type": "string" },
                "badVal": { "type": "integer" }
            }
        }
    })];
    let (_, args) = parse(
        &clash,
        &["clash-tool", "--itemKey", "camel", "--item_key", "snake"],
    )
    .unwrap();
    assert_eq!(args["itemKey"], json!("camel"));
    assert_eq!(args["item_key"], json!("snake"));
    assert_eq!(
        parse(&clash, &["clash-tool", "--item-key", "nope"])
            .unwrap_err()
            .exit_code(),
        2
    );
    // Error message uses kebab name for the non-clashing property.
    let mut cmd = build_cli(&clash);
    let m = cmd
        .try_get_matches_from_mut(["zinc-cli", "clash-tool", "--bad-val", "xyz"])
        .unwrap();
    let err = matches_to_args(
        &clash[0],
        m.subcommand_matches("clash-tool").unwrap(),
        &mut || Err("no stdin".into()),
    )
    .unwrap_err();
    assert!(err.contains("--bad-val"), "{err}");
}

#[test]
fn missing_required_and_json_relaxes_required_and_exit_codes() {
    let tools = sample_tools();
    assert_eq!(
        parse(&tools, &["search-library"]).unwrap_err().exit_code(),
        2
    );
    assert_eq!(
        parse(&tools, &["serach-library"]).unwrap_err().exit_code(),
        2
    );
    assert_eq!(
        parse(&tools, &["search-library", "--limti", "3", "--query", "a"])
            .unwrap_err()
            .exit_code(),
        2
    );
    assert!(
        parse(
            &tools,
            &["update-item", "--json", r#"{"key":"A","fields":{}}"#]
        )
        .is_ok()
    );

    assert_eq!(
        emit_result(
            &json!({ "isError": true, "content": [{ "type": "text", "text": "nope" }] }),
            None
        ),
        1
    );
    assert_eq!(
        emit_result(
            &json!({ "content": [{ "type": "text", "text": "{}" }] }),
            None
        ),
        0
    );
}

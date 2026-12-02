# Design note: Word citations formatted by Zinc

Status: 2026-12-01, built. Branch `claude/gifted-wilbur-59c52c`.

## What changed

Before, the Word sidebar (used by both Word add-ins and the LibreOffice sidebar) formatted citations itself. It ran citeproc-js inside the sidebar page, through `core/src/cite/docformat.ts` in the retired Bun/TypeScript core. The app's own engines (citeproc-js on V8, citeproc-rs), its styles and its locales were never used in Word.

Now the sidebar sends each document to Zinc's document API, `POST /api/cite/document*` (`gpui-rs/crates/zn-services/src/cite_document_api.rs`). It writes back what the app returns. Nothing is formatted in the page.

```
sidebar (app.ts)
  └─ AppFormatter (cite-client.ts)  ── host call "cite.document" {action, body} ──┐
                                                                                  │
   COM add-in:    Bridge.cs → ZnClient.CiteDocument → HTTP POST ──────────────────┤
   Office.js:     services/cite.ts → HTTP POST (task-pane CORS already allowed) ──┤
   website demo / tests: local-cite.ts (in-page stand-in, citeproc-js) ───────────┤
                                                                                  ▼
                                               Zinc: /api/cite/document[/update|/remove|/bibliography|/style|/close]
                                               zn-cite-runtime sessions (citeproc-js or citeproc-rs)
```

## How a refresh works

- **One session per document.** The app keeps a citation engine for each document. It is keyed by `docId`, style, locale and output format. This is Zotero's word-processor model.
- **Small edits send only what changed.** The sidebar remembers what it last sent. When one or a few citations were inserted, edited or deleted, it sends `update` (one citation, with the citations before and after it) or `remove`. The app answers with every citation whose text changed as a result: renumbering, "ibid.", disambiguation.
- **Anything else re-opens the document.** That covers changed item data, changed uncited items, moved citations, or many changes. A re-open with the same style reuses the app's parsed style, so it is still cheaper than a cold start.
- **A lost session is recovered.** If the app no longer has the session (evicted, or the app restarted), it answers 409. The sidebar then sends the whole document again.
- **Stable citation ids.** The sidebar now uses each field's `citationID` as the engine id. Only copy-pasted duplicates get a suffix. Before, ids were numbered by position, so one inserted citation renamed every later one. That forced a full pass on every edit.
- **Popup labels and previews have sessions of their own.** They use separate `docId`s (`…#labels`, `~preview`), so they do not disturb the document's session.

## Changes in the app

- **Bibliography entry by entry.** Answers now carry `bibliographyDetail: {entries: [{ids, html}], params}`. `params` holds `hangingindent`, `second-field-align`, `linespacing`, `entryspacing` and `maxoffset`. The bibliography editor (omit an entry, edit its text) needs each entry's item ids. The "Bibliography" paragraph style is computed from `params` exactly as Zotero does. citeproc-js and citeproc-rs both provide this; Hayagriva does not. Without it, the sidebar shows the bibliography as one block.
- **New `style` action.** `POST /api/cite/document/style {style, locale?}` returns `class` (note or in-text), `title`, `hasBibliography`, `numbered` and the locale it will run with. The sidebar needs this before it formats anything, to decide footnotes or inline.
  - An unknown style id answers 404. The add-in then sends its own copy of the style as XML, which the API already accepted.
- **citeproc-rs keeps uncited items.** The document path used to pass an empty list.
- **CSL-JSON passes through unchanged.** Items embedded in field codes (`itemData`) are already CSL-JSON. Zinc's Zotero-to-CSL mapping used to rebuild them from a fixed list of fields, dropping others (for example `event-title`). Now they reach the engine as they are, as Zotero does.

## Unchanged

- **Field codes:** `ADDIN ZOTERO_ITEM CSL_CITATION {…}`, `ADDIN ZOTERO_BIBL {…} CSL_BIBLIOGRAPHY` and the `ZOTERO_PREF_n` document properties are read and written by the same sidebar code (`fields.ts`).
- **Track Changes, footnotes/endnotes, hand-edited citations:** unchanged. They live in the host (`WordDoc.cs`, Office.js `host/`) and in `app.ts`. Only the formatting call moved.
- **The library:** the COM add-in still reads the library database directly (`Library.cs`) for search and item data. See "Open question" below.

## Zinc must be running

Formatting now needs the app, as Zotero's plugin needs Zotero.
- **COM add-in:** starts Zinc through its launcher when the API does not answer, and waits up to about 40 s, as "Show in Zinc" already did.
- **Office.js add-in:** says Zinc cannot be reached.
- **Website demo:** runs without an app, so `local-cite.ts` stands in for the API in the page. Only `demo-host.ts` and the tests import it. The bundles Word loads contain no citeproc.

## Choosing the engine

The sidebar sends `engine` when it opens a document. The default is citeproc-rs, chosen by the user (2026-12-01) to match the app, where it is also the default. A `citeEngine` setting of `"citeproc-js"` picks Zotero's own engine instead; both add-ins let the sidebar save that setting. There is no control for it in the sidebar's settings panel yet.

## Parity

The whole sidebar suite was run against a real Zinc: `zinc-cite-api` built from main with these commits, citeproc-js on V8 as in the app. It ran once per engine.

| Engine | Sidebar suite | Time |
| --- | --- | --- |
| In-page stand-in (citeproc-js) | 96 pass, 0 fail | 65 s |
| Zinc, citeproc-js | 96 pass, 0 fail | 22 s |
| Zinc, citeproc-rs | 96 pass, 0 fail | 6 s |

The 88 skipped tests are the ones that need real Word or LibreOffice.

- **The runs really used the app.** A control run against a closed port fails every formatting test with "Cannot reach Zinc". A direct request with each engine name came back from that engine.
- **Small edits take the small path.** In an editing session (four inserts, two refreshes), the first insert re-opens the document. Each later insert sends one `update`. A refresh with nothing changed sends nothing. The output was the same with both engines.

Both engines pass. **The default is citeproc-rs, by the user's choice.** Points to keep in mind:

1. citeproc-js is Zotero's own engine, so with it a document goes back and forth with Zotero without its citations changing. citeproc-rs matches it for almost every style; the known differences are listed in the parity report (`zn-cite-runtime/tests/citeproc_parity.rs`).
2. citeproc-js keeps an engine per document and updates it incrementally; citeproc-rs re-formats the whole document on every edit. That is still much faster for Word documents (`zinc-cite-bench`, APA: a 200-citation refresh 0.35 s against 1.8–3.5 s). Large bibliographies were about twice as slow (1,000-item APA: 14 s against 7 s). After the disambiguation speed-up in the citeproc-rs fork and formatting a citation and its bibliography with one engine, a 1,000-item citation plus bibliography is 13.5 s against 9.3 s (1.45×), and a 1,000-citation document with its bibliography is 1.0 s against 8.5 s.
3. The suite covers the add-in's behaviour, not a corpus of styles.

The default is one constant (`DEFAULT_CITE_ENGINE` in `cite-client.ts`).

## Testing

- **`word/sidebar`:** `bun check && bun test`. The suite formats through the in-page stand-in. With `ZN_CITE_API=<url>` it formats through a real Zinc, and `ZN_CITE_ENGINE=citeproc-rs` picks the engine for that run. Two servers can provide the URL:
  - the real `ServicesManager` on a throwaway library (citeproc-js on QuickJS):
    `cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui -- --ignored word_integration_coverage::serve_for_word_sidebar_tests --nocapture`
  - `zinc-cite-api --port 0` from `zn-bench` (citeproc-js on V8, as in the app; use it for timings).
- **`word/officejs`:** `bun test` covers `cite.document`'s shapes against its fake app.
- **`gpui-rs` `zn-ui-tests`, `word_integration_coverage`:** covers the requests the sidebar sends, for both engines: CSL-JSON items, html output, uncited items, entry ids, the `style` action, and an unknown style answering 404.

## Needs a real-Word run

None of this has run in real Word yet. The gated tests (`ZN_WORD_E2E=1`, `word/sidebar/test/word-e2e*.test.ts`) drive Word on screen, so they need the user's go-ahead. They should check:

1. Insert, edit and delete citations, refresh, and the bibliography, with the COM add-in against a running Zinc. This includes the first format starting Zinc when it is closed.
2. The same with Track Changes on (the rewrite must not leave tracked JSON in field codes) and with footnote and endnote styles.
3. A document written by Zotero (its field codes and `ZOTERO_PREF_n`) refreshed by Zinc, and then opened in Zotero again.
4. The Office.js add-in in Word on the web or desktop, calling the app across origins.
5. A long document (hundreds of citations): how long a refresh after one edit takes through the app, compared with before.

## Decided: the COM add-in keeps its own library reader

The COM add-in still reads the library database itself (`Library.cs`, `Sqlite.cs`), so search works while Zinc is closed. Formatting needs Zinc anyway. Moving search and item lookup to the app's API (as Office.js does) would remove the SQLite reader and its copy of the search query rules. The user decided on 2026-12-01 to keep the reader for now.

## Follow-ups

- **Leftover imports from the old core.** The sidebar and Office.js still import a few pure TypeScript helpers from `core/src`: field-code parsing (`docfields.ts`), Zotero-to-CSL conversion (`cite/csl.ts`), search query parsing and types. Moving them into `word/` would make the add-ins independent of the retired core.
- **The unused `citeproc` dependency.** `word/sidebar/package.json` still lists `citeproc`. Only the demo and tests use it, through the core's copy. Removing it needs a lockfile update.
- **A slow QuickJS test with a fixed time limit.** `zn-cite-runtime`'s `macro_index_leaves_output_identical` deliberately runs a slow, unindexed pass. On a busy machine it hits the 30 s engine time limit. It ignores `ZN_CITE_JS_TIMEOUT_SECS`, so CI's longer limit does not reach it. This is unrelated to this change.

## Also fixed

- **Office.js build test.** It failed because the bundle pulled in the old core's Node-only `native.ts` through `docformat.ts`. It passes now that the sidebar no longer imports it.
- **"Ribbon command routing without Word" tests.** These failed only on a cold start. The first `PaneControl` loads the WebView2 assemblies, which took longer than bun's 5 s test limit, and the harness connection closed right after, failing every later test. The test now makes one in `beforeAll` (90 s limit).

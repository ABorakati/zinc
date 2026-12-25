# Design note: Word citations formatted by Zinc

Status: 2026-12-01, built. Branch `claude/gifted-wilbur-59c52c`.

## Status 2026-12-25

Adding a citation in the Word COM add-in now goes through Zinc's shared word-processor server (`/connector/document/*` in `core/native/crates/zn-zport/src/integration.rs`), so Zinc makes every citation decision for Word, LibreOffice, WordCraft and Google Docs while the Word add-in (`word/addin/ZincCommands.cs`) only reads and writes:

- **Bulk reads and batch writes.** `AddCitation` announces `["codesOnly", "batchWrite", "pickedItem"]`, reads each non-empty story (`main`, `fn`, `en`) in one `CodesText` call (`IncludeHiddenText=true, IncludeFieldCodes=true`), tags ids by story (`m`/`f`/`e`), derives `noteIndex` from `\u0002` reference marks, interleaves notes in document order, and writes all updates in one `Document.writeFields` batch. `WriteBatch` caches `Code`/`Result` ranges from `Find`/`getFieldTexts`, pauses layout before checks when writing many fields, skips duplicate `Find` code verification (checking `expectCode` once right before writing), and pre-checks uniform fonts before the first write (the same bulk path as `SetFields`), keeping 200-citation renumbering writes at ~2.1–2.5 s. Any ambiguity (nested fields, count mismatches, protection, unknown style, or tracked changes) aborts cleanly, undoes any partial change, and falls back to the sidebar's older route.
- **Single-range bibliography updates.** `zn-zport/src/integration/doc_copy.rs` (`DocCopies`, `bibliography_change`, `matches_text`) tracks the last written bibliography entries per document (also seeded by `/zotero-next/integration/prepare`) and emits a single contiguous `bibEdit` range whenever the document's visible bibliography text still matches and the bibliography style did not change. `WordDoc.EditBibliographyRange` edits only those paragraphs in place (falling back to full-list `SetResult` when more than half of a >20-entry list is replaced, or on any mismatch), applies the `Bibliography` style before character runs, and verifies the field end offset.
- **Chunked early start (`doc.prepare`).** Focusing the sidebar search box runs a 7-step `WinForms.Timer` warm-up with 35 ms pauses between steps (~70–113 ms longest single Word block on quiet 200-citation runs), stops immediately if Word's document canvas (`_WwG`) regains focus or an insert begins, and never blocks a pick.
- **Tracked changes and single-undo safety.** When Track Changes is on or any story holds revisions, `AddCitation` switches the window to Final / No-Markup view (`HideRevisions`, ~15 ms, restored in `End()` and on every error path) so bulk `CodesText` reads accepted field codes for body, footnotes, and endnotes. Up to 5 wholly-deleted fields per story (present in `Fields` with an empty code) are located via binary search (`FindDeletedOrdinals`, ~log2(n) `Item` calls each, verified empty by pigeonhole count) and ordinals shifted accordingly. `ReadCodes` checks any reference list for revisions before Zinc sees it, and `WriteBatch` inspects `Revisions` only on the citation fields being written (checking the encompassing span once first when >30 citations are written): a whole-field tracked insertion (including the newly inserted citation when tracking is on) writes via `Range.InsertXML` (`TryWriteTrackedInsertXml`) keeping its original `w:author` and `w:date`, while any damaged code, partial text revision inside a written citation, revision on the reference list, or >5 deleted fields aborts cleanly with 1 undo and falls back to the older route. Writes are grouped contiguously by story so one `Undo` restores renumbered footnote and endnote citations too. Also fixed an old-route bug in `WordDoc.Fields` where Draft view (`_layoutPaused`) exposed deleted fields' `Code.Text` after `ZincFieldsTrackChecked` had suppressed `checkTracked`.
- **Visible off-screen Word timings (200 citations, debug Zinc + out-of-process harness, CPU 100%→32%):** APA (end) 6.28–11.42 s → 1.79 s (#1 from pick; 3.26 s from click) / 0.87–1.18 s (#2–#4); Vancouver (end, common) 4.28–5.55 s → 0.75 s (#1 from pick; 1.63 s from click) / 0.80–0.86 s (#2–#4); Vancouver (start, all 200 renumbered) 8.95–10.83 s → 7.05 s (#1 from pick; 7.91 s from click) / 4.98–5.73 s (#2–#4, `WriteBatch` 2.10–2.48 s vs `doc.setMany` 4.81–6.39 s). With Track Changes on and 50 tracked edits (invisible Word, 200 citations): APA 23.69 s / 12.35 s → 3.02 s (#1) / 2.21 s (#2); Vancouver (near end) 24.68 s / 13.34 s → 2.31 s (#1) / 2.43 s (#2).

## Status 2026-12-02

The rest of this note is the record of 2026-12-01. These points changed since, and a line saying "superseded" below points back here:

- **The engine follows the app.** The sidebar no longer sends a default engine (`DEFAULT_CITE_ENGINE` in `cite-client.ts` is now `undefined`). Zinc formats with the engine chosen in Settings > Citations: citeproc-rs (the default), citeproc-js, or Hayagriva, in which case documents use citeproc-rs (`CiteRuntime::set_document_engine`). The browser connector's server on port 23119 and the API on port 23120 share that one runtime (test `both_servers_share_the_apps_citation_engine` in `zn-services`). The add-in's `citeEngine` page setting still overrides it, and there is still no control for it in the sidebar's settings panel. The MCP tool `format_bibliography` (`zinc-gpui --mcp-stdio`) formats with citeproc-rs.
- **citeproc-rs keeps a session per document** (`citeproc::ZincDocSession`, `cite_session.rs`), like citeproc-js. It no longer re-formats the whole document on every edit. A Vancouver insert at the start in a kept session took 67 ms in pure Rust when measured (test `rs_session_edit_timings` in `rs_session_timing.rs`, which prints the times).
- **Page-numbered articles lose their URL.** Like Zotero with "Include URLs of paper articles in references" off, `csl_convert.rs` drops `URL` and `accessed` from a journal, magazine or newspaper article that has pages, so styles do not print "[Internet] ... Available from".
- **Delayed updates.** The sidebar has an "Automatically update citations" setting (stored as `delayCitationUpdates`, the inverse), as in Zotero. When it is off, a new or edited citation is formatted on its own and drawn with a dashed underline until the user clicks Refresh all, and the first such edit writes "Bibliography is not up to date. Click Refresh in Zinc to update it." into the bibliography. When updates in a document are slow, the sidebar offers to turn automatic updates off for that document.
- **Real Word has run.** The suites listed in [Testing](../developer-guide/testing.md#word-with-real-word) drive a hidden Word, one per suite: the core flow, Track Changes and notes, tracked edits, ibid. and citations inside tables (`word-e2e-coverage.test.ts`), the Word MCP server, and a comparison with Zotero's own formatter. In that comparison all 84 checked outputs (citations and reference-list entries in APA, Vancouver, IEEE, Chicago notes, OSCOLA and Nature) matched exactly, with both citeproc-rs and citeproc-js (`word-e2e-identical.test.ts`). Track Changes that is locked (Review > Track Changes > Lock Tracking) makes the add-in refuse every change to the citations and say why. The Office.js add-in has the same Track Changes handling in code. Its unit tests use fakes of Office.js, and the real-Word suites drive the COM add-in only.
- **Speed.** Measured on one machine in a hidden Word, on a document with 200 citations from 120 items (`word-e2e-timing.test.ts`). Each cell is the total time before and after this work. Zinc's own formatting is a small part with citeproc-rs (APA open + refresh: 0.2 s of 4.8 s, against 1.6 s with citeproc-js); the rest is Word. The Word-side changes: fewer Word calls when writing citations, and a fix for a just-inserted citation that could stay "..." after the refresh.

  | Style | Action | citeproc-rs | citeproc-js |
  | --- | --- | --- | --- |
  | APA | open + refresh | 10.6 s -> 4.8 s | 14.6 s -> 8.3 s |
  | APA | change style (to Vancouver and back) | 40.5 s -> 19.9 s | 55.9 s -> 31.5 s |
  | APA | insert one citation at the start | 5.7 s -> 2.7 s | 6.4 s -> 7.4 s |
  | Vancouver | open + refresh | 8.0 s -> 4.7 s | 10.5 s -> 6.2 s |
  | Vancouver | change style (to APA and back) | 37.5 s -> 24.3 s | 59.0 s -> 31.4 s |
  | Vancouver | insert one citation at the start | 13.7 s -> 9.0 s | 24.6 s -> 12.8 s |

  Two slow spots remain: APA with one very large cluster in citeproc-rs, and Vancouver insert at the start, where Word needs 8.5 s of the 9.0 s because renumbering rewrites every citation.
- **Superseded below:** the default-engine constant and "chosen by the user" (Choosing the engine, Parity), "citeproc-rs re-formats the whole document on every edit" (Parity point 2; its numbers come from `zinc-cite-bench` in pure Rust, not from Word), the 96-test table (the count of 2026-12-01; not re-run), and "None of this has run in real Word yet" (Needs a real-Word run).
- **Not offered yet.** LibreOffice and Google Docs do not use any of this today: Settings > Integrations lists LibreOffice as Planned and Google Docs is not available. The formatter panel in Settings already names them among the apps that use the chosen formatter.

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

Formatting needs Zinc's engine, not its window.
- **COM add-in and LibreOffice sidebar** (`ZincProcess.cs`): when nothing listens on the API port, they start `zinc-gpui --serve --on-demand`, which has no window and exits by itself after 15 idle minutes. They look for the port every 20 ms at first and give up after 15 s, or at once when the process exits with an error.
  - **One start at a time.** A mutex for the user's session makes a second click, or the other office program, wait for the start under way. A second engine exits at once, with code 0.
  - **Library.** The add-in passes `--db` with the file it reads itself. Its own "Database path" setting is unknown to Zinc, and the two search for an unsaved library in a different order, so without `--db` they could use different libraries. A missing file is not passed, because Zinc would create an empty library there.
  - **Older Zinc.** `--serve` with an unknown flag exits with code 2. The add-in then starts plain `--serve`, which runs until the app takes over.
  - **Open in Zinc** needs the window. `GET /api/internal/role` tells the app from the engine. The engine answers `/api/ui/reveal` with `ok` but cannot show anything, so the add-in starts the app (which takes over the ports from the engine), waits up to 30 s for the role `app`, and then posts the reveal. An app that is still loading its library keeps the request.
  - **Updates.** While the Windows updater replaces Zinc's files, the add-in starts nothing. A program running from that folder would be stopped, or make the update fail. The app leaves the file `updating` in its settings folder before it starts the updater (`zn-updater/src/update_marker.rs`). The add-in waits up to 30 s for it to go, then says that Zinc is being updated. A file older than 5 minutes is ignored.
  - **Tests.** `word/start-test` runs this against a stand-in for `zinc-gpui.exe`, without Word.
- **Office.js add-in:** says Zinc cannot be reached.
- **Website demo:** runs without an app, so `local-cite.ts` stands in for the API in the page. Only `demo-host.ts` and the tests import it. The bundles Word loads contain no citeproc.

## Choosing the engine

The sidebar sends `engine` when it opens a document. The default is citeproc-rs, chosen by the user (2026-12-01) to match the app, where it is also the default. A `citeEngine` setting of `"citeproc-js"` picks Zotero's own engine instead; both add-ins let the sidebar save that setting. There is no control for it in the sidebar's settings panel yet.

_Superseded 2026-12-02: the sidebar names an engine only when the `citeEngine` setting overrides it. Otherwise Zinc uses the engine chosen in Settings > Citations (see Status 2026-12-02)._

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

   _Superseded 2026-12-02: citeproc-rs now keeps a session per document and no longer re-formats the whole document on every edit. See Status 2026-12-02 for the times in Word._
3. The suite covers the add-in's behaviour, not a corpus of styles.

The default is one constant (`DEFAULT_CITE_ENGINE` in `cite-client.ts`).

_Superseded 2026-12-02: `DEFAULT_CITE_ENGINE` is now `undefined`, which means "the engine chosen in Zinc's settings"._

## Testing

- **`word/sidebar`:** `bun check && bun test`. The suite formats through the in-page stand-in. With `ZN_CITE_API=<url>` it formats through a real Zinc, and `ZN_CITE_ENGINE=citeproc-rs` picks the engine for that run. Two servers can provide the URL:
  - the real `ServicesManager` on a throwaway library (citeproc-js on QuickJS):
    `cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-services --test extension_sync_e2e -- --ignored word_integration_coverage::serve_for_word_sidebar_tests --nocapture`
  - `zinc-cite-api --port 0` from `zn-bench` (citeproc-js on V8, as in the app; use it for timings).
- **`word/officejs`:** `bun test` covers `cite.document`'s shapes against its fake app.
- **`gpui-rs` `zn-services`, `word_integration_coverage`:** covers the requests the sidebar sends, for both engines: CSL-JSON items, html output, uncited items, entry ids, the `style` action, and an unknown style answering 404.

## Needs a real-Word run

None of this has run in real Word yet. The gated tests (`ZN_WORD_E2E=1`, `word/sidebar/test/word-e2e*.test.ts`) drive Word on screen, so they need the user's go-ahead. They should check:

_Superseded 2026-12-02: the real-Word suites now exist and have run. See Status 2026-12-02 and [Testing](../developer-guide/testing.md#word-with-real-word). They drive the COM add-in. The Office.js add-in (item 4) was tried in Word for Windows on 2026-11-20 (see `word/officejs/README.md`), before the formatting moved to the app; no real-Word suite covers it._

1. Insert, edit and delete citations, refresh, and the bibliography, with the COM add-in against a running Zinc. This includes the first format starting Zinc's engine when Zinc is closed.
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

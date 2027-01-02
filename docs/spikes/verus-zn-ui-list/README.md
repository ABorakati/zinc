# Verus proofs for the item list

A standalone proof about a model of the item list. It does not build Zinc. It covers every
order of writes, searches, sorts and loads that end late, for traces of any length.

Paths start at `gpui-rs/crates/zn-ui-state/src/backend`.

| In the model | In the code |
|---|---|
| `World` | the library: row versions, whose file or note it is, and what each query lists |
| `Begin` | `begin_list_load`, `begin_typed_search`, `items_changed`, `hide_items`, `reload_changed*`, `reload_items_async_or_sync` (`list_load.rs`, `filter_query.rs`, `../backend.rs`) |
| `Start` | `start_filter_query` |
| `known_rows`, `known_rows_are_of_use` | the same (`list_load.rs`) |
| `ReadParents`, `ReadKeys`, `ReadRows`, `ReadFirst` | `read_what_changed`, `parents_of`, `run_items_query` (`filter_query.rs`) |
| `Finish` | `apply_list_load`, `in_order`, `show_ranked_rows`, `rows_were_read` (`list_load.rs`) |
| `SearchKeys`, `SearchRows`, `SearchFinish` | `run_hybrid_semantic_search`, `outdate_semantic_search`, `show_semantic_results` |
| `Look` | `search_semantically_again` in `poll_service_events` (`../backend.rs`) |
| `ReadPage`, `ShowPage`, `HydrationEnds` | `load_remaining_rows`, `drain_bg_hydration` (`list_load.rs`) |

Each step of a load reads the library at another moment, and other writes can come in between.

## Proven

- D1 `an_outdated_result_never_replaces_a_newer_one`, `one_result_is_awaited`: what reaches the
  screen is what was asked for last. This also holds between a list load and a semantic search,
  which have two counters (`generation` and `query_gen`).
- D2 `the_list_is_what_the_library_says`: when nothing is pending and the list was told of each
  write, it has the same papers in the same order, as they are now. This covers rows kept
  in memory and behind a search. Until the list is told, only rows that the write touched are
  old (`only_untold_rows_are_old`).
- D3 `a_deleted_paper_does_not_come_back`: not even for a moment, whatever had read it before.
  `an_undone_delete_comes_back`: after the undo it is there again, as it is now.
- D4 `kept_rows_fit`, `what_a_load_shows_fits`, `then_every_row_is_read_again`: rows are kept only
  for the same library and fields. After an unknown change (`ChangedItems::Any`) none is.
- `pages_always_follow`: the branch `out_of_step` of `drain_bg_hydration` is never reached.

`one_morning` shows with a concrete trace that the assumptions of D2 can be met.

## Wrong rules

Section E sets one rule to a wrong one and proves that the list then ends up wrong, with nothing
pending. Most of them also show that the same history ends well with the real rules.

| Rule in `real()` | Without it | Fails when it is `false` |
|---|---|---|
| `keeps_changed` | E1: a paper that changed behind a search is shown as it was | `sound_after_finish` |
| `checks_turn` | E2: the order that was taken back, or the whole list instead of the results | `sound_after_finish`, `sound_after_search` |
| `heeds_any` | E3: old rows after a sync | `sound_when_built` |
| `asks_fields` | E4: a new column stays empty | `sound_when_built` |
| `asks_library` | E5: rows that were read for another library | `sound_when_built` |
| `searches_again` | E7, E8: see below | `sound_after_begin` |

To see Verus reject one, set it to `false` in `real()` and run the file. CI checks the
counterexamples of section E, not these changed copies.

E6 and E9 are about callers. E6: erasing a note must name its paper, as `delete_permanently` does.
E9: `items_changed` needs a load after it.

## Faults that the proof found

All were in the code and are fixed by "fix(list): keep semantic results up to date":

- E7: `reload_all_sync` and the other reloads without a `Context` left a running semantic search
  alone. Its old rows were shown, and could stay in the whole list after the search was cleared.
- E8: such a reload within the pause after typing ended the semantic search before it began.
- E9: `store_translator_attachment` told the list of a new file without a load.
- Found while comparing, not by the model: switching semantic search off while it ran, or
  when it had found nothing, changed the query without a load.

## Assumed

- Every write is told, with the keys it touched, and a load begins in the same step. A write names
  an item, or a file or note of it, and also the item that a file or note leaves. Two callers
  tell without a load. `find_and_attach_pdfs` reloads everything at its end. "Not duplicates"
  (`duplicates_merge.rs`) changes nothing that a row shows.
- Every change of the view, text, order or filters begins a load.
- Reading succeeds. When a query fails, the code keeps the rows on screen.
- A query lists no key twice, and keys are unique over all libraries (`items.key`). So E5 is a second
  safeguard.
- The window goes on calling `poll_service_events`. Counters do not wrap around.
- The Rust code does what the model does. That is tested, see below.

## Where the model differs from the code

- Fields are a set. The code compares them in their order, so it reads again more often.
- A row is read in one step. The code reads creators and tags with further queries. A write
  between them is told later, like one between two steps.
- The keys of search results are read in one step. The code finds them and then sorts them with a
  second query (`SearchScope::sort`).
- Filters of saved searches and the search syntax are built with the request, not on the thread.
- The model restarts the hydration at any time. The code does so when the library changed.
- `reload_changed` without background reads raises `query_gen` twice, the model once.

## Not in the model

- Sorting by plugin columns (`sort_loaded_items_by_plugin_columns`), groups, the selection, files
  and notes of open items, the sidebar, and citation keys (`citation_keys_changed`).
- The semantic index and the full-text index. A paper that is indexed after the search is not found
  by it until the next one.
- Switching semantic search off, and the browser's own hydration (`spawn_wasm_hydration_if_needed`).
- That loads end, and how soon.
- A scroll position kept by key. It was left out: a lemma about it would say nothing about the list.

## Tests of the link to the code

In `gpui-rs/crates/zn-ui-tests/tests/list_scrollbar.rs`:

- `what_was_read_before_a_change_never_replaces_it`: D1 and D3, with a change after each number of steps.
- `what_changes_behind_a_search_is_shown_after_it`: D2 and E1, in each kind of search.
- `after_each_action_the_list_is_what_the_library_says`: D2, compared with a full reload.
- `delete_and_undo_work_in_each_kind_of_search`: D3.
- `the_results_of_a_search_can_be_sorted`: another order of the results.
- `a_semantic_search_survives_every_reload`: E7 after the search has ended, E8, and switching it off.
- `an_edited_note_leaves_the_results_of_a_search`, `deleting_a_note_sorts_by_the_number_of_notes_again`:
  a change of a note reaches its paper (`parents_of`).

`several_found_items_go_to_a_chooser_and_page_attachments_are_saved_with_the_chosen_ones` in
`add_items_full.rs` covers the simple case of E9. No test has a load or search in flight for E7 and
E9, and none erases a note behind a search (E6).

## Run

Use the Verus release and Rust toolchain that `.github/workflows/verify.yml` pins (job `verus`).

```
verus docs/spikes/verus-zn-ui-list/item_list.rs
```

# word/shared

Shared TypeScript utilities used by both Word add-ins (`word/sidebar` and `word/officejs`).

| File | What it is |
| --- | --- |
| `src/api-types.ts` | Item and search types |
| `src/venue.ts` | Venue display text for an item |
| `src/entity.ts` | `codePointChar`, a safe code point to character helper |
| `src/search.ts` | Query parser for add-in library search |
| `src/cite/{csl,docfields,docformat,types,name-particles}.ts` | Clean-room item-to-CSL conversion, field codes, style helpers, and name-particle parsing |
| `src/schema-data/schema.json` | Minimal Zinc item schema (mirrors `core/native/crates/zn-base/schema/schema.json`) |
| `src/native.ts` | Stub native bridge |
| `fixtures/cite/` | CSL style and locale files used by add-in tests |

Document citation formatting runs in Rust via `citeproc-rs` (through Zinc's `/api/cite/document*` endpoint, or via `zn_cite_runtime.wasm` in standalone/demo mode).

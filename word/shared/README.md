# word/shared

Code used by both Word add-ins (`word/sidebar` and `word/officejs`). It replaces their imports from `core/src`, which is the
deprecated TypeScript core.

| File | What it is | Copied from |
| --- | --- | --- |
| `src/api-types.ts` | item and search types | `core/src/api-types.ts` |
| `src/venue.ts` | the "venue" text of an item | `core/src/venue.ts` |
| `src/entity.ts` | `codePointChar`, a safe code point to character | `core/src/entity.ts` |
| `src/search.ts` | `parseQuery` only | `core/src/search.ts` |
| `src/cite/{csl,docfields,docformat,types,name-particles}.ts`, `src/cite/citeproc.d.ts` | item to CSL, field codes, document formatting | `core/src/cite/` |
| `src/zotero-db/{mapping,zotero-date}.ts`, `src/import/resolve-files.ts`, `src/schema-data/schema.json` | what `csl.ts` needs | the same paths in `core/src/` |
| `src/native.ts` | stub: the add-ins never use the native addon | trimmed from `core/src/native.ts` |
| `fixtures/cite/` | CSL style and locale files the add-in tests use | `core/test/cite/fixtures/` |

`bun install --frozen-lockfile` here installs `citeproc`, which `src/cite/docformat.ts` imports.

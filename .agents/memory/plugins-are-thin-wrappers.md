---
name: plugins-are-thin-wrappers
description: Word, Office.js and LibreOffice plugins should be thin wrappers that connect to Zinc's Citation Manager; citation logic lives in Zinc (Rust)
metadata:
  node_type: memory
  type: project
  modified: 2026-12-25T00:00:00.000Z
---

The maintainer's words (2026-12-25): "my vision for the plugins is so they are thin wrappers that connect to the citation manager", "so that individual plugins do not need maintenance".

**How to apply:** a word processor plugin takes a snapshot of the document, sends it with the user's action, applies the edit plan it gets back, and reports the cursor. Reading fields, comparing, formatting and deciding what changes belong in Zinc, once, in Rust, in a form that Word (COM), Office.js and LibreOffice can all use. Do not add citation rules to a plugin. An installed plugin must keep working when Zinc changes: a small fixed set of general operations, a protocol version, and texts that come from Zinc. Moving the sidebar's own interface into the Citation Manager window is a separate decision for the maintainer.

**It already exists for three programs:** Google Docs, LibreOffice and WordCraft use `core/native/crates/zn-zport/src/integration.rs` (`IntegrationState`: neutral commands, field codes, hand edits, notes, bibliography, preferences) through `zn-services` and the Citation Manager window. Make Word another client of it. The Word sidebar's own TypeScript logic (`word/sidebar/src/app.ts`) is the second home that should go away over time.

**Why it is also faster:** Word answers one COM call at a time, so few calls and all other work in Rust is the fast design. See [[word-insert-slower-than-zotero]].

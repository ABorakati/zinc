---
name: dev-build-folder
description: C:/dev/zinc-dev always holds the one newest working dev build of main, with test programs and a test library
metadata:
  node_type: memory
  type: project
  modified: 2026-12-25T00:00:00.000Z
---

The owner asked for this on 2026-12-25: one folder with the latest dev build, older ones deleted, the latest never deleted. Read `C:/dev/zinc-dev/README.md` before using it.

**How to apply:** use `current/` as the "before" version, as a test server or for test data instead of building `main`. After a merge to `main`, run `bun C:/dev/zinc-dev/update.ts --new` when nobody is timing anything. Never clean the folder in a disk clean-up, and never let a dev build open a real library.

**Without `ZN_AUTOMATION=1`** an optimised build started from anywhere registers itself with Windows in place of the installed Zinc. Even with it, Zinc opens ports 23119 and 23116 unless `zotero-next-gpui/zotero-compat.json` inside `ZN_CONFIG_DIR` turns them off.

**Whether Zinc opened** cannot be read from its log at once: the last line stays in memory until the next one. Look for the window.

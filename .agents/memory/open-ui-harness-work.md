---
name: open-ui-harness-work
description: "Open items after making the packaged app the default UI harness (Nov 2026): note scenarios block the UI pass record, fuzz timeouts"
metadata:
  node_type: memory
  type: project
  originSessionId: 460da6fb-d510-4c11-aae9-1647385df55b
  modified: 2026-11-23T16:52:12.698Z
---

State on 2026-11-23: `audit-medium-low` was fast-forwarded into `main` (5f27acc, pushed). GPUIX fork branch `richtext-editor` pushed to `zn` (ABorakati/gpuix) up to f5a78ae. The main checkout's `gpui-ui/node_modules/@gpuix/native-win32-x64-msvc/gpuix-native.win32-x64-msvc.node` is that fork build (sha256 02ca3d2fa310…); the previous file is kept beside it as `.node.before-rtl8`. A `bun install` that restores the npm addon undoes this.

Open:
- The 5 in-process note scenarios (item.ui.ts, `inProcessOnly: NOTE_EDITOR_ONLY`) fail locally: with the fork addon the item pane does not jump to its section (scrollToItem). CI's npm addon passes them. Until they pass, a full default run writes no `out/package-aot/ui-pass.json`, so `scripts/release.ts` refuses a Windows installer (or needs `--skip-ui-gate`).
- `src/wasmplugins/ui/malformed.test.ts`: two fast-check fuzz tests take ~10 s against the 5 s limit on this machine.
- Upstream GPUIX 0ce4f41 ("read bounds and window size from the last painted frame", fixes Windows issue #125) was cherry-picked (fork aabf08d) and reverted (6b7a3f3, both local, unpushed): with it, a click on the multi-selection pane's "Tag name…" field focused nothing, so the two "tag added to / removed from all" scenarios failed every run. Reads no longer force a frame and getAutomationTree no longer invalidates; taking it needs the app/harness adapted (forceRender in test/ui/backend.ts, app.ts, maybe itempane/kit.tsx Picker) first.
- Bun 1.4.5 + npm patch bumps merged to main (ab1e8bf); full UI run on it matched the baseline.
- Last full default run: 400 passed, 5 failed (the notes above), 6 known bugs; packaged app ran 340, all passing; no timeouts at the default --jobs.

**Why:** the user said to stop and keep a note of what is left.
**How to apply:** start from these items when the user returns to the UI harness or the release gate. Related: [[test-real-app-before-release]]

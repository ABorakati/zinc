---
name: test-small-merge-small
description: Iterate with the tests of the changed part only; full real-Word suites once before merging; merge in small pieces
metadata:
  node_type: memory
  type: feedback
  modified: 2026-12-25T00:00:00.000Z
---

The Word speed-up of 2026-12-25 took far too long: every small change was followed by all real-Word suites (over 10 minutes), and findings that were not part of the task were added before the merge.

**Why:** the user asked for a faster way to iterate and test.

**How to apply:**
- While working, run only the tests of the changed part (`bun test <file> -t "<name>"`, `cargo nextest run -p <crate> -E 'test(...)'`). Run all real-Word suites once, right before merging.
- Test citation decisions in Rust (`zn-zport` integration tests with a stand-in word processor: seconds). Real Word is for undo, tracked changes, formatting and speed.
- Do not run several copies of Word at once: it is not faster (see `word/sidebar/test/run-word-e2e.ts`).
- Merge in small pieces. Only possible data loss or damage to the user's settings holds up a merge; list everything else for the user.
- Tests must put back every Office setting they change (`harness-user.json` in `word/harness/Program.cs`), because Word shares its settings with the user's own Word.
- Do not run both whole workspaces locally before a merge: GitHub runs them on three systems. Locally, run the changed crates once, and never widen a passed round (stated 2026-12-28). `three_way` samples its faults; the nightly run (`fuzz-nightly.yml`, `sync-faults`) tries every point and new random histories.

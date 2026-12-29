---
name: small-ui-changes-fast
description: Make small interface changes directly in a preview program, never through several agents that build at once
metadata:
  node_type: memory
  type: feedback
  modified: 2026-12-29T20:20:00.000Z
---

The owner said on 2026-12-29: "making minor changes to the ui and iterating seems far too slow".

**Why it was slow:** three agents built at the same time on a laptop with 32 GB. Free memory fell to 2 GB, the processor was at 100%, and builds waited for each other's lock. Each agent also started its own rust-analyzer (5.8 GB together). The same sidebar change takes about 10 seconds to compile alone.

**How to apply:**
- A small change (text, spacing, colour, one control): the main session edits it itself, builds only the `preview` example of the crate (`zn-chat-ui/examples/preview.rs`), and looks at the picture. No agent, no app build, no full tests until the look is right.
- Agents are for large, separate jobs. At most one of them builds at a time.
- Run a crate's tests once at the end of a round, and the app build once before the live check.
- Stop leftover `rust-analyzer` processes of agents when memory is short.

---
name: test-in-parallel-on-github
description: Agents test with scripts/quick-test.ts on GitHub machines, not with local builds
metadata:
  node_type: memory
  type: feedback
  modified: 2026-12-30T13:45:00.000Z
---

The owner said on 2026-12-30: "iteration speed is super slo", "we are not building and testing quickly across parrallel agents".
Cause: the agents shared one laptop, and a build lock that the coordinator had added made them queue (9 minutes for one test).

**How to apply:**
- Agents run `bun scripts/quick-test.ts -p <crate> [filter]` in their own jj workspace. Each run has its own Linux machine and
  the shared Forge store. They build nothing locally.
- Local builds are for one person at a time: the app to look at, the chat preview program, and Windows-only code.
- No build lock between workspaces, and no whole-crate or `check` pipelines in an agent's brief: the full runs do that once.
- Never use the mold linker with Forge: it keeps unused imports such as `renameat` in proc-macros, Forge then calls them
  impure and stores no crate that uses them. `forge build --explain-misses` shows the reason. Without mold the quick tests
  of `zn-chat-ui` went from 160 s to 87 s.
- A contributor who rebases many pull requests at once fills GitHub's limit of about 20 machines, and quick tests then wait.

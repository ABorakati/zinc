---
name: work-on-main
description: Zinc work goes straight onto main; do not create or use feature branches unless the user says so
metadata:
  node_type: memory
  type: feedback
  originSessionId: 460da6fb-d510-4c11-aae9-1647385df55b
  modified: 2026-11-23T16:52:06.948Z
---

Commit Zinc work directly to `main` (and push it when the user asks to push or merge). Do not create or work on feature branches unless the user explicitly tells you to.

**Why:** the user said "do not work on branches unless I tell you" (2026-11-23), after I put the dependency bumps on a `deps-bump` branch and then needed a separate merge step.
**How to apply:** start work from an up-to-date `main`; when a session runs in a worktree on another branch, ask or move to `main` rather than cutting a new branch. This overrides the default "branch first when on the default branch" habit. Related: [[open-ui-harness-work]]

---
name: use-gemini-neon-subagents
description: "Delegate subagent work to Gemini 4 Neon through the Antigravity CLI (agy), not Claude subagents"
metadata:
  node_type: memory
  type: feedback
  originSessionId: 3167e1ad-cc68-4bcc-bd15-8182231d3569
  modified: 2026-12-01T18:31:23.672Z
---

For delegated/subagent work, use Gemini 4 Neon via Google's Antigravity CLI (`agy`) instead of spawning Claude subagents (stated 2026-12-01).

**Why:** the user's explicit preference for future work.

**How to apply:**
- `agy` 1.5.13 is installed at `%LOCALAPPDATA%\agy\bin\agy` and signed in (OAuth). Neon models: `gemini-4-neon-low|medium|high|xhigh` (check `agy models` if names change).
- With the plugin `agy@antigravity-cc` installed (user runs `/plugin marketplace add simplybychris/antigravity-plugin-cc`, `/plugin install agy@antigravity-cc`, `/reload-plugins`), delegate through the `agy:runner` subagent or `/agy:delegate --model …`.
- Without the plugin, call it directly in Bash: `agy -p --model gemini-4-neon-high "<task brief>"` (long jobs with `run_in_background`).
- Pick the level by difficulty (high for implementation, medium or low for mechanical edits). Same rules as other subagents in this repo: disjoint files, no concurrent cargo on one target dir (see [[open-ui-harness-work]]).
- Headless `agy -p` denies any tool needing a permission prompt and then stops with "no output produced". Working recipe: `agy -p "<brief>" --model gemini-4-neon-high --mode accept-edits --settings <file with {"permissions":{"allow":["read_file(*)","list_dir(*)","grep_search(*)","find_by_name(*)","view_file(*)","codebase_search(*)"]}}> --print-timeout 0 </dev/null`, and tell the agent in the brief to use only file tools, never shell commands (so it cannot run cargo/git; the main session builds and tests). Give each agent its own git worktree when its files could leak into a build in progress.
- The user wants to watch agents in the Claude app's background tasks pane: run them with `run_in_background` and `--output-format stream-json`, letting the output go to the task (not redirected to a file), so each step shows live; save a copy with `tee` if the final text is needed.

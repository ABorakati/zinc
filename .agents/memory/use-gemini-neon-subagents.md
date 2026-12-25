---
name: use-gemini-neon-subagents
description: "Delegate subagent work to Gemini 4 Neon through the Antigravity CLI (agy), not Claude subagents"
metadata:
  node_type: memory
  type: feedback
  originSessionId: 3167e1ad-cc68-4bcc-bd15-8182231d3569
  modified: 2026-12-05T20:00:00.000Z
---

**Restored 2026-12-05:** Neon is usable again. Call it only through the Antigravity harness (Paseo's `antigravity` provider `antigravity/gemini-4-neon`, which runs the unmodified `agy` CLI on the host, or `agy` directly); never through `omp/antigravity-cli/*` or any proxy harness. Always spawn subagents via Paseo (`mcp_paseo_create_agent`) for visibility (see `spawn-subagents-via-paseo.md`). It was suspended from 2026-12-02 to 2026-12-05 after the ban described below.

For delegated/subagent work, use Gemini 4 Neon via Google's Antigravity CLI (`agy`) instead of spawning Claude subagents (stated 2026-12-01; again on 2026-12-25: "replace sonnet with neon"). Do not start Sonnet agents unless the user names Sonnet for that task.

**Why:** the user's explicit preference for future work.

**How to apply:**
- **Only ever run the unmodified `agy` CLI itself**: `agy -p ...` from a shell, the `agy:runner` plugin, or Paseo's `antigravity` provider ("Antigravity CLI on your host", provider id `antigravity/gemini-4-neon`, mode `full-access` for unattended work; the preferred route since 2026-12-05, so the user can watch each agent in Paseo). Antigravity then runs its own agent loop, prompt and tools, which the Antigravity Terms (clause 6, updated 2026-12-01) permit.
- **Never pick an Antigravity model inside another harness**: no omp `antigravity-cli/*` or `google-antigravity/*` models, and no Paseo agent with provider `omp/antigravity-cli/...`. Those run the other harness's loop, prompt and tools through Antigravity, which clause 6(b) bans as a "raw model proxy". Never patch or reword prompts to get past an Antigravity 429. On 2026-12-02 the user's Antigravity access was disabled after exactly that (omp provider + a prompt-rewording extension). Each account gets one appeal, and a second ban is permanent.
- `agy` 1.5.13 is installed at `%LOCALAPPDATA%\agy\bin\agy` and signed in (OAuth). Neon models: `gemini-4-neon-low|medium|high|xhigh` (check `agy models` if names change).
- With the plugin `agy@antigravity-cc` installed (user runs `/plugin marketplace add simplybychris/antigravity-plugin-cc`, `/plugin install agy@antigravity-cc`, `/reload-plugins`), delegate through the `agy:runner` subagent or `/agy:delegate --model …`.
- Without the plugin, call it directly in Bash: `agy --model gemini-4-neon-high -p "<task brief>"` (`-p` takes the prompt as its value, so put `--model` before it; long jobs with `run_in_background`).
- Pick the level by difficulty (high for implementation, medium or low for mechanical edits). Same rules as other subagents in this repo: disjoint files, no concurrent cargo on one target dir (see [[open-ui-harness-work]]).
- Headless `agy -p` denies any tool needing a permission prompt and then stops with "no output produced". Working recipe: `agy --model gemini-4-neon-high --mode accept-edits --settings <file with {"permissions":{"allow":["read_file(*)","list_dir(*)","grep_search(*)","find_by_name(*)","view_file(*)","codebase_search(*)"]}}> --print-timeout 0 -p "<brief>" </dev/null`, and tell the agent in the brief to use only file tools, never shell commands (so it cannot run cargo/git; the main session builds and tests). Give each agent its own git worktree when its files could leak into a build in progress.
- The user wants to watch agents in the Claude app's background tasks pane: run them with `run_in_background` and `--output-format stream-json`, letting the output go to the task (not redirected to a file), so each step shows live; save a copy with `tee` if the final text is needed.

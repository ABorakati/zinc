---
name: spawn-subagents-via-paseo
description: "Always spawn subagents via Paseo (mcp_paseo_create_agent) for visibility, never hidden built-in subagent tools"
metadata:
  node_type: memory
  type: feedback
  modified: 2026-12-10T17:38:00.000Z
---

Always spawn subagents through Paseo (`mcp_paseo_create_agent` / Paseo MCP) instead of hidden harness-internal subagent tools (such as `invoke_subagent`).

**Why:** The user watches active subagents, their progress, and their logs directly in the Paseo UI. Internal subagent tools hide delegated work from Paseo.

**How to apply:**
- Whenever delegating research, implementation, or review to subagents, call `mcp_paseo_create_agent` (defaulting to the current workspace so they appear as your subagents in Paseo) with `notifyOnFinish: true`.
- For Gemini 4 Neon subagents, use Paseo's `antigravity` provider (`provider: "antigravity/gemini-4-neon"`, `settings: { modeId: "full-access", thinkingOptionId: "high" }`), which runs the unmodified `agy` CLI on the host. Never use `omp/antigravity-cli/...` (banned by Antigravity Terms clause 6(b)).
- For Claude subagents, use `omp/anthropic/claude-sonnet-5-5` (or `omp/anthropic/claude-opus-5-5`) with `modeId: "full"`.
- Same repo safety rules apply: disjoint file ownership, never run concurrent `cargo` against the same `--target-dir`, and never run `git`/`jj` inside subagents unless explicitly assigned an isolated worktree.

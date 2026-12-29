# Research Chat (`research-chat@zinc.example`)

Optional Zinc WASM plugin (`world = "plugin-ui"`, `language = "rust"`) for source-scoped research workflows:

- Compare selected library sources across shared criteria (`compare-sources`)
- Synthesize findings across selected sources (`synthesize-sources`)
- Ask a focused question over selected sources (`ask-sources`)
- Stage immutable save-as-note proposals (`stage-note-proposal`) for explicit user approval — never writes directly to the library

## Security Model

- Manifest declares **only** `library.read` (no `library.write`, no `net`, no `fs`, no `shell`, no `clipboard`, no `secrets`, no `mcp.expose`).
- Uses `zinc:plugin/research@0.1.0`, which is **deny-by-default**: arbitrary plugins receive `permission-denied("research.workflow")` unless the app controller explicitly authorizes their plugin id.
- No executable paths, CLI flags, environment variables, profile directories, tokens, or raw secrets cross the boundary. `preferred-agent` is a validated advisory slug (`claude-code`, `codex`, `antigravity`).

## App Controller Integration Interface

In `zn-wasm-runtime`:

1. Implement `ResearchWorkflowBridge` (`Send + Sync`):
   - `capabilities(&self) -> ResearchBridgeCapabilities`
   - `run_workflow(&self, plugin_id: &str, request: &ResearchWorkflowRequest) -> Result<ResearchWorkflowResult, ResearchBridgeError>`
   - `stage_note_proposal(&self, plugin_id: &str, library_id: u32, proposal: &ResearchNoteProposal) -> Result<ResearchNoteProposal, ResearchBridgeError>`
2. Wire it on `PluginHostRuntime`:
   - `runtime.set_research_workflow_bridge(Some(bridge));`
   - `runtime.authorize_research_plugin("research-chat@zinc.example");`
   - `runtime.revoke_research_plugin("research-chat@zinc.example");`
3. In `stage_note_proposal`, stage into `zn-chat-broker` (`ProposalAction::AddNote`) and return `status = ResearchProposalStatus::PendingApproval` with the broker-assigned `proposal_id` and `digest`.

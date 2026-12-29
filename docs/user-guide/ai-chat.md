# AI Chat

AI Chat is an optional sidebar in Zinc's desktop app that answers questions about your papers, with links straight to the passages, figures, tables and notes it cites. It is off until you turn it on.

AI Chat is only in the desktop app (Windows, Linux and macOS), not in the browser edition. If you want an external assistant to connect to your library when Zinc is closed, use [MCP for AI agents](mcp.md) or the [command line](command-line.md) instead.

![AI Chat answering a question with clickable citations beside a paper](../screenshots/ai-chat-answer-light.png)

## Turning it on

AI Chat stays off until you enable it in one of three places:

- Step 4 (**AI**) of [First run](first-run.md).
- **Settings > Integrations > AI Research Chat (optional)**.
- The **AI Chat** button in the bottom status bar, then **Turn on AI Chat**.

While it is off, Zinc starts no assistant and sends nothing over the network.

## Supported assistants

AI Chat works with an assistant you already have installed on your computer, using the sign-in you already have there:

- **Claude Code** (`claude`)
- **Codex** (`codex`)
- **Antigravity** (`agy`)
- **Another assistant** that speaks the Agent Client Protocol: click **Add another assistant…**, then enter a name, the command and any arguments, and click **Add**.

Zinc never reads, asks for or stores passwords, API keys or login tokens.

![Choosing an assistant in the AI Chat sidebar](../screenshots/ai-chat-setup-light.png)

## Connecting and add-ons

Open the **AI Chat** sidebar, then pick an assistant under **Choose an assistant**:

- **Antigravity** speaks the protocol natively and needs no add-on. Click **Connect**.
- **Claude Code** and **Codex** need a small official add-on to connect. Next to the assistant you will see **Needs an add-on**. Click **Install add-on** (or **Set up by hand** for manual steps).

When you click **Install add-on**, Zinc first checks what is needed without downloading any package, then lists:

- the exact files and versions it will fetch from `registry.npmjs.org`,
- each file's size and the total download size,
- the folder where they will be kept (`ai-chat-addons` inside Zinc's data folder; see [Folders](first-run.md#folders)).

If neither **Node.js 22+** nor **Bun 1.5+** is installed on your computer, Zinc adds a private copy of **Bun** to that list to run the add-on. It is used only by Zinc.

Nothing downloads until you click **Download and install**. Each file is checked against the SHA-512 checksum that npm lists for it, and nothing is installed if a checksum does not match.

### Honest limits on add-ons

- The checksum catches a damaged or altered download. It does not check whether a new version published by the add-on's makers is trustworthy.
- There is no update or remove button in Zinc yet. To remove an add-on, close Zinc and delete the `ai-chat-addons` folder inside Zinc's data folder.

## Choosing what it reads

Click the scope chip below the message box (or the **+** button inside it) to open **Papers to read**. Choose one of four scopes:

- **Selected papers**: the items currently selected in your library.
- **Open PDF**: the paper open in the active reader tab.
- **Current collection**: all papers in the open collection.
- **Whole library**: everything in the active library.

The assistant can read the paper's text, figures, tables, highlights, metadata and your notes within that scope. Turn off **Send titles** in **Papers to read** if you do not want paper titles sent in the opening context, or click **Clear** to clear the current selection scope.

## Citations and links

Answers include inline citation links to exact lines, figures, tables, pages and notes inside the papers in scope.

- **Hover** a citation link to preview the quoted text or caption directly from Zinc's copy of the paper.
- **Click** a citation link to jump to that line, figure or table in the PDF reader or Reading view.

## Ask AI in the reader

When AI Chat is turned on, **Ask AI** appears on selected text, annotations, figures and tables in both the PDF view and the Reading view of the [PDF reader](reader.md).

![Using Ask AI on selected text in the reader](../screenshots/ai-chat-ask-light.png)

Clicking **Ask AI** adds the quoted passage with its location to the message box and focuses it. It sends nothing by itself, so you can write your question or add more quotes first.

## Suggested edits and approvals

Click the permission icon inside the message box (or toggle **Allow suggested edits** in **Chat settings**) to switch between:

- **Suggest edits**: the assistant can propose tags, field updates, notes and highlights.
- **Read only**: the assistant can only read; it cannot propose changes.

Proposed edits wait in a chip above the message box. Click it to review each change, then click **Approve** or **Reject**. Nothing changes in your library until you approve it. If an item changed after the proposal was made, Zinc marks it stale and offers **Review again** instead of overwriting your edit.

## Privacy and safety

- **Your text goes to the assistant's provider.** The text of the papers, figures, tables and notes you let the assistant read is sent to that assistant's provider under your own account with them.
- **No sandbox around the assistant.** The assistant is a separate program installed on your computer. It runs with your own user permissions, not in a Zinc sandbox.
- **The first time you use an assistant**, Zinc shows a **Privacy and permissions** notice explaining this. Click **Continue** to proceed. You can reopen it at any time from **Chat settings > Privacy notice**, or clear your acknowledgement with **Reset notice**.
- **Answers can be wrong.** Check the linked passages, figures and tables before citing a claim.

## Common problems

- **Not installed.** Zinc did not find the assistant's command (`claude`, `codex` or `agy`) on your `PATH`. Install the assistant and sign in with it first, then click **Refresh assistants** in **Chat settings**.
- **Needs an add-on.** Claude Code and Codex need their official add-on before Zinc can connect. Click **Install add-on** on the assistant's card, or click **Set up by hand** to install it yourself.
- **You've hit your usage limit.** The message comes from the assistant's provider under your account. Wait until the limit resets, switch to another assistant or model, or check your plan with the provider.

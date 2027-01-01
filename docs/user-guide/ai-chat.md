# AI Chat

AI Chat is an optional sidebar in Zinc's desktop app. It answers questions about your library, with links straight to the passages, figures, tables and notes it cites, and can do what outside assistants do over [MCP](mcp.md), with your approval for every change it makes with Zinc's tools ([what that does not cover](#what-approval-does-not-cover)). It is off until you turn it on.

AI Chat is only in the desktop app (Windows, Linux and macOS), not in the browser edition. If you want an external assistant to connect to your library when Zinc is closed, use [MCP for AI agents](mcp.md) or the [command line](command-line.md) instead.

![AI Chat answering a question with clickable citations beside a paper](../screenshots/ai-chat-answer-light.png)

## Turning it on

AI Chat stays off until you turn it on in one of two places:

- Step 4 (**AI**) of [First run](first-run.md).
- **Settings > AI > AI Chat**.

An **AI Chat** button then appears in the bottom status bar. While AI Chat is off, the button is hidden, no assistant starts and nothing is sent over the network.

## Supported assistants

AI Chat works with an assistant that runs on your computer, using your own account with it:

- **Claude Code**, **Codex**, **Antigravity**, **OpenCode** and **Oh My Pi** are listed when Zinc finds them on your computer. OpenCode can also be installed from the list below.
- **Other assistants**: click **Add assistant…** to search a public list of assistants that work with Zinc, then click **Install**, or **Add** for one that is already on your computer. Zinc gets the list from the internet only when you open it.
- **Not in the list?** Click **Add it by its command** at the end of the list.

To remove an assistant you added from the list, open **Chat settings** and click **Remove**.

![Choosing an assistant in the AI Chat sidebar](../screenshots/ai-chat-setup-light.png)

## Connecting, add-ons and signing in

Open the **AI Chat** sidebar, then pick an assistant under **Choose an assistant**:

- **Ready**: click **Connect**.
- **Needs setup**: Claude Code and Codex need a small official add-on. Click **Set up**.

You do this once. The next time you open the chat, Zinc connects to the assistant you used last. To use another one, pick it from the menu in the message box.

Before anything is downloaded, Zinc lists:

- the exact files and versions, and the site they come from,
- each file's size and the total,
- the folder where they will be kept (`ai-chat-addons` inside Zinc's data folder; see [Folders](first-run.md#folders)).

If an add-on needs it and neither **Node.js 22+** nor **Bun 1.5+** is installed on your computer, Zinc adds a private copy of **Bun** to that list. It is used only by Zinc.

Nothing downloads until you click **Download and install**. Each file is checked against the checksum its publisher lists, and nothing is installed if one does not match.

### Signing in

If the assistant is not signed in, Zinc shows its sign-in choices in place of the message box. Pick one and finish in the browser or window that opens. A question you already asked is sent when you are signed in.

You sign in with the assistant's provider, not with Zinc. Zinc never reads or stores your password, API key or login token.

**OpenCode** and **Oh My Pi** use the accounts you set up in them:

- **OpenCode:** run `opencode auth login` in a terminal, then start a new chat. Without an account it offers its free models.
- **Oh My Pi:** run `omp` in a terminal, type `/login` to sign in and `/model` to pick a model, then start a new chat. Zinc says so when it has no model.

### OpenCode and Oh My Pi ask first

On their own, these two can write files without asking, and OpenCode also runs commands. Zinc starts them so that they ask before they change files or run commands, and shows **Asks first** in the message box. What you allow them with **Always allow** is remembered by them. In Oh My Pi, a tool that you set to `allow` yourself still runs without asking, and once you allow it to start helper agents, what they do is not asked about. In OpenCode, a permission that your configuration gives to one of its agents still applies. A command you added yourself under **Add it by its command** is started exactly as you wrote it.

Zinc gives OpenCode these rules in the `OPENCODE_CONFIG_CONTENT` environment variable. If you set that variable yourself, what you put in it is not used in Zinc's chats: put those settings in OpenCode's configuration file instead.

### Limits of add-ons

- The checksum catches a damaged or altered download. It does not tell you whether a new version published by the add-on's makers can be trusted.
- To remove the add-on of Claude Code or Codex, close Zinc and delete its folder inside `ai-chat-addons`.

## Several chats

Click **+** at the top of the sidebar to open another chat. Each chat has its own conversation and its own assistant, so one can work while you ask in another. With two or more chats, they are shown as tabs at the top of the sidebar, named after your first question. A question mark on a tab means that its assistant waits for your answer.

- **A chat as a tab of the window:** drag it from the sidebar to the tabs at the top, or click **Open as a tab**. Like any other tab, you can drag it to the side of the window to have it beside a paper.
- **Back to the sidebar:** drag the tab onto the sidebar or onto **AI Chat** in the status bar, or click **Move to the sidebar**.
- **Closing a chat** ends its assistant. Until you close Zinc, you can bring back the last few chats like closed tabs, with **Ctrl+Shift+T** (**Cmd+Shift+T** on a Mac). Later you find them under [Previous chats](#previous-chats).

Every open chat runs a program of its own on your computer, which takes memory. Close the chats you no longer need.

## Previous chats

Click **Previous chats** (the clock) at the top of AI Chat to see your earlier chats with the connected assistant. Type in the field at the top to search their titles; what was said in them is not searched. Click a chat to open it again. You see what was said, and the assistant remembers it, so you can go on. Attachments and the steps in between are not shown again.

The assistant keeps these chats on your computer, not Zinc. That means:

- You see only the chats you started in Zinc, and at first only those with the connected assistant. Click **Show chats of all assistants** to add the others. Zinc then starts each assistant you have used in AI Chat for a moment to ask for its chats, which can take a few seconds. A logo shows which assistant a chat belongs to, and the chat opens with that one.
- How long they are kept is up to the assistant. Claude Code deletes chats after 30 days unless you change that in its settings.
- It works with assistants that can list and open their chats, such as Claude Code, Codex, Antigravity and Oh My Pi. For others, Zinc says that it is not possible. An assistant may not give its chats a name; they are then shown as **Untitled chat**.
- To delete a chat, point at it, click the bin and then **Delete this chat?**. The assistant then deletes it for good. Without a bin, the assistant cannot delete chats from Zinc.

An old chat that you open again can use your library as it is now, and as far as you allow it now.

## Mode, model and other settings

The assistant decides which settings it offers, such as its **mode** (how much it asks before it acts), its **model** and how long it **thinks**. Zinc shows them as small buttons under the message box, each with an icon and the current value. The assistant's button shows its logo, and the model's button shows the logo of the model's maker when Zinc knows it. Click a button to see the choices, with what each one does, and pick one. In a narrow sidebar some buttons show only their icon; hold the pointer over it to read the value. Speed and other settings of the model are in the model's menu.

**Chat settings** has a menu or a switch for every setting of the assistant, also those without a button.

You can change a setting while the assistant answers. If it does not accept the change, Zinc says so and keeps showing the value in use.

Zinc remembers what you picked for each assistant, also a mode in which it asks nothing (such as Bypass permissions or Full access), and sets it again in your next chat and after a restart, if the assistant still offers it. So such a mode stays on until you pick another one. If the assistant does not answer within a few seconds, the chat opens without waiting and says that not all your settings were restored. The mode is always shown under the message box, in a warning colour for the modes Zinc knows to switch off all questions. A mode without the colour is not necessarily safe: read its description.

The mode is the assistant's own. Whatever it is set to, Zinc still asks before the assistant changes your library with Zinc's tools. The assistant may have other ways to reach it: see [what approval does not cover](#what-approval-does-not-cover).

## What it can read

The assistant can search your **whole library**: papers, full text, figures, tables, highlights, details, collections, tags and notes.

- **Hidden text** in a PDF, such as white letters on white paper, can be written to steer an assistant, for example to praise the paper. When the assistant reads a PDF, Zinc leaves it out and tells it on which pages it is. The search and the stored full text do not check this, for example in text taken over from Zotero, so be careful with papers you do not trust.
- **Long documents** are read up to 2,000 pages. For a longer one, the assistant is told which pages are missing.
- **Tables** are often read with their rows and columns, but not all. Where Zinc cannot read one with certainty, the assistant is told to look at its picture.

To keep it to some papers, open **Chat settings**, choose **Only what I choose** under **What the assistant can read**, and pick **This collection**, **Selected papers** or **Open PDF**. The message box then shows what the chat is limited to, with a link to change it.

### Adding something to a question

The message box shows what goes along with your question. Click the **x** on an item to leave it out.

- **Selected papers and the open PDF** are added by themselves, and so is text you highlight in the reader.
- **Papers**: drag them from the list onto the chat, or right-click them and choose **Add to AI Chat**.
- **Files and images**: use the paperclip, drop them on the chat, or paste an image.

### Asking while the assistant works

Press **Enter** while the assistant connects or answers, and your question waits above the message box. It is sent when the answer is finished. Several questions are sent one after another.

- **Send now** gives a waiting question to the assistant at once. Claude Code and Codex take it into the running answer, so you can change its direction. Other assistants are stopped first and get the question next.
- **×** removes a waiting question.
- **Stop** ends the answer, and the waiting questions stay. They go on after the next question you send.

### Ready-made prompts

[Plugins](plugins.md) can bring ready-made prompts, such as "Summary in five points". When you have such a plugin, a button with a puzzle piece appears under the message box; in a narrow chat, the prompts are in the paperclip's menu. The menu shows which plugin each prompt is from.

Picking a prompt adds its text after what you have already written. Nothing is sent until you press **Send**, so you can read and change it first. Some prompts are about your papers and stay grey until you select, open or attach one.

The plugin does not see your question or the answer, and it is not told which prompt you pick.

## Citations and links

Answers include inline citation links to exact lines, figures, tables, pages and notes in your library.

- **Hover** a citation link to preview the quoted text or caption directly from Zinc's copy of the paper.
- **Click** a citation link to jump to that line, figure or table in the PDF reader or Reading view.

## Formulas, diagrams and interactive answers

Besides text, an answer can contain:

- **Diagrams** such as flowcharts and timelines. Move the mouse over one to open it larger or to copy its source.
- **Formulas**, drawn in the text or on their own line. Copying one gives you its LaTeX.
- **Tables, charts, cards of your papers and choices.** Click a column heading to sort a table. Use the copy button to copy the data of a table or chart. Picking a choice only puts text in the message box; you send it yourself.

Ask for one, for example "draw the study design as a flowchart".

![An AI Chat answer with a formula, a flowchart and a chart](../screenshots/ai-chat-rich-light.png)

![An AI Chat answer with a sortable table of papers and choices to pick from](../screenshots/ai-chat-cards-light.png)

## Reading answers aloud

Point at a finished answer and click **Read aloud** under it. **Pause**, **Resume** and **Stop** take its place while it reads. Nothing is sent to the assistant for this.

Zinc reads the answer as it reads a paper, with your [Read Aloud](read-aloud.md) speed and choices for formulas and citations. Addresses of web pages are said as "link", code is announced and left out, a small table is read row by row, and of a large one you hear its size and column names.

The answer is read with your Read Aloud voice. Under **Chat settings > Voice for reading answers aloud** you can choose **System voice** or **My server** (an OpenAI-compatible server you set up for Read Aloud) instead. An online voice sends the text to its provider and may cost money.

Only one thing speaks at a time: starting a paper stops the answer, and the other way round. **New chat**, closing the chat and turning AI Chat off stop it too.

### Read with explanations

Answers with a table, a formula or code also offer **Read with explanations**: a model first puts them into plain sentences, then Zinc reads the result. This sends the answer to the model and uses your allowance.

## A model for pictures and explanations

By default the chat's own model looks at page pictures and explains answers. Under **Chat settings > Model for pictures and explanations** you can choose another assistant and model for both, for example a cheaper one, or one that can see pictures when the chat's cannot. Only assistants whose privacy notice you accepted are offered; Zinc starts the chosen one briefly to list its models.

It works in a session of its own, so the pictures do not fill the chat: the chat gets a written description of the pages. That session has none of Zinc's tools, starts in an empty folder in the most careful mode, and Zinc refuses its permission requests; the assistant's own settings may still let it use tools of its own. If it cannot take pictures, or fails, the chat says so.

## Having a paper read to you

Ask in the chat, for example "read me the abstract" or "read the methods section aloud". The assistant has Zinc open the PDF and start [Read Aloud](read-aloud.md) there, with your Read Aloud voice and its highlighting. A named section stops at its end. The reading bar of the reader pauses and stops it, as do the chat's **Stop** and **New chat**.

The assistant can start reading only while it answers your message, once for each message. If your voice is an online one that may cost money (OpenAI, Azure, Speechify, or a server that is not on your computer or network, or that has a key), Zinc asks you first, once in each conversation.

## Looking at pages as pictures

For scanned pages with no text, and for layout, figures or formulas the text does not give, the assistant can look at pages of a PDF as pictures. The chat then says which, such as "Looked at pages 1–12 of 30".

Pictures use much more of your allowance with the assistant's provider than text: about 1,800 tokens a page for Claude. So Zinc asks first before the assistant looks at more than 15 pages of a paper for one question, and again after 60. **Allow** covers that paper and those pages, for that question only. If you say no, the assistant answers from what it has. An assistant that cannot take pictures is told so.

## Ask AI in the reader

When AI Chat is turned on, **Ask AI** appears on selected text, annotations, figures and tables in both the PDF view and the Reading view of the [PDF reader](reader.md).

![Using Ask AI on selected text in the reader](../screenshots/ai-chat-ask-light.png)

Clicking **Ask AI** adds the quoted passage with its location to the message box and focuses it. It sends nothing by itself, so you can write your question or add more quotes first.

## Changes and approvals

You can ask for changes, such as "add the tag *reviewed* to these papers" or "save this comparison as a note". Zinc shows each change with its details above the message box:

- **Allow** makes the change.
- **Don't allow** skips it and tells the assistant.
- **Allow all** appears when several changes wait and none of them removes or replaces something.

The buttons that say yes work only after the question has been in its place for a moment without typing, so you cannot agree by accident. **Don't allow** works at once. Dialogs, menus and messages of [plugins](plugins.md) wait until the questions in the chat are answered, so that none of them can cover a question.

Zinc's tools change nothing until you allow it, except for [AI notes](mcp.md#ai-notes) in your own library: the assistant writes its own notes without asking. In a group library, AI Chat asks you, because everyone in the group will see the file. When it tells Zinc about a new or changed file, a line in the chat says so. To stop the assistant from asking for changes with them at all, turn off **Allow suggested edits** in **Chat settings**, or click the pencil in the message box.

![A change suggested in AI Chat, waiting for Allow or Don't allow](../screenshots/ai-chat-approve-light.png)

In a chat limited to some papers, changes are suggested as edits that you **Approve** or **Reject**. If a paper changed in the meantime, Zinc offers **Review again** instead of overwriting your edit.

### Tools from plugins

[Plugins](plugins.md#tools-for-ai-agents) can bring tools for assistants. The chat gets the tools of a plugin only when you turn on **Settings > AI > Tools from plugins > Offer in AI Chat** for it, and only in a chat about your whole library in which **Allow suggested edits** is on. Start a new chat after you turn it on.

Before **every** use Zinc shows **Run a plugin tool?** with the name and id of the plugin, the tool, and everything that is sent to it. **Run once** runs it this one time. **Allow all** never includes a plugin's tool, and what the plugin says about its own tool, such as that it only reads, does not skip the question.

Zinc cannot check what a plugin does with what it gets. The plugin has the permissions you gave it when you installed it. Its answer goes to your assistant as text, at most 32,000 characters.

If you turn the switch off, or the plugin is updated or restarted while the question waits, the tool does not run.

### What approval does not cover

The question above is asked for Zinc's own tools in the chat. The assistant is also a program on your computer, with your user permissions. If it can run commands or use other tools, it can reach your library in other ways. Zinc asks you in two of them:

- **The [`zinc` command](command-line.md).** When the assistant uses it to change something, Zinc shows **Let the assistant change your library?** with what the command would do. Commands that only read do not ask, commands added by plugins always do, and nothing is asked when you run the command yourself.
- **The local address for Zotero tools.** Every program needs [your permission](zotero-plugins.md#programs-that-want-to-change-your-library) to change your library there.

**An assistant can get around these questions.** Zinc recognises the assistant's `zinc` command by a mark it leaves in the assistant's environment and, on Linux and macOS, by the programs that started the command. An assistant that removes the mark and starts the command in another way is not asked. It can also use [some Zinc MCP servers you added to it yourself](#zinc-servers-you-added-to-an-assistant), save papers through the address of the browser button, or change the library's files. The questions are for assistants that behave normally.

What stands in the way of the rest is the assistant's own permission questions. A mode that never asks, such as **Bypass permissions** or **Full access**, removes them, and other modes may let some commands through. **Allow suggested edits** and **Only what I choose** limit Zinc's tools, not these other ways. Use a mode that asks, read what it asks, and keep a backup of your library.

### Zinc servers you added to an assistant

You may have [connected an assistant to Zinc](mcp.md) to use it outside the chat, for example in a terminal. In AI Chat the assistant does not need that connection, and through it, it could change your library without Zinc asking. So Zinc keeps the assistant off it in its chats, as far as the assistant allows. Your assistant's settings files are not changed, the connection works as before outside the chat, and other servers you added stay available.

| Assistant | A server that starts Zinc (`--mcp-stdio`) | A server at Zinc's address (`http://127.0.0.1:23120/mcp`) |
| --- | --- | --- |
| Claude Code | Blocked | Blocked |
| Codex | Blocked | Blocked |
| OpenCode | Blocked | Blocked if it is named `zinc` or `zinc-http`, as in this guide |
| Antigravity | Blocked. The **Add** button in **Settings > AI** sets up this kind | **Not blocked.** Zinc 0.9.7 and earlier set up this kind: press **Add to Antigravity** once more to replace it |
| Oh My Pi | Not used in a chat, unless you listed it under `mcp.acpServers`; then usually blocked | The same, but then **not blocked** |
| Others | Blocked if the assistant passes its environment variables on to its servers | **Not blocked** |

To close the rest too, turn off **Settings > AI > Let other AI apps use your library**. AI Chat keeps working. The Word add-in's own [MCP server](mcp.md#word-mcp) is not Zinc's library server and is not blocked here.

For Codex, Zinc asks it for its list of servers (`codex mcp list`) at the start of a chat. This needs the `codex` program on your computer.

## Questions from the assistant

Some assistants stop to ask you something, such as which of two ways to go on. The question appears above the message box, with the assistant's name.

- When there is one question with one choice, a click on an option answers at once. Otherwise fill in the fields and click **Send**. Fields marked * are required.
- You can always answer in your own words. Where the question has only fixed options, click **Write your own answer**. Zinc then declines the question and sends your words as your next message.
- **Dismiss** closes the question without an answer.

Questions that wait for you are answered one after another. **Stop**, **New chat** and closing the connection dismiss them all. The question and your answer stay in the conversation. Zinc does not pass on questions that ask for a password or a key.

A request to use a tool shows every choice the assistant offers.

## Keyboard and copying

- While the chat has the focus, keys act on the chat and not on the list or the PDF.
- **Escape** closes an open page or menu.
- **Tab** moves to the buttons under the message box, **Enter** opens a menu, the arrow keys move in it and **Enter** picks.
- In a question, **Tab** and the arrow keys move, **Space** chooses, **Enter** sends and **Escape** dismisses.
- Select text in an answer and press **Ctrl+C** (**Cmd+C** on a Mac), or use the copy button under a message.

## Privacy and safety

- **Your text goes to the assistant's provider.** The text of the papers, figures, tables and notes you let the assistant read is sent to that assistant's provider under your own account with them.
- **No sandbox around the assistant.** The assistant is a separate program installed on your computer. It runs with your own user permissions, not in a Zinc sandbox. See [what approval does not cover](#what-approval-does-not-cover).
- **The first time you use an assistant**, Zinc shows a **Privacy and permissions** notice explaining this. Select an assistant, then click **Accept**. You can reopen it at any time from **Chat settings > Privacy notice**, or clear your acknowledgement with **Reset notice**.
- **Answers can be wrong.** Check the linked passages, figures and tables before citing a claim.

## Common problems

- **An assistant is missing.** Install it, then click **Refresh assistants** in **Chat settings**, or look for it under **Add assistant…**. If it is installed, type the folder of its program in **Chat settings** and click **Add folder**.
- **Zinc uses the wrong program.** **Chat settings** shows which program Zinc found for each assistant. If you have several, add the folder of the right one: Zinc looks in your folders first, also for Node.js.
- **Needs setup.** Claude Code and Codex need their official add-on before Zinc can connect. Click **Set up**. To install it yourself, open **Chat settings** and click **Set up by hand**.
- **You've hit your usage limit.** The message comes from the assistant's provider under your account. Wait until the limit resets, switch to another assistant or model, or check your plan with the provider.

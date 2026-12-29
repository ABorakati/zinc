# Zinc documentation

Zinc is a native, Zotero-compatible reference manager for Windows, Linux and macOS. It opens a Zotero library, reads PDFs, adds items from the web, cites into Word, LibreOffice and WordCraft, and works with existing Zotero plugins over Zotero's own local ports.

These pages are plain Markdown. Browse `docs/` on GitHub, or run the documentation site locally (see [Viewing these docs](#viewing-these-docs)).

## Where to start

| You want to | Read |
| --- | --- |
| Install the app | [Install](user-guide/install.md), then [First run](user-guide/first-run.md) |
| Learn the library | [Library basics](user-guide/library.md), [Adding items](user-guide/adding-items.md) |
| Read and annotate PDFs | [The PDF reader](user-guide/reader.md) |
| Cite in Word, LibreOffice, WordCraft or export references | [Citations](user-guide/citations.md), [Word add-in](user-guide/word.md), [Existing Zotero plugins & tools](user-guide/zotero-plugins.md), [Better BibTeX](user-guide/better-bibtex.md) |
| Sync with Zotero | [Sync](user-guide/sync.md) |
| Ask questions about your papers | [AI Chat](user-guide/ai-chat.md) (optional sidebar) |
| Let an AI agent use your library | [MCP for AI agents](user-guide/mcp.md) |
| Fix a problem | [Troubleshooting and FAQ](user-guide/troubleshooting.md) |
| Build or change the app | [Developer guide](developer-guide/README.md) |

## Contents

- [User guide](user-guide/README.md)
- [Developer guide](developer-guide/README.md)

## Viewing these docs

- On the website: <https://aborakati.github.io/zinc/>. It shows these pages with search and dark mode.
- On GitHub: open the `docs/` folder. Links are relative and Mermaid diagrams render in place.
- Locally, with search and dark mode: from the repository root run `bun run docs:dev` (live reload) or `bun run docs:preview` (a production build), then open the address it prints. The site lives in `website/` and reads `docs/` directly, so there is one copy of every page. Only Bun is needed.
- To check for broken links without serving: `bun run docs:build`. The build fails on a relative link to a page that does not exist.

## Writing docs

- A page is a Markdown file under `docs/`. Its first line is `# Title`; the title becomes the page title, so no front matter is needed.
- Link to other pages with relative links such as `[Sync](sync.md#files)`. Do not link outside `docs/`.
- Put screenshots in `docs/screenshots/` and embed them with a relative path, for example `![Library](../screenshots/library-cards-light.png)`.
- Diagrams are Mermaid fences.
- A new page also needs an entry in the sidebar list in `website/plugins/docs-nav.mjs`.
- The site's home, Features, Compare and Download pages (`website/src/pages/`) read their benchmark tables, feature lists and comparison grid from the repository README at build time (`website/src/lib/readme.ts`). Edit the README, not the pages, to change those; keep its headings, since the pages look them up by name.

# Developer guide

How Zinc is built, tested and released.

- [Architecture](architecture.md): the pieces, the ports, and how they talk
- [Building from source](building.md), including [Linux and macOS](building.md#linux-and-macos)
- [Testing](testing.md): `bun test`, fuzzing, headless screenshots, CI
- [Database and migrations](database.md), including how to add a migration
- [The core HTTP API](http-api.md)
- [Zotero port compatibility & background daemon](zotero-port-compat.md): ports 23119 & 23116, Local Web API v3, LibreOffice/WordCraft TCP protocol, `--serve` daemon and system tray
- [The translators runtime](translators.md)
- [Releasing](releasing.md): what a release builds, the checklist, update feeds and signing
- [Releasing the browser extension](extension-release.md): the workflow, the extension id, store uploads
- [WASM plugins](wasm-plugins/README.md): the plugin system's design, [writing a plugin](wasm-plugins/writing-a-plugin.md), and [agent skills for plugin authors](wasm-plugins/agent-skills.md)
- [Translating Zinc](translating-zinc.md): data-only UI language packs, plurals, right-to-left layout, and contributing a translation (from the next version)
- [Contributing](contributing.md)

The repository root keeps `CONTRIBUTING.md` (GitHub links to it from pull requests). It holds the short version and points here.

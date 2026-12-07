# Developer guide

How Zinc is built, tested and released.

- [Architecture](architecture.md): the pieces, the ports, and how they talk
- [Building from source](building.md), including [Linux and macOS](building.md#linux-and-macos)
- [Testing](testing.md): `bun test`, fuzzing, headless screenshots, CI
- [Database and migrations](database.md), including how to add a migration
- [The core HTTP API](http-api.md)
- [Zotero port compatibility & background daemon](zotero-port-compat.md): ports 23119 & 23116, Local Web API v3, LibreOffice/WordCraft TCP protocol, `--serve` daemon and system tray
- [The translators runtime](translators.md)
- [Releasing](releasing.md): installer, update feed, signing hooks, AppImage and disk image
- [Releasing the browser extension](extension-release.md): the connector's two zips, the workflow, store updates
- [WASM plugins](wasm-plugins/README.md): the plugin system's design, [writing a plugin](wasm-plugins/writing-a-plugin.md), and [agent skills for plugin authors](wasm-plugins/agent-skills.md)
- [Contributing](contributing.md)

The repository root keeps `CONTRIBUTING.md` (GitHub links to it from pull requests). It holds the short version and points here.

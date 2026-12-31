# reading-prompts (JavaScript / QuickJS)

Three ready-made questions for AI Chat. They appear in a menu at the message box. Choosing one adds its text to what you are writing, and you send it.

| Extension point | Where in the code |
|---|---|
| `chat.set-prompts` | `lifecycle.startup` |

Two of the prompts use the papers that go with the message (`{title}`, `{titles}`, `{count}`), so they can be chosen only when a paper is selected, open or attached.

Permissions: none. Needs Zinc 0.10.0 or later. Build: `bun plugin-api/sdk/js/scripts/build.ts plugin-api/samples/reading-prompts`.
The guide is [`chat.md`](../../../docs/developer-guide/wasm-plugins/chat.md).

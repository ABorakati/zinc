# Chinese Title (QuickJS)

Preview a Simplified Chinese title for one English paper. Choose **生成中文题名…** on the item's context menu. Edit the suggestion and choose **保存到 Extra**, or cancel. The first line of Extra becomes `中文题名：…`. Existing lines follow unchanged. The bibliographic title is never patched. Show the **Extra** column to browse translations. To undo, remove just the added line.

## Setup

This desktop sample uses a local Ollama installation with the `qwen2.5:7b` model. Make sure that model is installed and the local server is listening on 127.0.0.1 port 11434. Only use a local server you trust. No server starts automatically. The plugin sends the selected title with a fixed instruction and model options. No PDF, abstract, other fields or library identifiers are sent. The library may sync Extra according to your Zinc settings.

From the Zinc repository root, with the plugin kit dependencies installed:

```sh
bun test plugin-api/samples/chinese-title
bun plugin-api/samples/test.ts --only chinese-title
bun plugin-api/sdk/js/scripts/build.ts plugin-api/samples/chinese-title --out /tmp/zinc-chinese-title
```

Install the output folder or an archive containing its manifest and Wasm module. On Zinc 0.9.3 for macOS use **Settings → Plugins → Manage Plugins → Install Plugin…** so the permission prompt appears. Check the library read/write permissions and enable **Connect to http://127.0.0.1:11434** if you trust that local service. The direct Settings installer can leave the network grant off. Try a copy of your library first.

In the Classic view, look under **More** in the item context menu if the command is not in the first group. Right-click a column heading and enable **Extra** to see saved titles.

## Scope and limits

- Runs only on an explicit single selection. Skips attachments, notes, recognized translation markers, titles containing CJK characters and explicit non-English language tags. With no language tag, the model decides whether a Latin-script title is English. Check the result before saving.
- Rejects multiline, empty, non-Chinese, bidi direction mark and zero-width character suggestions. No automatic retries. If the record changed during review, start again.
- Zinc limits each menu command call to 5 s (`UI_CALL_DEADLINE_MS`), and the plugin API has no background HTTP request that reports back via an event yet. The request uses a 4500 ms timeout so it fails cleanly inside that limit instead of disabling the plugin. If Ollama takes longer to load `qwen2.5:7b` on first use, pre-load it (for example `ollama run qwen2.5:7b` or set `OLLAMA_KEEP_ALIVE`) before running the command.
- Uses the SDK dialog and the library's expected-modification check. Tests exercise SDK dialog events with mocked host imports and a seeded set of 5,000 input cases. The sample runner exercises the compiled component and a throwaway library with a stubbed model response. Neither command starts Ollama or the desktop app.

# youtube-extractor (Rust)

A clean-room, dual-licensed (`MIT OR Apache-2.0`) sample WASM `web-extractor` plugin demonstrating Zinc's `zinc:plugin/web-extractor@0.1.0` interface (`plugin-extractor` world).

It requires **zero host permissions** (`permissions.capabilities = []`): Zinc passes the page URL and HTML snapshot over a strict data-only ABI, and the plugin returns a Zotero-compatible `videoRecording` item.

| Feature | Where in the code |
|---|---|
| `web-extractor.detect` | `detect_video`, `Plugin::detect_web` |
| `web-extractor.extract` | `extract_video`, `Plugin::extract_web` |
| URL detection (`/watch?v=...`, `/shorts/<id>`, `youtu.be/<id>`) | `parse_youtube_video_id` |
| Metadata layering (`ytInitialPlayerResponse` → Schema.org `VideoObject` microdata/JSON-LD → OpenGraph/HTML) | `extract_youtube_metadata` |
| ISO-8601 duration (`PT3M33S` → `3:33`, `PT1H02M05S` → `1:02:05`) | `format_iso8601_duration`, `format_seconds` |

World: `plugin-extractor` (Cargo feature `extractor`).
Permissions: none (`permissions.capabilities = []`).

## Test on host

```bash
cargo test --offline --manifest-path plugin-api/samples/youtube-extractor/Cargo.toml
```

## Build the WASM component

Install the `wasm32-wasip2` target once (`rustup target add wasm32-wasip2`), then build either directly with Cargo or via `tools/plugin-kit`:

```bash
# Direct Cargo build
cargo build --manifest-path plugin-api/samples/youtube-extractor/Cargo.toml --target wasm32-wasip2 --release

# Or build a loadable folder (plugin.wasm + manifest.json with pinned sha256)
bun tools/plugin-kit/scripts/build-plugin.ts plugin-api/samples/youtube-extractor
```

## Pack as a `.zplugin` archive

```bash
bun .agents/skills/zinc-plugin-create/scripts/pack.ts plugin-api/samples/youtube-extractor/dist
```

## Validate `manifest.json`

```bash
bun -e '
import { validateManifest } from "./tools/plugin-kit/src/validate.ts";
const m = await Bun.file("plugin-api/samples/youtube-extractor/manifest.json").json();
const issues = validateManifest(m);
if (issues.length) { console.error(issues); process.exit(1); }
console.log("manifest valid:", m.id);
'
```

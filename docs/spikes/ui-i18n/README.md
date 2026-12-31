# UI Internationalisation (`ui-i18n`) Design

## Scope and Invariants

Translate Zinc's GPUI user interface (menus, buttons, dialogs, Settings, tooltips, status text, empty states, and accessibility labels) across Windows, macOS, Linux, and WebAssembly (`zn-gpui-web`), with first-class right-to-left (RTL) layout and non-Latin script support. Never translate user library data: reference metadata, notes, PDF text, tags, collection names, file paths, citations, logs, HTTP/MCP/CLI output, or docs. English users must see identical copy, layout, and frame cost; existing English UI tests must remain independent of the host OS locale.

## 1. Catalogue Format and Lookup

**Choice:** A dedicated zero-GPUI leaf crate `zn-i18n` defining a compile-time `#[repr(u16)] enum MsgId` from one canonical English table, backed at runtime by an immutable `Arc<CompiledCatalog>` containing a dense `Box<[CompiledMsg]>` indexed directly by `id as usize`. Shipped and user-installed language packs use flat UTF-8 JSON (`locale/<tag>/ui.json`) matching `zn-base/src/schema_l10n.rs`.

- **Zero frame-time overhead:** Fixed strings compile once on locale load into `SharedText` (`Static(&'static str)` for English/fallback, `Arc<str>` for translated strings). Missing messages slot in the English `&'static str` at load time, so `t(id)` is a single array index with no parsing, no hashing, and no heap allocation.
- **Placeholders & plurals:** Parameterised templates pre-parse once at load time into `SmallVec<[Segment; 4]>` (`Literal` | `ArgIndex`). Cardinal plurals use pure-Rust CLDR rules (~120 LOC, zero deps) supporting all six CLDR categories (`zero`, `one`, `two`, `few`, `many`, `other` — covering Arabic's 6 forms, Slavic languages, English's 2, and Chinese/Japanese/Korean's 1).
- **Fallback chain:** BCP-47 normalisation resolves `zh-Hans-CN` -> `zh-Hans` -> `zh` -> `en` (mapping legacy tags `zh-CN`/`zh-SG` -> `zh-Hans`, `zh-TW`/`zh-HK`/`zh-MO` -> `zh-Hant`, `iw` -> `he`). Missing keys fall back to English individually.
- **Schema & plugin reuse:** The active locale drives `zn_base::schema_l10n` (17 locales of item types, fields, and creator types already embedded) and `zn-wasm-runtime`'s `PluginHostContext::set_locale`. In pseudo-locales (`qps-ploc`, `qps-rtl`), schema labels are also passed through `zn_i18n::pseudolocalize` so item type, field, and creator labels are visibly marked and lengthened alongside catalogue messages.

**Rejected alternatives:**
- **`fluent-bundle`:** Apache-2.0/MIT and WASM-compatible, but adds ~15 crates (~300–450 KB), requires `HashMap<&str>` lookup plus AST traversal on every format call, is `!Sync` by default (`RefCell` memoizer), and accepts cyclic/deep AST constructs that complicate untrusted-pack sandboxing. Note: plugin-local `.ftl` files in `zn-wasm-runtime` remain unchanged.
- **Gettext (`.po`/`.mo`):** `gettext-rs` wraps C `libintl` (non-WASM, LGPL/OS friction). Keying by English source sentences breaks translations on minor copy edits and cannot disambiguate homographs cleanly without ad-hoc context strings.

## 2. Automated Checks

- **Compile-time IDs:** Every UI call takes a `MsgId` variant; typos and removed IDs fail compilation.
- **Pack validation tests (`zn-i18n`):** Every bundled pack is verified through the runtime untrusted-pack validator for unknown IDs, exact placeholder set equality with English (`{name}`, `{count}`), complete plural forms, length bounds, and forbidden control/bidi/link sequences.
- **Hard-coded UI string guard:** A test scans translated UI crate files for hard-coded user-visible string literals (`.child("...")`, `.aria_label("...")`, `button(..., "...")`, `MenuItem::action("...", ...)`) against a checked-in allowlist that can only shrink.
- **Pseudo-locales (`qps-ploc`, `qps-rtl`):** Built-in test locales that expand strings (~40% longer with `[...]` markers and accented letters) and mirror layout in RTL to expose truncation, clipping, and untranslated text in headless screenshot tests.
- **Fuzzing:** The language-pack JSON parser and validator are covered in `zn-ui-tests/tests/fuzz_rust.rs`.

## 3. OS Language Detection and Runtime Switching

- **Ordered preference lists:**
  - **Windows:** `GetUserPreferredUILanguages(MUI_LANGUAGE_NAME)` (`windows-sys`, already in workspace).
  - **macOS:** `CFLocaleCopyPreferredLanguages()` (`core-foundation`, already linked).
  - **Linux:** `LANGUAGE` (colon-separated priority list), then `LC_ALL`, `LC_MESSAGES`, `LANG`, stripping `.UTF-8`/`@modifier` and ignoring `C`/`POSIX`.
  - **Browser (`wasm32`):** `window.navigator().languages()` (falling back to `navigator.language()`).
  - The matcher walks the full list in order and picks the first tag matching an installed pack (via its fallback chain), defaulting to `en`.
- **Test isolation:** `zn-i18n` starts in `en`; only the app entry points (`zn-gpui-app/src/desktop.rs`, `zn-gpui-web/src/lib.rs`) populate OS languages at startup (or honour `ZN_LOCALE`). Headless UI tests never read the host OS locale unless explicitly asked.
- **Default and live switching:** `PersistedPrefs.ui_locale: Option<String>` keeps `None` (no choice saved -> stays in English so machine-translated packs never switch on by themselves) distinct from `Some("system")` (explicitly follow the OS/browser preferred language list, persisted with `#[serde(default)]`). Settings > Appearance places **Language** at the top: `"System language"` first, then installed languages in their own native names, showing `"English"` when nothing was chosen. Switching activates the compiled catalog, updates `ThemeTokens` (`locale`, `dir`, `font_fallbacks`), refreshes native menus, notifies `PluginHostRuntime`, and calls `cx.refresh_windows()` with no restart.

## 4. Right-to-Left (RTL) Layout and Text

**GPUI reality check:** `gpui_windows` (Zinc patch GPUIX 0009), `gpui_platform_apple` (CoreText), and `gpui_renderer_wgpu` (`cosmic-text`/HarfRust) already shape Arabic/Hebrew runs and resolve first-strong paragraph bidi, and `gpui/src/text_system/line.rs` (GPUIX 0008) handles reverse-order RTL decorations. However, GPUI/Taffy has no CSS `direction: rtl` container mode.

**Choice — one shared helper (`zn_ui_theme::rtl`):** `ThemeTokens.dir: Dir` drives a single extension trait `LogicalStyled` and `Dir` methods instead of scattered `if rtl` branches:
- **Layout:** `.flex_row_dir(dir)` (`flex_row` / `flex_row_reverse`), `.ps`/`.pe` (logical padding start/end), `.ms`/`.me` (margin), `.border_s_1`/`.border_e_1`, `.inset_s`/`.inset_e` (splitters, scrollbars, popovers), `.text_start`/`.text_end`.
- **Controls & input:** `dir.directional_icon(name)` flips only directional glyphs (`chevron-left`/`right`, `arrow-left`/`right`, `panel-left`/`right`, `corner-down-left`/`right`) in one table; `dir.drag_delta_x(dx)` negates pane resize drags; `dir.horizontal_nav(key)` maps Left/Right arrows to logical Backward/Forward; `dir.slider_ratio(x, w)` mirrors sliders.
- **Not mirrored (explicit physical LTR):** PDF pages and reader canvas, media/Read-Aloud transport controls, numbers/DOIs/URLs/paths, code/BibTeX, math formulas, and user-authored content (titles, authors, notes, tags), which continues using content-derived `zn_ui_theme::bidi::field_direction` / `auto_bidi`.
- **Argument isolation:** In RTL catalogs, `zn-i18n` wraps interpolated text arguments in Unicode `FSI` (`U+2068`)..`PDI` (`U+2069`) and LTR tokens (numbers, DOIs, hostnames) in `LRI` (`U+2066`)..`PDI` (`U+2069`). Pure-LTR English formatting skips isolates so existing string assertions stay byte-identical.

## 5. Fonts and Scripts

- **Zero bundled CJK fonts:** Keep `NotoSansArabic` (277 KB) and `NotoSansHebrew` (57 KB) already in `gpui-rs/assets/fonts/`; never bundle multi-megabyte CJK fonts.
- **Han variant selection via `FontFallbacks`:** All three desktop backends (`DirectWriteTextSystem`, `AppleTextSystem`, `CosmicTextSystem`) honour GPUI's `TextStyle.font_fallbacks` ahead of OS default fallbacks. `ThemeTokens` computes locale-specific `FontFallbacks` applied on the root view:
  - `zh-Hans`: Windows `Microsoft YaHei UI`, macOS `PingFang SC`, Linux `Noto Sans CJK SC` / `Source Han Sans SC`.
  - `zh-Hant`: Windows `Microsoft JhengHei UI`, macOS `PingFang TC`, Linux `Noto Sans CJK TC`.
  - `ja`: Windows `Yu Gothic UI`, macOS `Hiragino Sans`, Linux `Noto Sans CJK JP`.
  - `ko`: Windows `Malgun Gothic`, macOS `Apple SD Gothic Neo`, Linux `Noto Sans CJK KR`.
  - `ar`/`he`: `Noto Sans Arabic`, `Noto Sans Hebrew` (bundled). `en`: `None` (unchanged).
- **Browser (`wasm32`):** Switch `zn-gpui-web` from `WebPlatform::new(false)` (`CanvasFontFallback::Emoji`) to `WebPlatform::new_with_backend_and_font_fallback(false, WebBackendPreference::Auto, CanvasFontFallback::EmojiAndCjk)`. `gpui_platform_web` already rasterises missing CJK graphemes via HTML5 Canvas 2D using our CSS `FontFallbacks`, adding 0 bytes to the WASM bundle. (Limitation: scripts outside Latin/Arabic/Hebrew/CJK still require either browser Canvas support or on-demand web fonts.)

## 6. Language Packs (Data-Only, Untrusted Input, Security Prompts)

**Choice — minimal `.znplugin` extension:** Add an optional `language_pack` object to `plugin-api/manifest.schema.json` mutually exclusive with `main`. A language pack `.znplugin` ZIP contains only `manifest.json`, `locale/<tag>/ui.json`, and an optional `glossary.json`. The installer **rejects** any language pack containing a `.wasm` file or declaring `main`, `permissions`, `mcp`, `web_extractor`, `document_format`, or `contributes`. Shipped packs (`zh-Hans`, `ar`, marked `review_status: "machine-translated"`) live in `gpui-rs/assets/locales/` and are discovered alongside user-installed packs in the user plugins directory; installing, disabling, or uninstalling a language pack updates the available languages live without restarting.

**Rejected alternative:** A separate `.znlang` archive format would duplicate ZIP extraction, path-traversal guards, install/uninstall UI, and update metadata already built into `zn-wasm-runtime`.

**Untrusted-pack hardening:**
- Hard limits: 512 KiB max catalogue JSON, max 4,096 keys, max 1,024 UTF-8 bytes per string (`<= 4x + 64` bytes of English).
- Forbidden characters: ASCII control chars (except `\n`/`\t` if English uses them), bidi overrides/embeddings/marks/isolates (`U+202A..202E`, `U+2066..2069`, `U+200E`, `U+200F`, `U+061C`, `U+FEFF`; ZWNJ `U+200C` stays allowed for Arabic/Persian).
- No injected links (`http://`, `https://`, `mailto:`, `file://`, `://`, `](`) or HTML tags (`<script`, `<a `) absent from English. Invalid individual strings fall back to English; unknown IDs are ignored so older/newer packs keep working.
- **Security-critical prompts (permissions, approvals, permanent deletion):** Every message shown on approval, permission, pairing, open-program, install/uninstall, add-on install, and permanent-deletion surfaces (titles, bodies, warnings, and all buttons including Cancel/refuse) is tagged `SecurityClass::Critical` and guarded by a source-scanning test: (1) required placeholders (`{host}`, `{name}`, `{count}`) are enforced verbatim; (2) permission prompts always display literal capability IDs (`library.erase`, `net.hosts:*`) and risk colours/icons from host code; (3) `PackTrust::ThirdParty` packs cannot override `SecurityClass::Critical` text (falling back to English), while `PackTrust::BuiltIn` shipped packs can translate them.

## 7. Dates, Numbers, and Sorting

- **Numbers:** `zn_i18n::format_int` / `format_decimal` use locale grouping and decimal separators (English stays `1,234`; Arabic uses Western digits `0-9` wrapped in `LRI` for crisp bibliographic UI). `zn_ui_theme::format_number` delegates to `zn_i18n::format_int`.
- **Dates:** Relative UI timestamps ("5 minutes ago", "Yesterday") use `MsgId` plural templates; absolute UI dates (backups, sync status) use locale date order (`YYYY年M月D日` for `zh-Hans`, `YYYY-MM-DD` / localized format for others, unchanged in `en`). Bibliographic date fields are user data and untouched.
- **Sorting:** SQLite `COLLATE NOCASE` library ordering stays unchanged; UI-only lists (Settings search, language picker) use Unicode case-folding. Full CLDR collation (`icu_collator`, ~2 MB data) is deferred.

## New Dependencies

**None.** All required pieces (`serde`, `serde_json`, `smallvec`, `windows-sys`, `core-foundation`, `web-sys`) are already in `gpui-rs/Cargo.toml` under Apache-2.0-compatible licences.

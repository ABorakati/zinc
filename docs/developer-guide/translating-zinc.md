# Translating Zinc

From the next version, Zinc's user interface can be translated through data-only language packs (`.znplugin`). This guide covers the pack format, plurals, right-to-left layout, protected security texts, building and installing a pack, and contributing a translation to Zinc itself.

## Scope

Translations cover only the application's user interface: menus, buttons, dialogs, settings, tooltips, status messages, empty states and screen-reader labels.

User library data—titles, authors, abstracts, notes, tags, collection names, PDF text, file names and citation output—is never translated by UI language packs. Bibliographic schema labels (item types, field names and creator roles) live separately in `core/native/crates/zn-base/locales/`.

Zinc starts in **English** by default until the user picks a language in **Settings > Appearance > Language** (or chooses **System language**). So far, non-English packs and right-to-left layout have been tested on Linux only.

## Language pack layout

A language pack is a data-only `.znplugin` archive (a standard ZIP file) or unpacked folder with **no `.wasm` code and no permissions**:

```text
lang-fr/
├── manifest.json
└── locale/
    └── fr/
        ├── ui.json
        └── glossary.json   (optional, recommended)
```

### Complete `manifest.json` example

```json
{
  "manifest_version": 1,
  "id": "lang-fr@example.org",
  "name": "French (Zinc UI)",
  "version": "1.0.0",
  "description": "French translation for the Zinc user interface.",
  "zinc": {
    "api_version": "0.1"
  },
  "language_pack": {
    "locale": "fr",
    "native_name": "Français",
    "english_name": "French",
    "direction": "ltr",
    "catalog": "locale/fr/ui.json",
    "glossary": "locale/fr/glossary.json",
    "review_status": "reviewed"
  }
}
```

Fields inside `language_pack` (defined in `plugin-api/manifest.schema.json`):

- `locale` (required): BCP-47 language tag (for example `fr`, `de`, `pt-BR`, `zh-Hans`, `ar`, `he`). Outside packs cannot claim `en` or the test pseudo-locales (`qps-ploc`, `qps-rtl`). If an outside pack targets a language that already ships with Zinc (`zh-Hans` or `ar`), or another pack targets the same language, both are kept side by side in the Language menu (labelled by pack name) and the built-in translation stays active until the user picks the outside pack.
- `native_name` (required): the language's own name shown in **Settings > Appearance > Language**.
- `english_name` (optional): English display name shown as a secondary hint in Settings.
- `direction` (optional): `"ltr"` or `"rtl"`. If omitted, Zinc infers `"rtl"` for Arabic, Hebrew, Persian, Urdu and other RTL scripts, and `"ltr"` otherwise.
- `catalog` (required): relative path inside the package to the JSON catalogue file (must end in `.json` and stay inside the package directory).
- `glossary` (optional): relative path inside the package to a terminology glossary JSON file.
- `review_status` (optional): `"reviewed"` (default) or `"machine-translated"`. Setting `"machine-translated"` displays a review notice under the Language picker when the pack is active.

A language pack manifest must **not** declare `main`, `entry`, `permissions`, `optional_permissions`, `mcp`, `web_extractor`, `document_format`, or `contributes`, and the package must not contain any `.wasm` file.

### Complete `ui.json` example

`ui.json` holds a `locale` tag and a `messages` map from canonical message keys (defined in `gpui-rs/crates/zn-i18n/src/messages.rs`) to translated strings or CLDR plural maps:

```json
{
  "locale": "fr",
  "messages": {
    "menu.file": "Fichier",
    "menu.edit": "Édition",
    "menu.view": "Affichage",
    "menu.tools": "Outils",
    "menu.help": "Aide",
    "menu.edit.undo_action": "Annuler {action}",
    "sidebar.my_library": "Ma bibliothèque",
    "sidebar.trash": "Corbeille",
    "toolbar.search_ellipsis": "Rechercher…",
    "settings.sec.appearance": "Apparence",
    "settings.appearance.language": "Langue",
    "status.items_count": {
      "one": "{total} document",
      "other": "{total} documents"
    }
  }
}
```

### Glossary (`glossary.json`)

Agree on core reference-management terms before translating individual strings. Include a `glossary.json` covering at least these nine terms: `library`, `collection`, `attachment`, `citation`, `sync`, `annotation`, `item`, `tag` and `note`.

```json
{
  "locale": "fr",
  "terms": {
    "library": "bibliothèque",
    "collection": "collection",
    "attachment": "pièce jointe",
    "citation": "citation",
    "sync": "synchronisation",
    "annotation": "annotation",
    "item": "document",
    "tag": "marqueur",
    "note": "note"
  }
}
```

See `gpui-rs/assets/locales/zh-Hans/locale/zh-Hans/glossary.json` and `gpui-rs/assets/locales/ar/locale/ar/glossary.json` for shipped examples.

## Placeholders and plurals

- **Placeholders** use `{name}` syntax (`{count}`, `{total}`, `{action}`, `{query}`). Every placeholder in the English source must appear with the exact same name in the translation; missing or extra placeholders fail validation and that entry falls back to English. Double braces (`{{`, `}}`) produce literal braces.
- **Plurals** accept an object keyed by CLDR cardinal categories (`zero`, `one`, `two`, `few`, `many`, `other`):
  - `other` is always required.
  - Arabic uses all six categories (`zero`, `one`, `two`, `few`, `many`, `other`).
  - English, German, Spanish and French use `one` and `other` (in French, `0` and `1` select `one`).
  - Chinese, Japanese and Korean have one form (`other`), and may also supply a plain string for plural keys.

## Right-to-left (RTL) languages

Setting `"direction": "rtl"` mirrors Zinc's layout automatically through one shared layout helper: panes (sidebar, item list, item pane), rows, padding, borders, directional icons (chevrons and arrows), scrollbars, sliders, drag handles and Left/Right keyboard navigation flip to RTL.

Content that must stay left-to-right stays physical LTR: PDF pages, media controls, numbers, DOIs, URLs, file paths, code and formulas. User-authored fields (titles, authors, notes) derive their direction from their own text.

In RTL catalogues, Zinc automatically wraps interpolated values (such as Latin titles or counts) in Unicode bidi isolates (`FSI`/`PDI` or `LRI`/`PDI`) so mixed-direction sentences stay in order. Do **not** embed manual bidi override or isolate characters (`U+202A..U+202E`, `U+2066..U+2069`, `U+200E`, `U+200F`, `U+061C`) in `ui.json`; the validator rejects them.

## Missing texts and fallback

Any key omitted from `ui.json` (or rejected by the validator) falls back individually to English, never leaving blank labels. Locale matching also walks a BCP-47 fallback chain (for example `zh-Hans-CN` -> `zh-Hans` -> `en`, or `fr-CA` -> `fr` -> `en`). Because unknown keys are ignored safely, a language pack written for an older version of Zinc continues working on newer releases, showing English only for newly added strings.

## Security rules and protected (`Critical`) texts

Outside language packs are treated as untrusted input:

1. **No executable code**: any package containing a `.wasm` file or declaring `main`, `permissions`, `mcp`, `web_extractor`, `document_format` or `contributes` is rejected. A folder copied directly into the plugins directory stays disabled unless installed or switched on in **Settings > Plugins**.
2. **Limits and sanitisation**: `manifest.json` is capped at 64 KiB and `ui.json` at 2 MiB (both checked before reading into memory) and at most 8,192 entries; each string is length-bounded; ASCII control characters (other than `\n`/`\t` where English uses them), manual bidi overrides, HTML tags and URLs absent from English are rejected per entry.
3. **Reserved locales and coexistence**: outside packs cannot claim `en`, `qps-ploc` or `qps-rtl`. Outside packs for shipped languages (`zh-Hans`, `ar`) or duplicate locales never overwrite each other or the built-in translation.
4. **Protected (`Critical`) security prompts**: third-party packs cannot override messages tagged `SecurityClass::Critical` in `gpui-rs/crates/zn-i18n/src/messages.rs`. This stops a malicious pack from swapping labels such as **Allow** and **Don't allow**, or disguising a destructive action as a harmless one. Protected texts stay in English for third-party packs and cover every title, body, warning and button (including Cancel and refuse buttons) on:
   - Plugin install, update, downgrade, reinstall, uninstall and permission-review prompts (including all risk tiers, capability descriptions and sandbox badges)
   - AI Chat tool-permission, library-change approval, proposed-edit, privacy/trust notice, scope/posture and add-on install prompts
   - Client pairing and open-program/script confirmation prompts, plus shared group-library file-open warnings
   - Permanent deletion menus and confirmation dialogs (Empty Trash, Delete Permanently, Delete collection/section/tag/automatic tags, PDF page deletion)
   - Application update install/download buttons, CSL/translator install controls, local API bearer-token notices and sync credential removal

Shipped translations bundled in Zinc (`gpui-rs/assets/locales/`) are allowed to translate `Critical` messages after review.

## Packaging and installing a `.znplugin`

1. Create a folder (`lang-fr/`) with `manifest.json` and `locale/fr/ui.json` (plus optional `locale/fr/glossary.json`) as shown above.
2. Zip the contents so `manifest.json` sits at the root of the archive, and name the file with a `.znplugin` extension:

   ```bash
   cd lang-fr && zip -r ../lang-fr.znplugin manifest.json locale
   ```

   On Windows PowerShell:

   ```powershell
   Compress-Archive -Path lang-fr\manifest.json, lang-fr\locale -DestinationPath lang-fr.zip
   Rename-Item lang-fr.zip lang-fr.znplugin
   ```

3. In Zinc, open **Settings** (**Ctrl+,**) > **Plugins** (or **Tools > Manage Plugins…**), click **+ Install Plugin…** (or **Install File…** / **Install Folder…**), pick `lang-fr.znplugin` (or the `lang-fr` folder), and click **Install**.
4. Open **Settings > Appearance > Language** and choose **Français**. The UI updates immediately without restarting.

Disabling or uninstalling the pack in **Settings > Plugins** removes it from the Language menu right away and stays off across restarts. If it was active, Zinc falls back cleanly to the built-in pack for that language (if one exists) or to English, while keeping the user's saved choice so re-enabling or reinstalling the pack restores it automatically.

## Testing layout with pseudo-locales

When building from source or running UI tests, two built-in pseudo-locales help find clipped or untranslated text:

- `qps-ploc`: accented, lengthened pseudo-English (`[Fîîlê …]`) to reveal hard-coded strings and tight layouts.
- `qps-rtl`: mirrored right-to-left pseudo-English to verify layout flipping and bidi isolation.

Validate shipped packs and run the i18n checks with:

```bash
cargo nextest run --offline --manifest-path gpui-rs/Cargo.toml -p zn-i18n
```

## Contributing a language to Zinc

To add a built-in language to Zinc (which also lets it translate `Critical` security prompts):

1. Open a pull request adding `gpui-rs/assets/locales/<tag>/manifest.json`, `locale/<tag>/ui.json` and `locale/<tag>/glossary.json`.
2. Ensure all keys from `gpui-rs/crates/zn-i18n/src/messages.rs` validate with zero warnings under `cargo nextest run --offline --manifest-path gpui-rs/Cargo.toml -p zn-i18n`.
3. Have a native speaker review the translation—especially terminology in `glossary.json` and security prompts—so `review_status` can be marked `"reviewed"`. Shipped machine translations stay marked `"machine-translated"` until reviewed and never switch on by default.

## Architecture notes for contributors

- **Lookup and runtime cost (`zn-i18n`)**: every message ID is a compile-time `#[repr(u16)] enum MsgId` backed by a dense `Box<[CompiledMsg]>` array. Fixed strings resolve in one array index with no allocation or parsing during frame rendering; templates pre-parse into segments once when a locale loads.
- **RTL layout helper (`zn_ui_theme::rtl`)**: right-to-left mirroring goes through `ThemeTokens.dir` and the `LogicalStyled` extension trait (`.flex_row_dir`, `.ps`/`.pe`, `.ms`/`.me`, `.border_s_1`/`.border_e_1`, `.text_start`/`.text_end`, `dir.directional_icon`, `dir.drag_delta_x`, `dir.horizontal_nav`, `dir.slider_ratio`). PDF pages, media transport controls, numbers/DOIs/URLs/paths, code/BibTeX, formulas and user library text stay physical LTR or content-directed.
- **Fonts and CJK fallback**: Zinc keeps `Inter` as the primary UI font and bundles `NotoSansArabic` and `NotoSansHebrew`, relying on OS font fallbacks (`FontFallbacks` per Han variant for `zh-Hans`, `zh-Hant`, `ja`, `ko`) rather than bundling multi-megabyte CJK fonts. The browser build (`zn-gpui-web`) enables `CanvasFontFallback::EmojiAndCjk`.
- **Helper-crate boundary**: non-UI crates (`zn-engine-ctl`, `zn-tts`, `zn-updater`, `zn-services`, `zn-cite-runtime`, `zn-http-fetch`, and `core/native/*`) stay independent of `zn-i18n`; they return structured enums/codes or data, and UI crates translate them at the display boundary. Automated tests in `gpui-rs/crates/zn-ui-tests/tests/ui_i18n.rs` check for hard-coded UI strings, helper-crate text leaks, unused `MsgId`s, English baseline drift, and `SecurityClass::Critical` coverage on all approval, permission and deletion surfaces.

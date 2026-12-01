# Bundled CSL styles

These are the citation styles Zinc offers out of the box. They are unmodified copies of the
official styles from the [CSL style repository](https://github.com/citation-style-language/styles),
the same files Zotero installs, so Zinc formats citations and bibliographies the way Zotero does.

The files are compiled into the app (`src/styles.rs`, `BUNDLED_STYLES`), so they work offline, in
the packaged desktop app and in the browser build. A style of the same name in the user's style
folders (for example the Zotero data folder's `styles/`) takes priority over the bundled copy.

## Licence

The CSL styles are licensed under the
[Creative Commons Attribution-ShareAlike 3.0 Unported licence](https://creativecommons.org/licenses/by-sa/3.0/)
(CC BY-SA 3.0). Each file keeps its own `<info>` block, which names its authors and contributors and
carries the `<rights>` statement. Do not edit the files: update them from the repository instead.
If you ever need to change one, the changed file must stay under CC BY-SA 3.0 and say what changed.

## Source

- Repository: <https://github.com/citation-style-language/styles>
- Commit: `92058423c6cc23b030b5de741ac89a3a90194225`

## Names

Zinc keeps the style ids it has always shown. Where the CSL repository renamed a style, Zinc's id
points to the renamed file, following the repository's `renamed-styles.json` (as Zotero does):

| Zinc id | Official file |
| --- | --- |
| `vancouver` | `nlm-citation-sequence` |
| `chicago-note-bibliography` | `chicago-shortened-notes-bibliography` |
| `new-england-journal-of-medicine` | `the-new-england-journal-of-medicine` |
| `mla` | `modern-language-association` |
| `modern-humanities-research-association` | `mhra-notes` |
| `turabian-fullnote-bibliography` | `turabian-notes-bibliography` |
| `american-mathematical-society` | `american-mathematical-society-numeric` |
| `mdpi` | `multidisciplinary-digital-publishing-institute` |

Dependent styles (`jama`, `plos-one`, `turabian-notes-bibliography`) only point to a parent style;
their parents (`american-medical-association`, `plos`,
`chicago-notes-bibliography-subsequent-author-title-17th-edition`) are bundled too.

## Updating

```powershell
bun gpui-rs/scripts/update-bundled-csl-styles.ts <commit>
```

The script downloads every file listed in `src/styles.rs` from the given commit into this folder.
Then update the commit above, run the `zn-cite-runtime` tests and the parity suite
(`tests/citeproc_parity.rs`), and review the differences.

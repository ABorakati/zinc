# Attachment storage (ZotMoov-style)

By default Zinc keeps attachment files in its own storage folder, one subfolder per item, next to the library database. If you would rather keep your PDFs in a folder you choose (a OneDrive folder, a project folder, a shared drive), sorted and named in a readable way, use the attachment storage settings. They follow the approach of the Zotero add-on ZotMoov: files are placed in a folder of your choice, usually as **linked files**, and are named from their item.

All of this lives in **Settings > Files & Storage** (see the [settings reference](settings.md#files--storage)).

## Quick setup

1. Open **Settings > Files & Storage** and find **Attachment storage location**.
2. If you have OneDrive, the page suggests a `Zotero Library` folder inside it. Click **Use <that folder>** to apply the ZotMoov setup there. Otherwise click **Choose folder...** (or **Another folder with these settings...**) and pick a folder.
3. New attachments now go to that folder.
4. Optional: click **Move existing attachments to this folder...** to bring the files you already have along. You see a preview first.

The ZotMoov setup (also reachable later with **Apply ZotMoov defaults**) sets:

| Option | Value |
| --- | --- |
| Place new files automatically | On |
| Move or copy | Move |
| Files stored as | Linked files |
| Subfolder for papers | None (all files directly in the folder) |
| Name files from their item | On, and the attachment title follows the new file name |
| Tag files | On, tag `zotmoov` |
| File types | pdf, epub, docx, djvu |
| Delete files with their items | Off |
| Remove folders that become empty | On |

## The storage folder

**Attachment storage location** is a choice between **Zinc's folder** (the built-in layout, `storage/<KEY>/` next to the library file) and **Choose folder...**. When you choose your own folder you can also set:

- **File name**: the name that a file gets when you rename it from the metadata of its paper, and that new files get with **Rename new attachments from the parent item**. Default: authors, year and title, such as `Smith et al. - 2020 - Quiet rooms.pdf`.
- **Subfolder for papers**: sorts files into subfolders inside the storage folder, for example a folder for each author and in it one for each year. Default: no subfolder.
- **Subfolder for AI notes**: the folder that the [AI notes](mcp.md#ai-notes) of a paper get inside the folder to which you copy or move them. Default: `AGENTS`, the first author, the year and the title. When two papers give the same name, the second folder ends in `(2)`.

  See [Names of files and folders](#names-of-files-and-folders) for how to choose them.
- A switch for whether new files are **linked files** in that folder (like ZotMoov) or imported files kept in that folder.

A linked attachment points at a file on disk instead of copying it into the library, so you can open the same folder from other programs. The related setting **Linked attachment base directory** stores linked paths relative to a folder, so they survive moving that folder; see the settings reference.

## Names of files and folders

In **Settings > Files & Storage**, under **File and folder names**, each of the three settings shows the name that it gives to one paper of your library. At first this is the selected paper, or the newest one when none is selected; **Change…** lets you find another one.

Click a name to choose another one from the list:

![The list of file names, each shown for a paper of the library](../screenshots/file-names-light.png)

| File name | What it is |
| --- | --- |
| `Smith et al. - 2026 - Quiet rooms.pdf` | Authors, year and title, the default |
| `2026 - Smith et al. - Quiet rooms.pdf` | The same with the year first |
| `2026 Smith-Jones.pdf` | The year, and the first and the last author |
| `Phys. Rev. A 2026 114 Smith.pdf` | The journal, year, volume and first author |
| `Quiet rooms.pdf` | Only the title |
| `smith2026quiet.pdf` | The citation key that Zinc shows for the paper, pinned or made from your [Better BibTeX](better-bibtex.md) formula |

A detail that a paper does not have is left out. When nothing is left for the name of a file, it gets the default name: a paper without a citation key, for example, is named after its authors, year and title.

### Your own format

**Own format…** at the end of the list shows the parts of the name in a row.

- **Move a part**: drag it, or press Shift with the left or right arrow key. The separators between the parts stay in their places.
- **Change a part**: click it. You can shorten it, and choose the text before and after it. For authors, you choose whether the name has the short form ("Smith et al."), the first author, the last one, both, or all of them. **Authors, else editors** takes the editors of a book that has no authors.
- **Add a part**: click **Add**. **Fixed text** is the same for every paper, and **New folder** begins a folder in the folder before it.
- **Remove a part**: click it and choose **Remove**, or press Delete.

A text that you write yourself is saved when you press Enter, leave its field or quit. It cannot contain `/`, or both `"` and `'`. **Back to default** brings the usual name back.

## Templates for experts

Zinc saves every name as a template, in the syntax of [Zotero's file name templates](https://www.zotero.org/support/file_renaming). You do not need to know it. But with **Edit as text**, below the parts of your own format, you can write one, or paste the template that you use in Zotero. **Show as parts** brings you back.

Some templates can do more than the parts can show, for example those with a condition of their own. Zinc then shows the text and says why. It never changes such a template by itself. A template with a mistake is not saved, and Zinc shows what is wrong. If you empty the field, Zinc puts the default back.

The default for file names is:

```
{{ firstCreator truncate="50" suffix=" - " }}{{ year suffix=" - " }}{{ title truncate="100" }}
```

A name in `{{ }}` stands for a value of the paper. Everything else stays as you write it. A value that the paper does not have leaves nothing behind, also not its prefix and suffix. Names and options are written exactly as below, with small and capital letters.

| Name | What it gives |
| --- | --- |
| `firstCreator` | `Smith`, `Smith and Jones` or `Smith et al.` |
| `authors`, `editors`, `creators` | The last names of all authors, all editors, or everybody. An edited book has no `authors`, and for a film they are the directors. |
| `authorsCount`, `editorsCount`, `creatorsCount` | How many there are |
| `year`, `title`, `publicationTitle`, `journalAbbreviation`, `volume`, `issue`, `pages`, `DOI`, … | Every field of a paper, under the name that Zotero gives it |
| `itemType` | `journalArticle`, or `Journal Article` with `localize="true"` |
| `citationKey` | The citation key that Zinc shows for the paper |
| `collectionPath` | The collection, with a folder for each collection above it. Only Zinc knows this one, and it has no options except `prefix` and `suffix`. |

| Option | What it does |
| --- | --- |
| `prefix`, `suffix` | Text before and after the value. It is not added twice when the value already begins or ends with it. |
| `truncate="60"` | At most 60 characters. Zinc cuts between two words, unless this takes away more than 40% of the length. |
| `start="5"` | Leaves out the first 5 characters |
| `case` | `upper`, `lower`, `sentence`, `title`, `hyphen`, `snake`, `camel` or `pascal` |
| `replaceFrom`, `replaceTo` | Replaces text, with a regular expression. `regexOpts="gi"` replaces it everywhere and ignores upper and lower case. |
| `max` (people) | `"1"` is the first one, `"3"` the first three, and `"-1"` the last one |
| `name` (people) | `family`, `given`, `family-given` or `given-family` |
| `initialize`, `initialize-with` (people) | Initials: `{{ authors name="given-family" initialize="given" }}` gives `A. Smith` |
| `join`, `name-part-separator` (people) | The text between two people, and between the parts of a name |

`{{ if … }}`, `{{ elseif … }}`, `{{ else }}` and `{{ endif }}` choose between parts. A condition is a name, which must not be empty, or a comparison with `==`, `!=`, `<`, `<=`, `>` or `>=`.

For example, in many fields the last author leads the group. This template names the first and the last author:

```
{{ journalAbbreviation suffix=" " }}{{ year suffix=" " }}{{ volume }}{{ pages prefix="(" suffix=")" }} {{ authors max="1" }}{{ if authorsCount > 2 }}-[…]{{ endif }}{{ if authorsCount > 1 }}{{ authors max="-1" prefix="-" }}{{ endif }}
```

It gives `Phys. Rev. A 2026 114(063110) Smith-[…]-Jones.pdf`.

Some parts of Zotero's syntax do not work in Zinc: `attachmentTitle`, `timeZone`, and search patterns with `(?=…)`, `(?<=…)` or `\1`. Zinc tells you when it cannot read a template.

### Older patterns

Before, these settings used the patterns of ZotMoov, such as `{%a}/{%y}`. They still work, and Zinc shows them as text. They cannot stand together with `{{ }}` in one field.

When a paper has no author, year, title or journal, `{%a}`, `{%y}`, `{%t}` and `{%j}` write "Unknown author", "undated", "Untitled" or "No publication". The new names write nothing. You can add such a text yourself: `{{ if year }}{{ year }}{{ else }}undated{{ endif }}`.

| Old | New | What it gives |
| --- | --- | --- |
| `{%a}` | `{{ creators max="1" }}` | The last name of the first author, or of the first editor when there is no author |
| `{%A}` | `{{ creators max="1" truncate="1" case="upper" }}` | The first letter of the last name of the first author |
| `{%y}`, `{%t}` | `{{ year }}`, `{{ title }}` | The year and the title |
| `{%j}`, `{%s}` | `{{ publicationTitle }}`, `{{ journalAbbreviation }}` | The journal and its abbreviation |
| `{%v}`, `{%e}`, `{%f}` | `{{ volume }}`, `{{ issue }}`, `{{ pages }}` | The volume, the issue and the pages |
| `{%b}`, `{%c}` | `{{ citationKey }}`, `{{ collectionPath }}` | The citation key and the collection |
| `{%a - }` | `{{ creators max="1" suffix=" - " }}` | Text that is there only together with the value |

## Behaviour settings

These appear once a storage folder is chosen. Before that they show "Choose a storage folder first."

| Setting | What it does |
| --- | --- |
| Place new files in the storage folder automatically | Files you add, save from the browser, import or fetch with Find Full Text go straight to the storage folder. Off: only the Attachment Files commands in the item menu use it. Files that arrive by sync are never moved. Default: on. |
| Move or copy | **Move**: the file lives in the storage folder. **Copy**: it stays in the library's own storage and a copy is also placed in the storage folder. Default: Move. |
| File types to handle | Only these extensions go to the storage folder (others stay in the library's own storage), for example `pdf, epub, docx, djvu`. Empty means every file type. |
| Name files from their item | Names a placed file `Author - Year - Title.ext` from its parent item. A second switch makes the attachment's title follow the new file name. Default: off for naming, on for the title following the name. |
| Tag files in the storage folder | Attachments placed in the storage folder get a tag (default `zotmoov`), so they are easy to find. Converting one back to a stored file removes the tag. Default: off. |
| Folder and file names | **Strip diacritics from names and folders** (e acute becomes e), and the text that `%U` stands for in [older patterns](#older-patterns) (default `undefined`). |
| Delete files with their items | When a linked attachment in the storage folder is deleted permanently (Delete Permanently, Empty Trash), its file is deleted too, unless another attachment uses it. Items deleted by sync never delete files. A second switch removes folders that become empty (default: on). Default for deleting files: off. |
| Attach newest file from | A folder (for example Downloads) used by the **Attach Newest File** command. Buttons: **Choose folder...**, **Show in folder**, **Clear**. A switch asks for the file name before attaching. |

## Item menu commands

Right-click an item and use the **Attachment Files** submenu:

| Command | Does |
| --- | --- |
| Move to Storage Folder / Copy to Storage Folder | Applies your move-or-copy setting to the item's files, into the storage folder and subfolder pattern. Shown only when a storage folder is chosen. |
| Move to Folder... / Copy to Folder... | The same into a folder you pick now. |
| Convert to Stored File | Turns linked files back into stored files in the library's own storage. |
| Attach Newest File from <folder> | Attaches the most recently saved file of the "attach from" folder to the selected item and removes it from that folder once the copy is verified. Shown for one regular item at a time, and only when an "attach from" folder is set (the label reads "Attach Newest File..." until then). |

## Safety

- Moving a file is done in steps: the file is copied, checked against the original, recorded in the database, and only then removed from its old place. If something fails the file stays where it was and the result is reported.
- OneDrive files that are online-only are skipped, not downloaded.
- Files that cannot be moved (for example a file open in another program) are skipped and reported with a reason.
- Zinc stores these settings in its configuration file (`*.config.json`) next to `library.sqlite`.
- Renaming, including automatic naming of new items, leaves files in Zotero's own storage folder unchanged. Zinc reports them as skipped.

## Related

- [Settings reference: Files & Storage](settings.md#files--storage)
- [Sync](sync.md): files that arrive by sync are never moved automatically.
- [Find Full Text](find-full-text.md): fetched PDFs follow the same rules.

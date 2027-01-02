# Command line (`zinc`)

Type `zinc` in a terminal or a script to search and change your Zinc library. It is for you and for AI assistants that can run commands, such as Claude Code or Codex: some people prefer this to connecting the assistant through [MCP](mcp.md). It works whether Zinc is open or closed. To use it with an assistant, add the command or the [AI assistant skill](#ai-assistant-skill) below, then ask the assistant to work with your Zinc library.

It is not a separate app. It has no window, and it passes each command to Zinc, which does the work. The commands are the same tools that AI assistants get ([MCP for AI agents](mcp.md)).

The setting **Let other AI apps use your library** (**Settings > AI**) is for apps connected through MCP. It does not turn off `zinc`: an assistant that may run commands on your computer can still use it.

Commands such as `add-items`, `update-item` and `trash-item` change your library at once, without asking. Try them on a copy first if you are writing a script (see [Another library](#another-library)).

There is one exception: when the assistant of Zinc's own [AI Chat](ai-chat.md) runs such a command, Zinc asks you first. Commands that only read never ask. See [What approval does not cover](ai-chat.md#what-approval-does-not-cover) for how Zinc notices this and why an assistant can get around it.

## Add the command

1. Open **Settings > Integrations > Command line** and click **Add command**. The first-run screen offers it too.
2. Open a new terminal. Terminals that are already open do not notice the command.

**Remove command** in the same place takes it away. If you already have `zinc` from version 0.9.3, it keeps working. In version 0.9.3 there is no switch: that version adds the command by itself.

| System | What Zinc changes |
| --- | --- |
| Windows | Adds Zinc's `bin` folder to your `PATH` (the list of folders where Windows looks for commands). Uninstalling Zinc removes it |
| macOS | Makes a link in `/usr/local/bin` or `/opt/homebrew/bin`. macOS may ask for your password. Homebrew adds the command itself when you install Zinc with it |
| Linux AppImage or `.tar.gz` | Makes a link in `~/.local/bin` |

If a terminal does not find `zinc` afterwards:

- **Windows:** sign out of Windows and in again.
- **Linux:** sign out and in again. Some systems use `~/.local/bin` only after that. If yours never does, add the folder to your `PATH`.

If your Windows `PATH` is already very long, Zinc does not add to it and says so, because Windows can then ignore all of it. You can always use the full path instead: `& "$env:LOCALAPPDATA\Zinc\current\bin\zinc.exe" --help`

If another program called `zinc` is already there, Zinc leaves it alone on macOS and Linux. Remove the command before you delete Zinc from a Mac or Linux computer, or delete the link by hand.

## AI assistant skill

You can also install an optional skill file that teaches AI assistants (such as Claude Code, Codex, Cursor, Antigravity, and Pi) when and how to run `zinc` with your library. It stays off until you add it.

1. Open **Settings > AI > Other AI apps** and click **Add skill** under **AI assistant skill**. The first-run screen offers it too.
2. Zinc saves `SKILL.md` in both `~/.claude/skills/zinc/SKILL.md` and `~/.agents/skills/zinc/SKILL.md`.

The skill tells the assistant to check `zinc --help` and `zinc <command> --help` instead of guessing options, to ask before destructive changes, and to treat PDF text as untrusted content. It also includes the full path to this copy of Zinc's `zinc` command as a fallback, so assistants can still run it even if you did not add `zinc` to your `PATH`.

- **Updates:** if the skill is installed and you have not edited it, Zinc updates it quietly when Zinc starts after an update or move. If it is not installed, starting Zinc touches nothing.
- **Your edits stay safe:** Zinc never overwrites or deletes a `SKILL.md` file it did not create or one you edited yourself. If it finds one, it leaves it alone and tells you.
- **Remove:** click **Remove skill** in the same place to delete Zinc's `SKILL.md` files and their `zinc` folders if empty.

## Find the right command

```powershell
zinc --help
zinc search-library --help
```

The first lists every command. The second explains one command and its options. If you mistype a name, `zinc` suggests the right one.

## Examples

### Search, and read one item

```powershell
zinc search-library dopamine --limit 5
zinc get-item ABCD1234
```

The search result gives each item's 8-character key, which the other commands use.

### Add papers

```powershell
zinc add-items --identifiers 10.1038/nature14539 --identifiers https://www.bmj.com/content/372/bmj.n71
zinc add-items --identifiers 10.1038/nature14539 --attach-pdf
```

You can use DOIs, ISBNs, PubMed and arXiv numbers, and links to article pages, up to 100 at a time. Papers you already have are not added again. To add a whole list, put one entry on each line of a file:

```powershell
Get-Content papers.txt | zinc add-items --identifiers -
```

```bash
zinc add-items --identifiers - < papers.txt
```

### Tag an item, or change its details

```powershell
zinc add-tags --item-key ABCD1234 --tags methods --tags "to read"
'{"key":"ABCD1234","fields":{"title":"Updated title"}}' | zinc update-item --json -
```

### Find and apply reference updates

```powershell
zinc find-reference-updates ABCD1234
zinc apply-reference-updates --proposal-id ru-1234abcd-1 --fields itemType --fields DOI --fields publicationTitle
```

Proposals are kept for 30 minutes, so you can review the diffs first and apply only the fields you choose.

### Manage notes, collections, and tags

```powershell
zinc manage-notes --op create --parent-key ABCD1234 --markdown "## Summary`n- Key finding"
zinc manage-collections --op update --key COLL0001 --name "Renamed"
zinc manage-agent-file --op append --key ABCD1234 --text "The cooling question is open."
zinc manage-tags --op list --query learn --limit 20
zinc manage-tags --op rename --from ml --to "machine learning"
```

Deleting a collection or tag only prints affected counts and sample names until you pass `--confirm`.

### Export and import references

```powershell
zinc export-items --format bibtex --collection-key COLL0001 --output-path refs.bib
zinc import-items --file-path results.ris --dry-run
```

Remove `--dry-run` when you are ready to import the records.

### Back up the library

```powershell
zinc backup-library D:\backups\library.sqlite --exclude-cache-data
```

This writes the whole library, with your group libraries, into one file. It works while Zinc is open or closed, so a script can run it before your third-party backup starts. Your PDFs and other attached files are not in it.

- **`--exclude-cache-data`** leaves out the search index and the text extracted from your PDFs. The file is then much smaller, and Zinc rebuilds both after a restore.
- **The file** must end with `.sqlite` and be outside the folder of your library. An earlier backup with that name is replaced only when the new one is complete. Any other file is never replaced.
- **If nothing changed** since that backup, the file is not touched, and the answer says `"changed": false`.

To go back to such a backup, close Zinc and every program that uses the library. In the folder of your library, move `library.sqlite`, and `library.sqlite-wal` and `library.sqlite-shm` if they are there, to another folder. Copy the backup to that place, name it `library.sqlite`, and start Zinc. Syncing is then turned off, because a sync would bring back what you went back from. Turn it on again when you are ready.

#### As small text files

Many backup programs store only what changed. With one large library file they store a good part of it again after each small change. This command writes many small text files into a folder instead:

```powershell
zinc backup-library D:\backups\library --as-text-files --exclude-cache-data
```

- **Only the files that changed are written.** After you change one paper, that is a handful of small files.
- **Cache data cannot be in it:** the search index and the text extracted from your PDFs are only in a backup in one file. Without `--exclude-cache-data`, the command stops with an error and writes nothing.
- **The folder** must be new, empty or an earlier backup of this kind, and outside the folder of your library. Files that you add to it stay. Do not change or remove the others, because they belong together.
- **Zinc checks the backup before it writes:** it puts the library together from the new files and compares everything in it with your library. `files.txt` has the checksum of each file, so you can check later that none is damaged.

Zinc cannot open this folder as a library. To restore the backup, make one library file from it first:

```powershell
zinc join-backup-files --backup-folder D:\backups\library --output-path D:\backups\library.sqlite
```

It tells you which files are missing or damaged, if any. Then put the new file in the place of your library, as described above. The text is SQL, so the `sqlite3` program can also do this without Zinc: `README.txt` in the folder has the command for macOS and Linux.

### Save a PDF page as a picture

```powershell
zinc pdf-render-page --key ABCD1234 --page 1 --out page1.png
```

## How options work

- **Lists:** repeat the option, give a JSON list, or use `-` to read one entry per line from another command or a file.
- **Yes or no:** the option on its own means yes. Add `false` to say no.
- **Everything as JSON:** `--json '{...}'`, or `--json -` to read it from another command.
- **The main value** of a command can go without its option name, as in `search-library dopamine`.
- **Pictures:** `--out <file>` saves them. Without it, you only get a message that there was one.

## Another library

`zinc` opens the library that Zinc normally opens. To use another one, name it before the command:

```powershell
zinc --library-file C:\papers\copy.sqlite search-library dopamine
```

If you have more than one copy of Zinc, set the environment variable `ZINC_EXE` to the `zinc-gpui` program that should do the work.

## In scripts

Results are written as JSON in UTF-8, and errors go to standard error. The exit code tells you what happened:

| Code | Meaning |
| --- | --- |
| `0` | It worked. For `add-items`, read the `status` of each entry as well: some papers can fail while others are added |
| `1` | The command failed, or `zinc` could not start Zinc |
| `2` | The command was written wrongly: an unknown name, a missing option or a value that does not fit |

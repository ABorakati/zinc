# Command line (`zinc`)

Type `zinc` in a terminal or a script to search and change your Zinc library. The command comes with Zinc from version 0.9.3, and works whether Zinc is open or closed.

It is not a separate app. It has no window or settings, and it passes each command to Zinc, which does the work. The commands are the same tools that AI assistants get ([MCP for AI agents](mcp.md)), including those added by your [plugins](plugins.md).

Commands such as `add-items`, `update-item` and `trash-item` change your library at once, without asking. Try them on a copy first if you are writing a script (see [Another library](#another-library)).

## Getting the command

Zinc adds it for you. Open a new terminal afterwards, because terminals that are already open do not notice it.

| How you installed Zinc | When `zinc` is added |
| --- | --- |
| Windows installer | When you install or update Zinc. Uninstalling Zinc removes it |
| macOS `.pkg` or Homebrew | When you install Zinc |
| macOS `.zip`, or an update from inside Zinc | When Zinc starts, if macOS allows it without a password |
| Linux AppImage or `.tar.gz` | When Zinc starts, as a link in `~/.local/bin` |
| Windows portable ZIP | Not added. Use `current\bin\zinc.exe` in the unzipped folder |

If a terminal does not find `zinc`:

- **Windows:** sign out of Windows and in again. Zinc does not add the command if your `PATH` (the list of folders where Windows looks for commands) is already very long, because Windows can then ignore all of it. You can run it with its full path instead: `& "$env:LOCALAPPDATA\Zinc\current\bin\zinc.exe" --help`
- **macOS:** make the link yourself. This asks for your password: `sudo mkdir -p /usr/local/bin && sudo ln -s /Applications/Zinc.app/Contents/MacOS/zinc /usr/local/bin/zinc`
- **Linux:** sign out and in again. Some systems use `~/.local/bin` only after that. If yours never does, add the folder to your `PATH`.

If another program called `zinc` is already there, Zinc leaves it alone on macOS and Linux. When you remove Zinc from a Mac or Linux computer by hand, delete the link as well.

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

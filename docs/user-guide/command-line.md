# Command line (`zinc-cli`)

`zinc-cli` lets you search and change your Zinc library from a terminal or a script. It comes with Zinc from version 0.9.3, and works whether Zinc is open or closed.

It is not a separate app. It has no window or settings, and it passes each command to Zinc, which does the work. The commands are the same tools that AI assistants get ([MCP for AI agents](mcp.md)), including those added by your [plugins](plugins.md).

Commands such as `add-items`, `update-item` and `trash-item` change your library at once, without asking. Try them on a copy first if you are writing a script (see [Another library](#another-library)).

## Where it is

| How you installed Zinc | Where `zinc-cli` is |
| --- | --- |
| Windows installer | `%LOCALAPPDATA%\Zinc\current\zinc-cli.exe` |
| Windows portable ZIP | `zinc-cli.exe` in the unzipped folder |
| macOS | `/Applications/Zinc.app/Contents/MacOS/zinc-cli` |
| Linux `.tar.gz` | `zinc-cli` in the unpacked folder |
| Linux AppImage | inside the AppImage, so use the `.tar.gz` if you need the command line |

It is not added to your `PATH`, so use its full path. The examples below store that path in a variable first.

PowerShell:

```powershell
$cli = "$env:LOCALAPPDATA\Zinc\current\zinc-cli.exe"
```

macOS (on Linux, use the path of your own copy):

```bash
cli="/Applications/Zinc.app/Contents/MacOS/zinc-cli"
```

In PowerShell, write `& $cli`. In Bash, write `"$cli"`. Everything after that is the same.

## Find the right command

```powershell
& $cli --help
& $cli search-library --help
```

The first lists every command. The second explains one command and its options. If you mistype a name, `zinc-cli` suggests the right one.

## Examples

### Search, and read one item

```powershell
& $cli search-library dopamine --limit 5
& $cli get-item ABCD1234
```

The search result gives each item's 8-character key, which the other commands use.

### Add papers

```powershell
& $cli add-items --identifiers 10.1038/nature14539 --identifiers https://www.bmj.com/content/372/bmj.n71
& $cli add-items --identifiers 10.1038/nature14539 --attach-pdf
```

You can use DOIs, ISBNs, PubMed and arXiv numbers, and links to article pages, up to 100 at a time. Papers you already have are not added again. To add a whole list, put one entry on each line of a file:

```powershell
Get-Content papers.txt | & $cli add-items --identifiers -
```

```bash
"$cli" add-items --identifiers - < papers.txt
```

### Tag an item, or change its details

```powershell
& $cli add-tags --item-key ABCD1234 --tags methods --tags "to read"
'{"key":"ABCD1234","fields":{"title":"Updated title"}}' | & $cli update-item --json -
```

### Save a PDF page as a picture

```powershell
& $cli pdf-render-page --key ABCD1234 --page 1 --out page1.png
```

## How options work

- **Lists:** repeat the option, give a JSON list, or use `-` to read one entry per line from another command or a file.
- **Yes or no:** the option on its own means yes. Add `false` to say no.
- **Everything as JSON:** `--json '{...}'`, or `--json -` to read it from another command.
- **The main value** of a command can go without its option name, as in `search-library dopamine`.
- **Pictures:** `--out <file>` saves them. Without it, you only get a message that there was one.

## Another library

`zinc-cli` opens the library that Zinc normally opens. To use another one, name it before the command:

```powershell
& $cli --library-file C:\papers\copy.sqlite search-library dopamine
```

If you have more than one copy of Zinc, set the environment variable `ZINC_EXE` to the `zinc-gpui` program that should do the work.

## In scripts

Results are written as JSON in UTF-8, and errors go to standard error. The exit code tells you what happened:

| Code | Meaning |
| --- | --- |
| `0` | It worked. For `add-items`, read the `status` of each entry as well: some papers can fail while others are added |
| `1` | The command failed, or `zinc-cli` could not start Zinc |
| `2` | The command was written wrongly: an unknown name, a missing option or a value that does not fit |

# Command line (`zinc-cli`)

`zinc-cli` exposes every Zinc MCP tool from a terminal, including tools added by enabled plugins. It works whether Zinc is open or closed.

## Where it is

`zinc-cli` ships next to `zinc-gpui` and is not added to `PATH`. Call it by its full path, or add its folder to your `PATH` yourself:

- **Windows installer:** `%LOCALAPPDATA%\Zinc\current\zinc-cli.exe` (or the folder where you installed Zinc)
- **Windows portable ZIP:** `zinc-cli.exe` in the unzipped folder
- **macOS:** `/Applications/Zinc.app/Contents/MacOS/zinc-cli`
- **Linux:** `zinc-cli` next to `zinc-gpui` inside the extracted tarball or AppImage (`usr/bin/zinc-cli`)

Set `ZINC_EXE` if you want `zinc-cli` to launch a different `zinc-gpui` binary. Pass `--library-file <path>` before the tool name to use a specific library instead of the default one.

## Usage

Tool and option names accept hyphens (`-`) or underscores (`_`). Option values are converted using each tool's schema; a boolean flag without a value means `true`. Repeat a list option to pass multiple items, pass a JSON array, or pass `-` to read one value per line from standard input.

- `zinc-cli` or `zinc-cli --help` lists every available tool and its title.
- `zinc-cli <tool> --help` shows the tool's description and options.
- `--json '{...}'` (or `--json -` from standard input) passes the whole input as JSON.
- `--out <file>` saves image output (such as `pdf_render_page`) to a file.
- If a tool defines an option with the same name as one of `zinc-cli`'s own options, the tool's option wins after the tool name.

## Examples

Define `cli` once for your shell:

PowerShell:
```powershell
$cli = "$env:LOCALAPPDATA\Zinc\current\zinc-cli.exe"
```

Bash (macOS; on Linux, point `cli` at your extracted `zinc-cli`):
```bash
cli="/Applications/Zinc.app/Contents/MacOS/zinc-cli"
```

### 1. List all tools and their options

PowerShell:
```powershell
& $cli --help
& $cli search-library --help
```

Bash:
```bash
"$cli" --help
"$cli" search-library --help
```

### 2. Search your library

When a tool has one required option (or one main list), you can pass its value without the option name:

PowerShell:
```powershell
& $cli search-library dopamine --limit 5
```

Bash:
```bash
"$cli" search-library dopamine --limit 5
```

### 3. Inspect one item by key

PowerShell:
```powershell
& $cli get-item ABCD1234
```

Bash:
```bash
"$cli" get-item ABCD1234
```

### 4. Save a rendered PDF page to a file

PowerShell:
```powershell
& $cli pdf-render-page --key ABCD1234 --page 1 --out page1.png
```

Bash:
```bash
"$cli" pdf-render-page --key ABCD1234 --page 1 --out page1.png
```

### 5. Pass a list from standard input or a full JSON object

PowerShell:
```powershell
Get-Content tags.txt | & $cli add-tags --item-key ABCD1234 --tags -
'{"key":"ABCD1234","fields":{"title":"Updated title"}}' | & $cli update-item --json -
```

Bash:
```bash
"$cli" add-tags --item-key ABCD1234 --tags - < tags.txt
"$cli" update-item --json - <<< '{"key":"ABCD1234","fields":{"title":"Updated title"}}'
```

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | The tool failed, or `zinc-cli` could not start or talk to `zinc-gpui` |
| `2` | Wrong use (unknown tool or option, missing required option, invalid value or JSON) |

Results are written to standard output as UTF-8 (JSON text verbatim). Errors go to standard error.

# attachment-order (JavaScript / QuickJS)

A section in the item pane lists the files of an item. **↑** and **↓** move a file up or down.

Zinc shows the main file of an item first, which **Open PDF** opens, and then the others by **Date Added**. The main file is the PDF that was added first.
When the file of this PDF is missing on your computer, Zinc itself shows another PDF first; the sample does not look at that.
The plugin changes **Date Added** where the new order needs it, so your other computers show the same order after a sync. Only a PDF can take the place of
a PDF as the main file; for another file, the section says why it does not move.

Only the dates that have to change do: a file that must come later gets the date of the file before it plus one second. The old dates are not kept. To
keep them, or to use another rule, change `datesFor()`.

| Extension point | Where in the code |
|---|---|
| `extend.register-section` | `lifecycle.startup` |
| `ui-events.mount`, `update-context`, `on-event` | `show()` and the press of a button |
| `library.apply` with `update-item` and a new `dateAdded` | `move()` |

Permissions: `library.read`, `library.write`. Build: `bun plugin-api/sdk/js/scripts/build.ts plugin-api/samples/attachment-order`.

// Attachment Order: a section in the item pane that lists the files of an item, with buttons to move a file up or down.
//
// Zinc shows the main file of an item first and the others by "Date Added". This plugin therefore changes "Date Added"
// where the new order needs it. It is an example: a plugin of your own can order files in another way.
import { definePlugin, ext, ui } from "../../../sdk/js/src/index.ts";
import attachments from "zinc:plugin/attachments@0.1.0";
import extend from "zinc:plugin/extend@0.1.0";
import library from "zinc:plugin/library@0.1.0";

const SECTION = "attachment-order";
/** mounted section -> key of its item */
const shown = new Map();

const compare = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

/** What a file is, as far as Zinc's choice of the main file goes. A web link is never the main file. */
function typeOf(info) {
	const type = info?.contentType ?? "";
	if (info?.linkMode === "linked-url") return "link";
	return type === "application/xhtml+xml" ? "text/html" : type;
}

/**
 * The files of an item in the order in which Zinc shows them: first its main file, which "Open PDF" opens, then the others by
 * date. The main file is the PDF that was added first; without a PDF, it is an e-book or a saved web page. Without any of
 * these, only the date counts, and all files get the same `type`.
 */
function filesOf(item) {
	const files = library.getChildren(item, false).filter((c) => c.itemType === "attachment");
	const info = attachments.getInfo(files.map((f) => f.key));
	const main = attachments.bestAttachment(item);
	return files
		.map((file, i) => ({ ...file, type: main && typeOf(info[i]), added: Math.floor(Date.parse(file.dateAdded) / 1000) }))
		.sort((a, b) => (b.key === main) - (a.key === main) || compare(a.dateAdded, b.dateAdded) || compare(a.key, b.key));
}

/** New dates that put `files` in this order. A file that is already late enough keeps its date. */
function datesFor([main, ...others]) {
	const changes = [];
	let last = -Infinity;
	for (const file of others) {
		// The main file must be older than the others of its type, but not than a web page, for example.
		const wanted = Math.max(file.added, last + 1, file.type === main.type ? main.added + 1 : -Infinity);
		if (wanted !== file.added) changes.push({ file, dateAdded: new Date(wanted * 1000).toISOString() });
		last = wanted;
	}
	return changes;
}

/** Moves a file by one place. When it cannot move, the answer says why. */
function move(item, key, by) {
	const files = filesOf(item);
	const from = files.findIndex((f) => f.key === key);
	if (!files[from] || !files[from + by]) return;
	if (Math.min(from, from + by) === 0 && files[0].type !== files[1].type) {
		return `“${files[1].title}” cannot be first. Zinc always puts the file first that “Open PDF” opens: a PDF, if there is one.`;
	}
	files.splice(from + by, 0, ...files.splice(from, 1));
	// All dates change together or not at all, and not when a file was changed in the meantime.
	library.apply(
		datesFor(files).map(({ file, dateAdded }) =>
			ext.change("update-item", { key: file.key, patch: JSON.stringify({ dateAdded }), expectedModified: file.dateModified }),
		),
		{ skipNotify: false },
	);
}

function render(item, message) {
	const files = filesOf(item);
	const rows = files.map((file, i) =>
		ui.row({ key: file.key, style: { gap: 1 } },
			ui.button("↑", { tooltip: "Move up", disabled: i === 0, on: { press: `up:${file.key}` } }),
			ui.button("↓", { tooltip: "Move down", disabled: i === files.length - 1, on: { press: `down:${file.key}` } }),
			ui.text(file.title),
		),
	);
	if (message) rows.push(ui.callout("info", message));
	return ui.render(rows.length ? ui.column({ style: { gap: 1 } }, ...rows) : ui.caption("No files"));
}

/** Zinc turns off a plugin that throws while it draws, so a failure is shown in the section instead. */
function orError(draw) {
	try {
		return draw();
	} catch (e) {
		const error = e?.payload ?? e;
		return ui.render(ui.callout("error", String(error?.val ?? error?.message ?? error?.tag ?? error)));
	}
}

function show(instance, ctx) {
	const item = JSON.parse(ctx.params || "{}").itemKey;
	shown.set(instance, item);
	return item ? orError(() => render(item)) : ui.render(ui.caption("Select an item"));
}

const plugin = definePlugin({
	lifecycle: {
		startup() {
			extend.registerSection(ext.section(SECTION, "Attachment Order", "list"));
		},
	},
	uiEvents: {
		mount: show,
		updateContext: show,
		unmount: (instance) => void shown.delete(instance),
		onEvent(instance, event) {
			const item = shown.get(instance);
			const [direction, key] = event.handler.split(":");
			if (!item || !key) return ui.unchanged();
			return orError(() => render(item, move(item, key, direction === "up" ? -1 : 1)));
		},
	},
});

export const { lifecycle, events, netEvents, notifierHandler, uiEvents, extendHandlers, readerEvents, noteEvents } = plugin;

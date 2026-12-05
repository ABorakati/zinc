#!/usr/bin/env bun
// bun plugin-api/samples/test.ts [--only word-count|quick-tags|mcp-tools|highlight-export] [--keep]
//
// Builds the sample plugins with tools/plugin-kit/scripts/build-plugin.ts (the JS ones through sdk/js/scripts/build.ts, which
// bundles the SDK and then calls it), loads each into Zinc's own plugin runtime (the Rust crate zn-wasm-runtime, the same Wasmtime
// host the app uses; see tools/plugin-kit/src/runner.ts) and checks that startup registers what the plugin should and that its
// main exports do their job. The imports a test names (`answers`) are stubs defined here and every call is recorded; an import
// without a stub runs Zinc's real handler against a throwaway in-memory library. Output goes to %TEMP%\zn-wasm-samples and is
// deleted at the end (`--keep` keeps it).
//
// First build the runner once (debug profile; the script also works through `cargo run`, slower on the first start):
//   cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run
// The mcp-tools sample checks the plugin's own tool code; the server side (consent switch, tool list, argument checks, grants) is
// covered by the runtime's tests: cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime
//
// Disk: a Rust build needs several GiB; this script refuses to run below 9216 MiB free on the drive of %TEMP%.
import { mkdir, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { buildPlugin } from "../../tools/plugin-kit/scripts/build-plugin";
import { openPluginRun, type Answers, type PluginRun, type RecordedCall } from "../../tools/plugin-kit/src/runner";
import { buildJsPlugin } from "../sdk/js/scripts/build";

const here = import.meta.dir;
const scratch = join(process.env.TEMP ?? process.env.TMPDIR ?? "/tmp", "zn-wasm-samples");
const args = process.argv.slice(2);
const only = args.includes("--only") ? args[args.indexOf("--only") + 1] : undefined;
const keep = args.includes("--keep");

// ---- tiny test harness -----------------------------------------------------------------------------------------------

let failures = 0;
let checks = 0;
function check(cond: unknown, what: string, detail?: unknown) {
	checks++;
	if (!cond) {
		failures++;
		console.error(`  FAIL ${what}${detail === undefined ? "" : ": " + JSON.stringify(detail, (_, v) => (typeof v === "bigint" ? `${v}n` : v))}`);
	}
}
const eq = (a: unknown, b: unknown, what: string) => check(JSON.stringify(a, repl) === JSON.stringify(b, repl), what, { got: a, want: b });
const repl = (_: string, v: unknown) => (typeof v === "bigint" ? `${v}n` : v);

// ---- plugin under test -----------------------------------------------------------------------------------------------

const ok = () => undefined;
const open = (out: string, answers: Answers): Promise<PluginRun> => openPluginRun(out, answers, { echoLog: true, openTimeoutMs: 900_000 });
const calledWith = (p: PluginRun, name: string): RecordedCall[] => p.calledWith(name);
/** A plugin that trapped is switched off and answers every call with an error: a harmless export still working proves it runs. */
const stillRunning = async (p: PluginRun) => p.info.failure === null && (await p.call("events", "on-locale-changed", ["en-US"]).then(() => true, () => false));

/** Records for a jco `item-summary`. All fields are required by the lowering; options may be undefined. */
const summary = (key: string, over: Record<string, unknown> = {}) => ({
	key,
	library: 1,
	itemType: "journalArticle",
	title: `Item ${key}`,
	creatorsSummary: "",
	year: undefined,
	publication: undefined,
	dateAdded: "2026-01-01 00:00:00",
	dateModified: "2026-01-01 00:00:00",
	parentKey: undefined,
	bestAttachment: undefined,
	attachmentCount: 0,
	noteCount: 0,
	inTrash: false,
	fields: [],
	creators: [],
	tags: [],
	collections: [],
	...over,
});
const emptyCtx = (over: Record<string, unknown> = {}) => ({
	window: 1,
	tab: { id: "library", kind: "library", subtype: undefined },
	library: 1,
	rows: [],
	items: [],
	itemCount: 0,
	itemsTruncated: false,
	editable: true,
	field: undefined,
	...over,
});
const viewContext = (view: string, params: unknown) => ({ view, surface: "item-pane-section", params: JSON.stringify(params), theme: "light", width: undefined, height: undefined, locale: "en-US" });
const uiEvent = (handler: string) => ({ handler, nodeKey: undefined, kind: "press", modifiers: { shift: false, ctrl: false, alt: false, meta: false }, payload: { tag: "none" }, rev: 0n });
const NO_MODS = { shift: false, ctrl: false, alt: false, meta: false };

async function sendDialogClose(p: PluginRun, instance: bigint, button: string | undefined, values: { name: string; value: { tag: string; val?: unknown } }[]) {
	const base = { handler: button ?? "", nodeKey: undefined, kind: "close", modifiers: NO_MODS, rev: 0n };
	await p.call("ui-events", "on-event", [instance, { ...base, payload: button === undefined ? { tag: "none" } : { tag: "button", val: button } }]);
	await p.call("ui-events", "on-event", [instance, { ...base, payload: { tag: "form", val: values } }]);
}

// ---- the samples -------------------------------------------------------------------------------------------------------

type Sample = { name: string; build: (out: string) => Promise<unknown>; run: (out: string) => Promise<void> };

const samples: Sample[] = [
	{
		name: "word-count",
		build: (out) => buildPlugin({ dir: join(here, "word-count"), out, log: (l) => console.error("   ", l) }),
		async run(out) {
			const texts_: Record<string, string> = { ATT00001: "The quick brown fox jumps", ATT00003: "page 12 of 40 and then some" };
			const p = await open(out, {
				"extend.register-column": ok,
				"extend.register-section": ok,
				"extend.register-pref-pane": ok,
				"extend.invalidate-columns": ok,
				"ui.refresh": ok,
				"prefs.observe": () => 1,
				"prefs.get": () => undefined, // countNumbers unset: numbers are not words
				"library.get-summaries": (keys: string[]) =>
					keys.map((k) => (k === "AAAA1111" ? summary(k, { bestAttachment: "ATT00001" }) : k === "CCCC3333" ? summary(k, { bestAttachment: "ATT00003" }) : summary(k))),
				"fulltext.get-content": (att: string) => (texts_[att] ? { text: texts_[att], source: "test", indexedAt: "2026-01-01" } : undefined),
			});
			try {
				// startup registers a column, a section and a preference pane, and watches its preference
				eq(calledWith(p, "extend.register-column").map((c) => (c.args[0] as any).dataKey), ["word-count"], "registers the word-count column");
				eq(calledWith(p, "extend.register-section").map((c) => (c.args[0] as any).paneId), ["word-count-section"], "registers the item pane section");
				eq(calledWith(p, "extend.register-pref-pane").map((c) => (c.args[0] as any).paneId), ["word-count-prefs"], "registers the preference pane");
				const rows = (calledWith(p, "extend.register-pref-pane")[0]?.args[0] as any)?.content?.val ?? [];
				eq(rows.map((r: any) => r.control.val), ["countNumbers"], "the pane has a toggle bound to the pref");
				eq(calledWith(p, "prefs.observe").map((c) => c.args[2 - 1]), ["countNumbers"], "observes the pref");

				// the column: counts from the full text, blank when there is none
				const cells = (await p.call("extend-handlers", "on-column-values", ["word-count", ["AAAA1111", "BBBB2222", "CCCC3333"]])) as any[];
				eq(cells.map((c) => c.body.val), ["5", "", "5"], "column cells (5 words; no text; 'page 12 of 40 and then some' = 5 without numbers)");
				eq(cells[0].sortKey, { tag: "number", val: 5 }, "numeric sort key");
				const bad = await p.call("extend-handlers", "on-column-values", ["nope", ["AAAA1111"]]).then(() => "ok", (e) => e.payload?.tag ?? String(e));
				eq(bad, "invalid-argument", "unknown column is an error");

				// the item pane section: mount renders JSON tree with the word count; Recount button clears cache and re-reads
				const mounted = (await p.call("ui-events", "mount", [1n, viewContext("word-count-section", { itemKey: "AAAA1111" })])) as any;
				eq(mounted?.content?.tag, "json", "section mount returns a JSON tree");
				check(String(mounted?.content?.val).includes("5 words"), "section shows 5 words", mounted?.content?.val);
				texts_.ATT00001 = "The quick brown fox jumps over the lazy dog";
				const recounted = (await p.call("ui-events", "on-event", [1n, uiEvent("recount")])) as any;
				check(String(recounted?.content?.val).includes("9 words"), "recount button re-reads the text (9 words)", recounted?.content?.val);

				// changing the pref clears the cache, invalidates the column and refreshes the mounted section
				const before = calledWith(p, "extend.invalidate-columns").length;
				const refBefore = calledWith(p, "ui.refresh").length;
				await p.call("events", "on-pref-changed", [1, "plugin-own", "countNumbers", { tag: "flag", val: true }]);
				check(calledWith(p, "extend.invalidate-columns").length === before + 1, "pref change invalidates the column");
				check(calledWith(p, "ui.refresh").length === refBefore + 1, "pref change refreshes the mounted section");
				await p.call("ui-events", "unmount", [1n]);

				// an export the plugin does not implement is a no-op, not a trap
				await p.call("events", "on-locale-changed", ["de"]);
				await p.call("note-events", "on-note-event", [{ tag: "editor-closed", val: { id: "x", kind: "note", read_only: false } }]).catch(() => { });
				check(await stillRunning(p), "plugin is still running");
			} finally {
				await p.shutdown();
			}
		},
	},
	{
		name: "quick-tags",
		build: (out) => buildJsPlugin({ dir: join(here, "quick-tags"), out, log: (l) => console.error("   ", l) }),
		async run(out) {
			let nextDialogId = 10n;
			let lastDialogId = 0n;
			const p = await open(out, {
				"extend.register-menu": ok,
				"extend.list-selected-items": (_w: unknown, _o: number, limit: number) => Array.from({ length: Math.min(limit, 3) }, (_, i) => `KEY0000${i}`),
				"ui.open-dialog": () => (lastDialogId = nextDialogId++),
				"ui.show-toast": () => 5n,
				"library.apply": () => ({ created: [], changed: 2 }),
			});
			try {
				const reg = calledWith(p, "extend.register-menu")[0]?.args[0] as any;
				eq(reg?.menuId, "quick-tags-menu", "registers a menu");
				eq(reg?.target, "library-item", "on the item context menu");
				eq(reg?.entries?.map((e: any) => e.id), ["quick-tags.add"], "with the quick tags entry");

				// command: opens a dialog via ui.open-dialog; close event resolves ui.dialog() -> library.apply + toast
				const ctx = emptyCtx({ items: ["AAAA1111", "BBBB2222"], itemCount: 2 });
				await p.call("extend-handlers", "on-menu-command", ["quick-tags-menu", "quick-tags.add", undefined, ctx]);
				const dialog = calledWith(p, "ui.open-dialog")[0]?.args[0] as any;
				check(dialog, "opens a dialog via ui.open-dialog");
				const dialogTree = JSON.parse(dialog?.content ?? "{}");
				check(dialogTree?.root?.type === "form", "the dialog JSON tree has a form root", dialogTree);
				const input = dialogTree?.root?.children?.[0]?.children?.find((n: any) => n.type === "text-input");
				eq(input?.name, "tags", "with a named text input");
				eq(dialog?.buttons?.map((b: any) => b.id), ["cancel", "ok"], "and Cancel / OK buttons");

				await sendDialogClose(p, lastDialogId, "ok", [{ name: "tags", value: { tag: "text", val: " alpha, beta;gamma ,, alpha " } }]);
				const applied = calledWith(p, "library.apply");
				eq(applied.length, 1, "one library.apply call");
				const change = (applied[0]?.args[0] as any[])?.[0];
				eq(change?.tag, "add-tags", "a add-tags change");
				eq(change?.val?.items, ["AAAA1111", "BBBB2222"], "for the selected items");
				eq(change?.val?.tags, [{ name: "alpha", kind: "manual" }, { name: "beta", kind: "manual" }, { name: "gamma", kind: "manual" }], "with the parsed, de-duplicated tags");
				eq(calledWith(p, "ui.show-toast").length, 1, "a toast confirms");
				check(JSON.stringify(calledWith(p, "ui.show-toast")[0]?.args[0], repl).includes("Added 3 tags to 2 items"), "toast text");

				// cancel: nothing is written
				await p.call("extend-handlers", "on-menu-command", ["quick-tags-menu", "quick-tags.add", undefined, ctx]);
				await sendDialogClose(p, lastDialogId, "cancel", []);
				eq(calledWith(p, "library.apply").length, 1, "cancel writes nothing");

				// another menu or entry is ignored; a truncated selection is fetched through extend.list-selected-items
				await p.call("extend-handlers", "on-menu-command", ["other-menu", "x", undefined, ctx]);
				await p.call("extend-handlers", "on-menu-command", ["quick-tags-menu", "quick-tags.add", undefined, emptyCtx({ items: ["AAAA1111"], itemCount: 3, itemsTruncated: true })]);
				await sendDialogClose(p, lastDialogId, "ok", [{ name: "tags", value: { tag: "text", val: "z" } }]);
				const last = (calledWith(p, "library.apply")[1]?.args[0] as any[])?.[0];
				eq(last?.val?.items, ["KEY00000", "KEY00001", "KEY00002"], "truncated selection is completed");
				// functions it does not implement answer with defaults
				eq(await p.call("extend-handlers", "on-tab-closing", ["t"]), true, "defaults for the rest (on-tab-closing)");
				check(await stillRunning(p), "plugin is still running");
			} finally {
				await p.shutdown();
			}
		},
	},
	{
		// The plugin's own tool code: startup registers the run-time tool with a valid definition, and `mcp-handler.on-mcp-call` runs
		// both tools against a stubbed library. The server side (consent switch, tool list, argument checks, grants) belongs to the
		// runtime and its tests, not to this plugin.
		name: "mcp-tools",
		build: (out) => buildJsPlugin({ dir: join(here, "mcp-tools"), out, log: (l) => console.error("   ", l) }),
		async run(out) {
			const tagged: Record<string, number> = { imaging: 2, ml: 1 };
			const known = new Set(["BBBBBBB2"]);
			const p = await open(out, {
				"library.count-items": (query: { tags?: string[] }) => tagged[query.tags?.[0] ?? ""] ?? 0,
				"library.get-summaries": (keys: string[]) => keys.map((k) => (known.has(k) ? summary(k) : undefined)),
				"library.apply": () => ({ created: [], changed: 1 }),
			});
			try {
				check(p.info.failure === null, "plugin runs");
				const reg = calledWith(p, "mcp.register-tool")[0];
				const tool = reg?.args[0] as any;
				eq(tool?.name, "add_tag", "startup registers the run-time tool add_tag");
				check(reg?.error === undefined, "the runtime accepts the tool definition", reg?.error);
				const schema = typeof tool?.inputSchema === "string" ? JSON.parse(tool.inputSchema) : tool?.inputSchema;
				eq(schema?.required, ["item", "tag"], "input schema comes from register-tool");
				eq(tool?.annotations?.readOnly ?? tool?.annotations?.readOnlyHint ?? false, false, "add_tag is not read-only");

				const call = async (name: string, a: unknown) => JSON.parse(String(await p.call("mcp-handler", "on-mcp-call", [name, JSON.stringify(a)])));
				eq(await call("count_tagged", { tag: "imaging" }), { tag: "imaging", count: 2 }, "count_tagged counts the items that have the tag");
				eq((await call("count_tagged", { tag: "ml" })).count, 1, "another tag");
				eq((await call("count_tagged", { tag: "nothing-has-this" })).count, 0, "an unused tag");

				const added = await call("add_tag", { item: "BBBBBBB2", tag: "from-agent" });
				eq(added, { item: "BBBBBBB2", tag: "from-agent", added: true }, "add_tag result");
				const change = (calledWith(p, "library.apply").at(-1)?.args[0] as any[])?.[0];
				eq(change?.tag, "add-tags", "add_tag writes an add-tags change");
				eq([change?.val?.items, change?.val?.tags], [["BBBBBBB2"], [{ name: "from-agent", kind: "manual" }]], "for that item and tag");

				// an error the plugin returns (not-found) carries its message
				const missing = await p.call("mcp-handler", "on-mcp-call", ["add_tag", JSON.stringify({ item: "ZZZZZZZZ", tag: "x" })]).then(() => undefined, (e) => e.payload);
				eq(missing?.tag, "not-found", "unknown item: not-found");
				check(String(missing?.val).includes("no item ZZZZZZZZ"), "with the plugin's message", missing);
				check(await stillRunning(p), "plugin is still running after errors");
			} finally {
				await p.shutdown();
			}
		},
	},
	{
		name: "highlight-export",
		build: (out) => buildPlugin({ dir: join(here, "highlight-export"), out, log: (l) => console.error("   ", l) }),
		async run(out) {
			const annotation = (key: string, kind: string, text: string | undefined, comment: string, sortIndex: string, page: string) => ({
				key,
				library: 1,
				attachment: "ATT00001",
				kind,
				color: "#ffd400",
				text,
				comment,
				pageLabel: page,
				sortIndex,
				position: { pageIndex: 0, rects: [], nextPageRects: [], paths: [], width: undefined, fontSize: undefined, rotation: undefined, selector: undefined },
				tags: [],
				authorName: undefined,
				isExternal: false,
				readOnly: false,
				hasImage: false,
				dateAdded: 1n,
				dateModified: 1n,
			});
			const all = [
				annotation("ANN00002", "highlight", "Second <highlight> & more", "my comment", "00002|000000|00000", "2"),
				annotation("ANN00001", "highlight", "First highlight", "", "00001|000000|00000", "1"),
				annotation("ANN00003", "note", undefined, "a sticky note", "00003|000000|00000", "3"),
			];
			const p = await open(out, {
				"reader.register-listener": ok,
				"reader.unregister": ok,
				"annotations.list-annotations": () => all,
				"library.apply": () => ({ created: ["NOTE0001"], changed: 1 }),
				"ui.show-toast": () => 1n,
			});
			try {
				const regs = calledWith(p, "reader.register-listener").map((c) => c.args[0] as any);
				eq(regs.map((r) => r.id), ["highlight-export.toolbar", "highlight-export.annotation"], "registers two reader listeners");
				eq(regs[0]?.target, { tag: "slot", val: "toolbar" }, "the first is a toolbar button");
				eq(regs[1]?.target, { tag: "menu", val: "annotation" }, "the second is the annotation context menu");
				eq(regs.map((r) => r.staticMenu.map((e: any) => e.id)), [["export-all"], ["export-selected"]], "each with its entry");

				const reader = { id: "reader-1", kind: "pdf", attachment: { library: 1, key: "ATT00001" }, parentItem: "PARENT01", tabId: "tab-1", window: 1, title: "A <Paper>", readOnly: false, selected: true };
				// toolbar: all highlights/underlines of the attachment become one note under the parent
				await p.call("reader-events", "on-menu-command", ["highlight-export.toolbar", "export-all", { reader, params: { tag: "view" } }]);
				const first = (calledWith(p, "library.apply")[0]?.args[0] as any[])?.[0];
				eq(first?.tag, "create-item", "toolbar creates an item");
				const data = JSON.parse(first?.val?.data ?? "{}");
				eq([data.itemType, data.parentItem], ["note", "PARENT01"], "a note under the parent");
				check(data.note?.includes("<h1>Annotations: A &lt;Paper&gt;</h1>"), "note title is escaped", data.note);
				check(data.note?.indexOf("First highlight") < data.note?.indexOf("Second &lt;highlight&gt; &amp; more"), "annotations are in reading order", data.note);
				check(!data.note?.includes("sticky"), "toolbar export is highlights only", data.note);
				check(data.note?.includes("my comment (p. 2)"), "comment with page label", data.note);
				check(calledWith(p, "log.write").some((c) => String(c.args[1]).includes("2 annotation(s)")), "the log counts them");
				const toasts = calledWith(p, "ui.show-toast");
				eq(toasts.length, 1, "shows a toast after toolbar export");
				check(JSON.stringify(toasts[0]?.args[0], repl).includes("Exported 2 annotation(s) to a new note."), "toast text counts exported annotations");

				// context menu: exactly the annotations the menu was opened on (here the note one too)
				await p.call("reader-events", "on-menu-command", [
					"highlight-export.annotation",
					"export-selected",
					{ reader, params: { tag: "annotation", val: { annotations: [all[2]], current: "ANN00003", fromView: true, popup: false } } },
				]);
				const second = (calledWith(p, "library.apply")[1]?.args[0] as any[])?.[0];
				check(JSON.parse(second?.val?.data ?? "{}").note?.includes("a sticky note"), "context menu exports the chosen annotations");
				eq(calledWith(p, "ui.show-toast").length, 2, "shows a second toast after context menu export");
				// other listener ids and commands do nothing
				await p.call("reader-events", "on-menu-command", ["someone-else", "export-all", { reader, params: { tag: "view" } }]);
				eq(calledWith(p, "library.apply").length, 2, "unknown listener is ignored");
				check(await stillRunning(p), "plugin is still running");
			} finally {
				await p.shutdown();
			}
		},
	},
];

// ---- main ----------------------------------------------------------------------------------------------------------------

async function freeMiB(path: string): Promise<number | undefined> {
	const root = /^[A-Za-z]:/.test(resolve(path)) ? resolve(path).slice(0, 2) + "/" : resolve(path);
	for (const flag of ["-m", "-BM"]) {
		const p = Bun.spawn(["df", flag, root], { stdout: "pipe", stderr: "ignore" });
		const text = await new Response(p.stdout).text();
		if ((await p.exited) !== 0) continue;
		const cols = text.trim().split("\n").pop()?.trim().split(/\s+/);
		const n = cols ? parseInt(cols[3] ?? "", 10) : NaN;
		if (Number.isFinite(n)) return n;
	}
	return undefined;
}

const free = await freeMiB(process.env.TEMP ?? "/tmp");
if (free !== undefined && free < 9216) {
	console.error(`only ${free} MiB free; a Rust build needs more than 9216 MiB free. Free some space and run again.`);
	process.exit(3);
}

await rm(scratch, { recursive: true, force: true });
await mkdir(scratch, { recursive: true });
const t0 = Date.now();
const selected = samples.filter((s) => !only || s.name === only);
if (!selected.length) {
	console.error(`unknown sample ${only}`);
	process.exit(2);
}
try {
	for (const s of selected) {
		const out = resolve(scratch, s.name);
		console.log(`== ${s.name}: build`);
		const t1 = Date.now();
		try {
			await s.build(out);
		} catch (e) {
			failures++;
			console.error(`  FAIL build of ${s.name}: ${(e as Error).message}`);
			continue;
		}
		console.log(`   built in ${((Date.now() - t1) / 1000).toFixed(1)} s; run`);
		try {
			await s.run(out);
		} catch (e) {
			failures++;
			console.error(`  FAIL ${s.name} threw: ${(e as Error).stack ?? e}`);
		}
	}
} finally {
	if (!keep) await rm(scratch, { recursive: true, force: true });
}
console.log(`${failures === 0 ? "PASS" : "FAIL"}: ${checks} checks, ${failures} failed, ${((Date.now() - t0) / 1000).toFixed(0)} s`);
process.exit(failures === 0 ? 0 : 1);

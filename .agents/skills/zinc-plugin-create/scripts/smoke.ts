#!/usr/bin/env bun
// Load a BUILT plugin folder (manifest.json + plugin.wasm) into Zinc's own plugin runtime (the Rust crate zn-wasm-runtime, the same
// Wasmtime host the app uses), run `startup`, and show what the plugin registered and called. No app window, no real library, no ports:
// the imports in DEFAULT_ANSWERS (and the ones you pass) are stubs defined here; every other import runs Zinc's real handler against a
// throwaway in-memory library. The runtime lives in a temp folder that is deleted at the end.
//
//   bun smoke.ts <built dir> [--call <iface>.<fn> '<json array of args>'] ...
//   e.g. bun smoke.ts dist --call extend-handlers.on-menu-command '["hello-menu","hello.hello",null,{"window":1,"tab":{"id":"library","kind":"library"},"rows":[],"items":[],"itemCount":0,"itemsTruncated":false,"editable":true}]'
//
// As a module (see ../assets/plugin.test.ts) it exports openPlugin() and builders for the records callbacks take.
// Values are JSON: camelCase fields, enums as strings, variants as { tag, val }, option as value or undefined/null, u64 as a number
// (a bigint you pass is sent as a number). In --call JSON a number written as "123n" is sent as a number.
//
// The runner is the `plugin_run` example of zn-wasm-runtime. Build it once (debug profile):
//   cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run
// or let the first run do it (`cargo run`), or set ZN_PLUGIN_RUN to a built binary.
import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
// Types only (erased at run time): the kit is imported by a path found at run time, so this file also works from a copied skill folder.
import type * as KitRunner from "../../../../tools/plugin-kit/src/runner";
import type { Answers, PluginRun as OpenPlugin } from "../../../../tools/plugin-kit/src/runner";

function findZinc(): string {
	for (const c of [process.env.ZINC_ROOT, process.cwd(), import.meta.dir].filter(Boolean) as string[]) {
		let d = resolve(c);
		for (let i = 0; i < 10; i++) {
			if (existsSync(join(d, "plugin-api", "wit", "world.wit"))) return d;
			const up = dirname(d);
			if (up === d) break;
			d = up;
		}
	}
	throw new Error("cannot find the Zinc root (the folder with plugin-api/wit): set ZINC_ROOT or run from inside the checkout");
}
export const zincRoot = findZinc();
// A run-time import on purpose: the skill may be copied out of the checkout, and the kit is found through ZINC_ROOT or the working folder.
const runner: typeof KitRunner = await import(pathToFileURL(join(zincRoot, "tools", "plugin-kit", "src", "runner.ts")).href);
export type { Answers, RecordedCall as Call, PluginRun as OpenPlugin } from "../../../../tools/plugin-kit/src/runner";

/**
 * Check a UI render result a callback returned (`{ content: { tag: "json" | "patch", val } }`) with the rules the app applies to every
 * tree and patch (unknown node kinds and bad props are errors). Returns an error text, or undefined when fine or not a UI result.
 */
export function checkRender(r: unknown): string | undefined {
	return runner.uiProblem(r);
}

const ok = () => undefined;
/** Answers that make a plugin's startup work. Your own `answers` override them. Every import not listed runs Zinc's real handler. */
export const DEFAULT_ANSWERS: Answers = {
	"extend.register-menu": ok,
	"extend.register-column": ok,
	"extend.register-columns": ok,
	"extend.register-section": ok,
	"extend.register-pref-pane": ok,
	"extend.register-shortcut": ok,
	"extend.register-toolbar-button": ok,
	"extend.invalidate-columns": ok,
	"extend.subscribe-events": ok,
	"reader.register-listener": ok,
	"reader.register-panel": ok,
	"reader.register-overlay": ok,
	"reader.unregister": ok,
	"prefs.observe": () => 1,
	"prefs.get": () => undefined,
	"prefs.set": ok,
	"prefs.set-many": ok,
	"prefs.clear": ok,
	"timers.set-timeout": () => 1,
	"timers.set-interval": () => 1,
	"timers.clear": ok,
	"library.apply": () => ({ created: [], changed: 0 }),
	"library.query-items": () => ({ total: 0, items: [] }),
	"library.count-items": () => 0,
	"notifier.subscribe": () => 1,
	"ui.refresh": ok,
	"ui.push": ok,
	"ui.show-toast": () => 1,
	"ui.open-dialog": () => 100, // see closeDialog() to deliver the user's answer
};

export const repl = (_: string, v: unknown) => (typeof v === "bigint" ? `${v}n` : v instanceof Uint8Array ? `<${v.length} bytes>` : v);
export const show = (v: unknown, max = 600) => {
	const s = JSON.stringify(v, repl) ?? "undefined";
	return s.length > max ? s.slice(0, max) + "..." : s;
};

export interface OpenOptions {
	/** Print the plugin's own log lines. Default true. */
	echoLog?: boolean;
	callTimeoutMs?: number;
	/** Milliseconds for the install and `startup` (a cold `cargo run` builds the runner first). Default 600000. */
	openTimeoutMs?: number;
	/** Also grant the manifest's optional permissions. Default false. */
	grantOptional?: boolean;
}

/** Load the built folder, grant the permissions its manifest requires, run `startup`. Throws when `startup` fails. */
export async function openPlugin(builtDir: string, answers: Answers = {}, o: OpenOptions = {}): Promise<OpenPlugin> {
	return runner.openPluginRun(builtDir, { ...DEFAULT_ANSWERS, ...answers }, o);
}

// ---- builders for callback arguments (all required fields set: a missing one is an error) ----------------------------

export const NO_MODS = { shift: false, ctrl: false, alt: false, meta: false };
/** `extend-handlers.on-menu-command` context. */
export const menuContext = (over: Record<string, unknown> = {}) => ({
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
/** `ui-events.mount` context for an item pane section (`params` is JSON). */
export const viewContext = (view: string, params: unknown = {}, surface = "item-pane-section") => ({
	view,
	surface,
	params: JSON.stringify(params),
	theme: "light",
	width: undefined,
	height: undefined,
	locale: "en-US",
});
/** `ui-events.on-event` argument for a button press (or another kind). */
export const uiEvent = (handler: string, kind = "press", payload: unknown = { tag: "none" }) => ({ handler, nodeKey: undefined, kind, modifiers: NO_MODS, payload, rev: 0n });
/** Deliver the two `close` events a dialog sends: the pressed button, then the form values. `values`: `[{ name, value: { tag: "text", val } }]`. */
export async function closeDialog(p: OpenPlugin, instance: bigint | number, button: string | undefined, values: { name: string; value: { tag: string; val?: unknown } }[] = []) {
	const base = { handler: button ?? "", nodeKey: undefined, kind: "close", modifiers: NO_MODS, rev: 0n };
	await p.call("ui-events", "on-event", [instance, { ...base, payload: button === undefined ? { tag: "none" } : { tag: "button", val: button } }]);
	await p.call("ui-events", "on-event", [instance, { ...base, payload: { tag: "form", val: values } }]);
}
/** An `item-summary` for `library.get-summaries` / `query-items` stubs. */
export const itemSummary = (key: string, over: Record<string, unknown> = {}) => ({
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

// ---- CLI -------------------------------------------------------------------------------------------------------------
if (import.meta.main) {
	const args = process.argv.slice(2);
	const take = (flag: string) => {
		const i = args.indexOf(flag);
		return i >= 0 ? args.splice(i, 2)[1] : undefined;
	};
	const callSpecs: { name: string; json?: string }[] = [];
	for (let i = args.indexOf("--call"); i >= 0; i = args.indexOf("--call")) {
		const [, name, json] = args.splice(i, 3);
		callSpecs.push({ name, json });
	}
	const dir = args[0];
	if (!dir) {
		console.error("usage: bun smoke.ts <built dir> [--call iface.fn '<json args>']");
		process.exit(2);
	}
	let code = 0;
	const p = await openPlugin(dir).catch((e) => {
		console.error(`FAIL load/startup: ${e?.message ?? e}${e?.payload ? " " + show(e.payload) : ""}`);
		process.exit(1);
	});
	try {
		console.log(`loaded ${p.id}; startup ran`);
		const interesting = p.calls.filter((c) => c.iface !== "log");
		console.log(`import calls during startup (${interesting.length}):`);
		for (const c of interesting) console.log(`  ${c.iface}.${c.fn} ${show(c.args)}`);
		for (const s of callSpecs) {
			const [iface, fn] = s.name.split(".");
			const argv = JSON.parse(s.json ?? "[]", (_k, v) => (typeof v === "string" && /^\d+n$/.test(v) ? BigInt(v.slice(0, -1)) : v === null ? undefined : v));
			const before = p.calls.length;
			try {
				const r = await p.call(iface, fn, argv);
				console.log(`call ${s.name} -> ${show(r)}`);
				const bad = checkRender(r);
				if (bad) {
					code = 1;
					console.log(`  UI TREE INVALID: ${bad}`);
				} else if (r?.content?.tag === "json" || r?.content?.tag === "patch") console.log("  ui tree: valid");
			} catch (e: any) {
				code = 1;
				console.log(`call ${s.name} FAILED: ${e?.message ?? e} ${e?.payload ? show(e.payload) : ""}`);
			}
			for (const c of p.calls.slice(before).filter((c) => c.iface !== "log")) console.log(`  import ${c.iface}.${c.fn} ${show(c.args)}`);
		}
		// the default stubs answer every `extend.register-*`, so the runtime keeps no contribution for them: count the recorded calls
		const registered = p.calls.filter((c) => (c.iface === "extend" || c.iface === "reader" || c.iface === "mcp") && c.fn.startsWith("register-"));
		console.log(`registered: ${registered.length} call(s) to extend/reader/mcp register-*; the runtime lists ${(await p.contributions()).length} contribution(s) (manifest-declared ones, and those of imports that were not stubbed)`);
	} finally {
		await p.shutdown();
	}
	process.exit(code);
}

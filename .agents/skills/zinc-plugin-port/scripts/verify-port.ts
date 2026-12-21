#!/usr/bin/env bun
// Build a ported plugin and run it in Zinc's own plugin runtime (the Rust crate zn-wasm-runtime: the same Wasmtime host the app uses)
// against a THROWAWAY in-memory library. Never touches the user's library (data/library.sqlite, the Zotero data folder), the user's
// installed plugins or ports 23119 / 23120: the runtime installs the plugin into a temp folder that is deleted at the end.
//
//   bun verify-port.ts <plugin dir> [--scenario <file.ts>] [--no-build] [--keep]
//
// What runs for real: the plugin's wasm in the runtime, and the host-side handlers (library, attachments, fulltext, net, notifier,
// cite, ...) against the in-memory library, which starts with three small items (t.items). What is stubbed: the Zinc-app-side
// interfaces (extend, ui, reader, prefs, l10n, app, ...). The stubs RECORD every call, so you can assert "startup registered a
// column, a menu with these entries, a pref pane".
//
// A scenario is a module with `export default async (t) => { ... }`. `t` gives you:
//   t.call(iface, fn, args)   call an exported function: t.call("extend-handlers", "on-menu-command", [menuId, entryId, undefined, ctx])
//   t.id                      the plugin id
//   t.calls                   every recorded import call: { iface, fn, args, result?, error? }
//   t.calledWith("iface.fn")  the recorded calls of one import
//   t.items                   keys of the three seeded items (a book, a journal article, a note-less article)
//   t.library.create(data)    add an item (item JSON, e.g. { itemType: "book", title: "..." }); returns the item detail with data.key
//   t.library.get(key)        read an item back (item detail: { data: { ... } })
//   t.host(iface, fn, args)   call any host import as the plugin would, with library and file access granted for that call
//   t.prefs                   Map of plain pref values the stub `prefs` interface serves (seeded from manifest default_prefs)
//   t.check(cond, what)       counts a failure instead of throwing
//   t.until(fn, ms, what)     poll until fn() is truthy
// Exit code 1 if any check failed. The scratch folder (%TEMP%\zn-verify-port-*) is deleted at the end unless --keep.
//
// Needs: the runner, built once in the debug profile (or let the first run do it with `cargo run`, or set ZN_PLUGIN_RUN to a binary):
//   cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run
// and `bun install` in tools/plugin-kit (componentize-qjs, for the JS build).
// If the runner itself breaks, say so and fall back to `bun plugin-api/samples/test.ts`-style stub tests (see references/verification.md).
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
// Types only (erased at run time): the kit is imported by a path found at run time, so this file also works from a copied skill folder.
import type * as KitRunner from "../../../../tools/plugin-kit/src/runner";
import type { Answers } from "../../../../tools/plugin-kit/src/runner";

const args = process.argv.slice(2);
const flag = (n: string) => args.includes(n);
const opt = (n: string) => (args.includes(n) ? args[args.indexOf(n) + 1] : undefined);
const pluginDir = args.find((a, i) => !a.startsWith("--") && args[i - 1] !== "--scenario");
if (!pluginDir) {
	console.error("usage: bun verify-port.ts <plugin dir> [--scenario <file.ts>] [--no-build] [--keep]");
	process.exit(2);
}

// repo root = the nearest parent holding tools/plugin-kit/ and plugin-api/ (or ZINC_ROOT)
let root = process.env.ZINC_ROOT ?? import.meta.dir;
while (!(existsSync(join(root, "tools", "plugin-kit")) && existsSync(join(root, "plugin-api")))) {
	const up = dirname(root);
	if (up === root) throw new Error("run this from inside the Zinc repo (or set ZINC_ROOT): no tools/plugin-kit/ + plugin-api/ above " + import.meta.dir);
	root = up;
}
const scratch = mkdtempSync(join(tmpdir(), "zn-verify-port-"));

let failures = 0;
const check = (cond: unknown, what: string) => {
	if (cond) console.log(`  ok   ${what}`);
	else {
		failures++;
		console.error(`  FAIL ${what}`);
	}
};
const until = async <T>(fn: () => T | undefined | false, ms = 5000, what = "condition"): Promise<T> => {
	const t0 = Date.now();
	for (; ;) {
		const v = fn();
		if (v) return v as T;
		if (Date.now() - t0 > ms) throw new Error(`timed out waiting for ${what}`);
		await Bun.sleep(25);
	}
};

const dir = resolve(pluginDir);
const manifestSrc = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
const language: string = manifestSrc.main?.language ?? (existsSync(join(dir, "Cargo.toml")) ? "rust" : "js");

// ---- build ------------------------------------------------------------------------------------------------------------------
// Run-time imports on purpose: the skill may be copied out of the checkout, and the kit is found by the path above.
const out = flag("--no-build") ? (existsSync(join(dir, "dist", "manifest.json")) ? join(dir, "dist") : dir) : join(scratch, "pkg");
if (!flag("--no-build")) {
	console.log(`building ${manifestSrc.id} (${language})`);
	if (language === "js") {
		const { buildJsPlugin } = await import(pathToFileURL(join(root, "plugin-api/sdk/js/scripts/build.ts")).href);
		await buildJsPlugin({ dir, out, log: (l: string) => console.error("  " + l) });
	} else {
		const { buildPlugin } = await import(pathToFileURL(join(root, "tools/plugin-kit/scripts/build-plugin.ts")).href);
		await buildPlugin({ dir, out, log: (l: string) => console.error("  " + l) });
	}
}

// ---- stubs for the Zinc-app side (extend, ui, reader, prefs, ...): record, answer neutrally ---------------------------------------
const runner: typeof KitRunner = await import(pathToFileURL(join(root, "tools/plugin-kit/src/runner.ts")).href);

const prefs = new Map<string, unknown>(Object.entries(manifestSrc.default_prefs ?? {}));
const wit = (f: string) => readFileSync(join(root, "plugin-api/wit", f), "utf8");
/** `iface: func` names of one interface block of a .wit file (so the stub list follows the WIT). */
function funcsOf(file: string, iface: string): string[] {
	const src = wit(file);
	const start = src.search(new RegExp(`^interface ${iface} \\{`, "m"));
	if (start < 0) return [];
	const end = src.indexOf("\n}\n", start);
	return [...src.slice(start, end).matchAll(/^\s+([a-z][a-z0-9-]*): func/gm)].map((m) => m[1]);
}
/** `pref-value` is a variant: flag(bool) | integer(s32) | text(string). t.prefs holds plain JS values. */
const toPrefValue = (v: unknown) => (v === undefined ? undefined : typeof v === "boolean" ? { tag: "flag", val: v } : typeof v === "number" ? { tag: "integer", val: v } : { tag: "text", val: String(v) });
const answers: Record<string, Record<string, (...a: unknown[]) => unknown>> = {
	prefs: {
		get: (k) => toPrefValue(prefs.get(k as string)),
		"get-all": () => [...prefs].map(([key, value]) => ({ key, value: toPrefValue(value) })),
		set: (k, v) => void prefs.set(k as string, (v as { val?: unknown } | undefined)?.val),
		clear: (k) => void prefs.delete(k as string),
		"has-user-value": () => false,
		observe: () => 1,
	},
	extend: {
		"list-selected-items": () => [],
		"get-context": () => {
			throw { tag: "unavailable", val: "no window in the harness" };
		},
	},
};
const zincIfaces: [string, string][] = [
	["extend", "extend.wit"], ["ui", "ui.wit"], ["reader", "reader.wit"], ["note-editor", "reader.wit"], ["annotations", "reader.wit"],
	["prefs", "lifecycle.wit"], ["l10n", "lifecycle.wit"], ["app", "lifecycle.wit"], ["plugins", "lifecycle.wit"], ["permissions", "lifecycle.wit"],
	["secrets", "lifecycle.wit"], ["clipboard", "lifecycle.wit"], ["shell", "lifecycle.wit"],
];
const stubs: Answers = {};
for (const [iface, file] of zincIfaces) {
	for (const fn of funcsOf(file, iface)) {
		// undefined suits `result<_, error>`, `option` and `()`; set an answer above when a plugin needs a real value
		stubs[`${iface}.${fn}`] = answers[iface]?.[fn] ?? (() => undefined);
	}
}

// ---- run ----------------------------------------------------------------------------------------------------------------------
const plugin = await runner.openPluginRun(out, stubs, { echoLog: true, openTimeoutMs: 900_000 }).catch((e: Error) => {
	console.error(`FAIL load/startup: ${e.message}`);
	rmSync(scratch, { recursive: true, force: true });
	process.exit(1);
});
const id = plugin.id;
const host = (iface: string, fn: string, a: unknown[] = []) => plugin.importHost(iface, fn, a, { elevate: true });
const library = {
	create: async (data: Record<string, unknown>) => {
		const change = { tag: "create-item", val: { data: JSON.stringify(data) } };
		const result = (await host("library", "apply", [[change], { skipNotify: false }])) as { created: string[] };
		return { data: { key: result.created[0]! } };
	},
	get: async (key: string) => {
		const [json] = (await host("library", "get-items", [[key], { includeChildren: false, includeTrashed: true }])) as (string | null)[];
		return { data: JSON.parse(json ?? "{}") as Record<string, unknown> };
	},
};
try {
	console.log(`started ${id}`);
	const regs = plugin.calls.filter((c) => /^(register|open|show|subscribe)/.test(c.fn) || c.iface === "notifier");
	console.log("registrations made in startup:");
	for (const c of regs) console.log(`  ${c.iface}.${c.fn} ${JSON.stringify(c.args, (_, v) => (typeof v === "bigint" ? `${v}n` : v)).slice(0, 220)}`);
	check(true, "startup completed");

	const items: string[] = [];
	for (const data of [{ itemType: "book", title: "Seed book" }, { itemType: "journalArticle", title: "Seed article" }, { itemType: "journalArticle", title: "Second seed article" }]) {
		items.push((await library.create(data)).data.key);
	}

	const scenario = opt("--scenario");
	if (scenario) {
		const mod = await import(pathToFileURL(resolve(scenario)).href); // the scenario file is chosen at run time
		await mod.default({
			id,
			plugin,
			call: plugin.call,
			calls: plugin.calls,
			calledWith: plugin.calledWith,
			items,
			library,
			host,
			prefs,
			check,
			until,
		});
	}
} catch (e) {
	failures++;
	console.error("FAILED:", e);
} finally {
	await plugin.shutdown().catch(() => { });
	if (!flag("--keep")) {
		try {
			rmSync(scratch, { recursive: true, force: true });
		} catch { }
	} else console.log(`kept ${scratch}`);
}
console.log(failures ? `${failures} failure(s)` : "all checks passed");
process.exit(failures ? 1 : 0);

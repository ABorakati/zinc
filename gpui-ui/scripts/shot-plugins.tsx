// Headless run of real Zotero plugins (.xpi) inside Zinc (src/plugins): no window opens, nothing is built.
//   bun scripts/shot-plugins.tsx [name ...]      (names: folders of the corpus; default all of them)
// For each plugin of the corpus (os.tmpdir()/zn-plugin-corpus/<name>, read-only third-party code): load it into the plugin system of a
// headless <App/> whose in-process core runs on the test library COPY (os.tmpdir()/zn-plugins/library.sqlite), run startup (plugins
// add themselves to the already-open main window from there), then exercise what it registered: the item context menu, the Classic
// table with its columns, the item pane with its sections and Info rows, its Settings pane. Screenshots go to
// os.tmpdir()/zn-plugins/shots (ZN_SHOTS). The Zotero object and the main window plugins see are wrapped in a Proxy that records every
// property they read that does not exist. Then shutdown, and a check that everything it registered is gone. Prints one line per
// plugin and writes shots/report.json. Plugins whose manifest excludes Zotero 10 are loaded anyway ("forced") to exercise them.
import { WORK } from "./_plugins-env";
import "./_shell-env";
import { readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { boot, SHOTS, sleep } from "./shell-shot-lib";
import { apiRequest } from "../src/api";
import { openItemMenu } from "../src/cards/menus";
import type { ItemRow } from "../src/contracts";
import { goToSection } from "../src/itempane/kit";
import { appUiHooks } from "../src/plugins/appHooks";
import { ZOTERO_VERSION, type PluginElement, type PluginNode, type PluginWindow, type ZoteroGlobal } from "../src/plugins/contract";
import { mainWindowAnchors } from "../src/plugins/dom/index";
import { defaultCorpusDir, incompatibility } from "../src/plugins/loader/index";
import { createPluginSystem } from "../src/plugins/system";
import { readerPlugins } from "../src/reader/plugins";
import {
	appActions,
	collectionActions,
	infoRows,
	itemActions,
	itemColumns,
	itemPaneSections,
	settingsSections,
	type ItemActionContext,
} from "../src/registry";
import { gotoSection } from "../src/settings";
import { closeSettings, openSettings } from "../src/shell/layout";
import { columnLayout } from "../src/table/layout";
import { closeMenus } from "../src/ui/core";

const CORPUS = defaultCorpusDir();
const wanted = process.argv.slice(2);
const names = readdirSync(CORPUS)
	.filter((n) => statSync(join(CORPUS, n)).isDirectory())
	.filter((n) => !wanted.length || wanted.includes(n))
	.sort();

// ---- missing-property recorder: what plugin code reads from Zotero / the window that Zinc does not have ----
let current = "";
const missing = new Map<string, Set<string>>();
const defined = new Set<string>();
const errors = new Map<string, string[]>();
/** reads that are feature probes or engine internals, not API gaps */
const IGNORE = new Set([
	"then",
	"toJSON",
	"constructor",
	"prototype",
	"length",
	"name",
	"inspect",
	"nodeType",
	"$$typeof",
	"asymmetricMatch",
]);
const record = (path: string) => {
	if (!current) return;
	let s = missing.get(current);
	if (!s) missing.set(current, (s = new Set()));
	s.add(path);
};
const isPlain = (v: unknown): v is Record<string, unknown> => {
	if (typeof v !== "object" || v === null || Array.isArray(v)) return false;
	const proto = Object.getPrototypeOf(v);
	return proto === Object.prototype || proto === null;
};
const proxies = new WeakMap<object, object>();
/** A recording view of `obj`. Prototype methods are bound to the real object; plain sub-objects are wrapped too (Zotero.Items...). */
function recording<T extends object>(obj: T, path: string, depth = 0): T {
	const known = proxies.get(obj);
	if (known) return known as T;
	const p = new Proxy(obj, {
		get(t, k) {
			if (typeof k !== "string") return Reflect.get(t, k, t);
			if (!(k in t)) {
				if (!IGNORE.has(k)) record(`${path}.${k}`);
				return undefined;
			}
			const v = Reflect.get(t, k, t);
			if (typeof v === "function" && !Object.hasOwn(t, k)) return v.bind(t);
			if (depth < 3 && isPlain(v)) return recording(v, `${path}.${k}`, depth + 1);
			return v;
		},
		// names plugin code defines itself (Zotero.BetterNotes, window.ztoolkit) are not gaps even if read before they are set
		set(t, k, v) {
			if (typeof k === "string") defined.add(`${path}.${k}`);
			return Reflect.set(t, k, v, t);
		},
		defineProperty(t, k, d) {
			if (typeof k === "string") defined.add(`${path}.${k}`);
			return Reflect.defineProperty(t, k, d);
		},
		deleteProperty(t, k) {
			if (typeof k === "string") defined.add(`${path}.${k}`);
			return Reflect.deleteProperty(t, k);
		},
	});
	proxies.set(obj, p);
	return p;
}

// ---- the app ----
for (const f of readdirSync(SHOTS)) if (f.endsWith(".png") || f === "report.json") rmSync(join(SHOTS, f), { force: true });
const { t, store, settle } = await boot({ width: 1500, height: 1250 });
await import("../src/features"); // the feature modules, as start.tsx registers them: the menus the plugins add to are the real ones
await import("../src/plugins/app"); // Settings > Plugins
store.setViewMode("table");
store.setMode("light");
await settle(500);
const r = t.renderer;
const shot = async (name: string) => {
	await settle(500);
	const file = join(SHOTS, `${name}.png`);
	r.captureScreenshot(file);
	return file;
};

const runDir = join(WORK, "run");
rmSync(runDir, { recursive: true, force: true });
const sys = await createPluginSystem({
	request: apiRequest,
	ui: appUiHooks(),
	rowOf: appUiHooks().rowOf,
	workDir: runDir,
	sourceRoots: [],
	startupTimeoutMs: 15_000,
	log: (level, message, pluginId) => {
		if (level !== "warn" && level !== "error") return;
		const who = current || pluginId || "?";
		errors.set(who, [...(errors.get(who) ?? []), `${level}: ${message.split("\n").slice(0, 3).join(" | ")}`]);
	},
	wrapZotero: (z) => recording(z, "Zotero") as ZoteroGlobal,
	wrapWindow: (w) => recording(w, "window") as PluginWindow,
});
const anchors = mainWindowAnchors(sys.document)!;

const snap = () => ({
	columns: itemColumns().map((c) => c.id),
	sections: itemPaneSections().map((s) => s.id),
	infoRows: infoRows().map((x) => x.id),
	itemMenu: itemActions().map((a) => a.id),
	collectionMenu: collectionActions().map((a) => a.id),
	appMenu: appActions().map((a) => a.id),
	settings: settingsSections().map((s) => s.id),
	reader: readerPlugins().map((p) => p.id),
});
type Snap = ReturnType<typeof snap>;
const diff = (a: Snap, b: Snap) =>
	Object.fromEntries(Object.entries(b).map(([k, ids]) => [k, ids.filter((id) => !a[k as keyof Snap].includes(id))])) as Snap;
const count = (s: Snap) => Object.values(s).reduce((n, l) => n + l.length, 0);
/** every element under the main window's root: what a plugin left in the DOM after shutdown */
const elements = (): Set<PluginNode> => {
	const out = new Set<PluginNode>();
	const walk = (n: PluginNode) => {
		out.add(n);
		n.childNodes.forEach(walk);
	};
	walk(sys.document.documentElement);
	return out;
};

/** a regular item of the list (rows load in pages; wait for the first one) */
async function pickRow(): Promise<{ row: ItemRow; index: number } | null> {
	for (let tries = 0; tries < 30; tries++) {
		for (let i = 0; i < Math.min(60, store.total()); i++) {
			const row = store.itemAt(i);
			if (row && row.itemType !== "note" && row.itemType !== "attachment") return { row, index: i };
		}
		await sleep(100);
	}
	return null;
}
const labelOf = (l: string | ((c: ItemActionContext) => string), ctx: ItemActionContext) => (typeof l === "function" ? l(ctx) : l);
const text = (v: unknown) => (typeof v === "function" ? (v as () => string)() : String(v));

interface Result {
	plugin: string;
	id: string;
	version: string;
	compat: string;
	state: string;
	error?: string;
	registered: Snap;
	ui: string[];
	shots: string[];
	missing: string[];
	errors: string[];
	leftover: string[];
}
const results: Result[] = [];

for (const name of names) {
	const dir = join(CORPUS, name);
	current = name;
	const manifest = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8").replace(/^﻿/, ""));
	const why = incompatibility(manifest, ZOTERO_VERSION);
	const res: Result = {
		plugin: name,
		id: "",
		version: String(manifest.version ?? ""),
		compat: why ? `forced (${why})` : "ok",
		state: "not loaded",
		registered: diff(snap(), snap()),
		ui: [],
		shots: [],
		missing: [],
		errors: [],
		leftover: [],
	};
	results.push(res);
	// no item selected while the plugin starts (as at Zinc's start): its sections are first built once it is fully up
	store.selectOnly(null);
	await settle(200);
	const before = snap();
	const domBefore = elements();
	const t0 = Date.now();
	let plugin;
	try {
		plugin = await sys.load(dir, { ignoreCompat: true });
	} catch (e) {
		res.state = "load failed";
		res.error = e instanceof Error ? e.message : String(e);
		continue;
	}
	res.id = plugin.id;
	await sys.start(plugin);
	res.state = plugin.state;
	if (plugin.error) res.error = plugin.error.split("\n").slice(0, 4).join(" | ");
	// template plugins finish their window UI asynchronously after startup returns
	await settle(1500);
	const reg = diff(before, snap());
	res.registered = reg;
	const startMs = Date.now() - t0;

	// ---- exercise what it registered ----
	const pick = await pickRow();
	if (pick) {
		const { row, index } = pick;
		store.selectOnly(row.key, index);
		await settle(600);
		const ctx: ItemActionContext = { keys: [row.key], item: row, view: store.view() };
		// item list columns (Classic table)
		if (reg.columns.length) {
			reg.columns.forEach((id) => columnLayout.toggle(id, true));
			await settle(600);
			res.shots.push(await shot(`${name}-table`));
			for (const id of reg.columns) {
				const c = itemColumns().find((x) => x.id === id);
				const vals = [0, 1, 2]
					.map((i) => store.itemAt(i))
					.filter((x): x is ItemRow => !!x)
					.map((x) => c?.value(x) ?? "");
				res.ui.push(`column "${c?.label}": ${JSON.stringify(vals)}`);
			}
		}
		// the item context menu (Zotero's main/library/item and zotero-itemmenu entries)
		if (reg.itemMenu.length) {
			const mine = itemActions().filter((a) => reg.itemMenu.includes(a.id));
			const shown = mine.filter((a) => a.visible?.(ctx) ?? true);
			res.ui.push(
				`item menu: ${shown.length}/${mine.length} shown: ${shown.map((a) => (a.submenu ? `${a.submenu} > ` : "") + labelOf(a.label, ctx)).join("; ")}`,
			);
			await openItemMenu({ x: 520, y: 40 }, row, index); // high up: the plugins' entries are at the end of a long menu
			res.shots.push(await shot(`${name}-itemmenu`));
			closeMenus();
			await settle(200);
		}
		// item pane sections and Info rows
		if (reg.sections.length || reg.infoRows.length) {
			const detail = await apiRequest<{ data: Record<string, unknown> }>("GET", `/items/${row.key}`).catch(() => null);
			for (const id of reg.infoRows) {
				const x = infoRows().find((y) => y.id === id);
				let v = "";
				try {
					v = detail && x ? x.value(detail.data as never) : "";
				} catch (e) {
					v = `threw: ${e}`;
				}
				res.ui.push(`info row "${x ? text(x.label) : id}" = ${JSON.stringify(v)}`);
			}
			for (const id of reg.sections) {
				const s = itemPaneSections().find((y) => y.id === id);
				res.ui.push(`item pane section "${s ? text(s.label) : id}"`);
			}
			goToSection(reg.sections.length ? `plugin:${reg.sections[0]}` : "info");
			await settle(800);
			res.shots.push(await shot(`${name}-itempane`));
		}
	}
	for (const id of reg.collectionMenu) res.ui.push(`collection menu: ${collectionActions().find((a) => a.id === id)?.label}`);
	for (const id of reg.appMenu) {
		const a = appActions().find((x) => x.id === id);
		res.ui.push(`${a?.menu} menu: ${a ? text(a.label) : id}${a?.when && !a.when() ? " (hidden)" : ""}`);
	}
	for (const id of reg.reader) res.ui.push(`reader plugin: ${id}`);
	// its Settings pane
	for (const id of reg.settings) {
		const s = settingsSections().find((x) => x.id === id);
		res.ui.push(`settings section "${s?.label}"`);
		openSettings();
		gotoSection(id);
		await settle(600);
		res.shots.push(await shot(`${name}-settings${reg.settings.length > 1 ? `-${reg.settings.indexOf(id)}` : ""}`));
		closeSettings();
		await settle(200);
	}
	const injected = anchors.all().map((a) => `${a.id}: ${a.nodes.map((n) => n.localName + (n.id ? `#${n.id}` : "")).join(", ")}`);
	if (injected.length) res.ui.push(`main window DOM: ${injected.join("; ")}`);
	if (!res.shots.length) res.shots.push(await shot(`${name}-app`));

	// ---- shutdown: everything it registered must go ----
	reg.columns.forEach((id) => columnLayout.toggle(id, false));
	await sys.stop(plugin);
	await settle(500);
	const after = snap();
	res.leftover = Object.entries(after).flatMap(([k, ids]) =>
		ids.filter((id) => !before[k as keyof Snap].includes(id)).map((id) => `${k}:${id}`),
	);
	// <link rel="localization"> from insertFTLIfNeeded stays in Firefox too (and is shared by plugins): not a leak
	const domLeft = [...elements()].filter(
		(n) =>
			!domBefore.has(n) &&
			!((n as PluginElement).localName === "link" && (n as PluginElement).getAttribute("rel") === "localization"),
	);
	if (domLeft.length)
		res.leftover.push(
			`dom: ${domLeft
				.filter((n) => n.nodeType === 1)
				.map((n) => (n as PluginElement).localName + ((n as PluginElement).id ? `#${(n as PluginElement).id}` : ""))
				.join(", ")}`,
		);
	res.state = plugin.state === "shutdown" ? res.state : `${res.state} -> ${plugin.state}`;
	res.ui.unshift(`startup ${startMs} ms`);
	current = "";
	await sleep(200);
}

for (const res of results) {
	res.missing = [...(missing.get(res.plugin) ?? [])].filter((p) => !defined.has(p)).sort();
	res.errors = errors.get(res.plugin) ?? [];
}
await sys.close();

// ---- the app's own path (Settings > Plugins, src/plugins/app.tsx): install an .xpi, disable, enable, uninstall ----
const appChecks: string[] = [];
{
	const appDir = join(WORK, "app");
	rmSync(appDir, { recursive: true, force: true });
	process.env.ZN_PLUGINS_DIR = appDir; // app.tsx reads it on every call: <WORK>/app/plugins, <WORK>/app/plugin-data
	const app = await import("../src/plugins/app");
	const name = "actions-tags";
	const xpi = join(
		CORPUS,
		name,
		readdirSync(join(CORPUS, name)).find((f) => f.endsWith(".xpi"))!,
	);
	const check = (what: string, ok: boolean) => appChecks.push(`${ok ? "ok" : "FAIL"} ${what}`);
	const before = snap();
	current = `app:${name}`;
	await app.installPlugin(xpi);
	await settle(1500);
	const row = () => app.pluginRows()[0];
	check(`install: ${row()?.name} ${row()?.state}`, row()?.state === "started" && count(diff(before, snap())) > 0);
	openSettings();
	gotoSection("plugins");
	await settle(600);
	await shot("app-settings-plugins");
	closeSettings();
	await app.setPluginEnabled(row()!.id, false);
	await settle(300);
	check(
		`disable: ${row()?.state}, registrations left ${count(diff(before, snap()))}`,
		row()?.state === "disabled" && count(diff(before, snap())) === 0,
	);
	await app.setPluginEnabled(row()!.id, true);
	await settle(1500);
	check(`enable: ${row()?.state}`, row()?.state === "started" && count(diff(before, snap())) > 0);
	const id = row()!.id;
	await app.uninstallPlugin(id);
	await settle(300);
	check(
		`uninstall: ${app.pluginRows().length} installed, registrations left ${count(diff(before, snap()))}`,
		app.pluginRows().length === 0 &&
			count(diff(before, snap())) === 0 &&
			!readdirSync(join(appDir, "plugins")).some((f) => f !== "state.json"),
	);
	current = "";
}

for (const r of results) {
	const reg = count(r.registered);
	console.log(
		`${r.plugin} ${r.version}: compat=${r.compat === "ok" ? "ok" : "forced"} state=${r.state}${r.error ? ` (${r.error.slice(0, 160)})` : ""}` +
			` registered=${reg} [${Object.entries(r.registered)
				.filter(([, l]) => l.length)
				.map(([k, l]) => `${k}:${l.length}`)
				.join(
					" ",
				)}] missing=${r.missing.length} errors=${r.errors.length} shutdown=${r.leftover.length ? `LEFT ${r.leftover.join(", ")}` : "clean"}`,
	);
}
for (const c of appChecks) console.log(`app (Settings > Plugins): ${c}`);
const report = join(SHOTS, "report.json");
writeFileSync(report, JSON.stringify({ plugins: results, app: appChecks }, null, 2));
console.log("report:", report);
process.exit(0);

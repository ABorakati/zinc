// Tests of the official-API managers against the real registries, with a fake host and a tiny fake DOM (the real dom/ and zotero/
// layers are built separately). Run: bun test src/plugins/managers
import { beforeEach, describe, expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	appActions,
	collectionActions,
	infoRows,
	itemActions,
	itemColumns,
	itemPaneSections,
	settingsSections,
	type ItemActionContext,
} from "../../registry";
import { createRoot } from "solid-js";
import { readerPlugins, trackOpenReader, type ReaderContext } from "../../reader/plugins";
import { getColumn, isKnownColumn, registeredColumn } from "../../table/defs";
import type { ItemRow } from "../../contracts";
import type { PluginElement, PluginHostServices, ZoteroGlobal } from "../contract";
import { setDomLayer, setInternalsAccessor } from "./bridge";
import { installManagers } from "./index";
import { bindPreferences } from "./prefs";

// ---- fakes ----

class El {
	children: El[] = [];
	attrs = new Map<string, string>();
	listeners = new Map<string, ((e: unknown) => void)[]>();
	style: Record<string, string> = {};
	innerHTML = "";
	textContent: string | null = null;
	constructor(public localName: string) {}
	appendChild(c: El) {
		this.children.push(c);
		return c;
	}
	append(...n: (El | string)[]) {
		for (const x of n) this.children.push(typeof x === "string" ? Object.assign(new El("#text"), { textContent: x }) : x);
	}
	getAttribute(n: string) {
		return this.attrs.get(n) ?? null;
	}
	setAttribute(n: string, v: string) {
		this.attrs.set(n, v);
	}
	removeAttribute(n: string) {
		this.attrs.delete(n);
	}
	addEventListener(t: string, fn: (e: unknown) => void) {
		this.listeners.set(t, [...(this.listeners.get(t) ?? []), fn]);
	}
	fire(t: string) {
		for (const f of this.listeners.get(t) ?? []) f({ type: t });
	}
	remove() {}
}
const asEl = (e: El) => e as unknown as PluginElement;
const fakeDom = {
	createPluginDocument: () =>
		({
			createElement: (t: string) => new El(t),
			createElementNS: (_ns: string, t: string) => new El(t),
			body: new El("body"),
			l10n: undefined,
		}) as never,
	// the "markup" parses to one div whose text is the markup, which is enough to see it was parsed and appended
	parsePluginMarkup: (_d: unknown, markup: string) => Object.assign(new El("div"), { textContent: markup }) as never,
	renderPluginDom: () => ({}) as never,
};

const logs: string[] = [];
const prefs = new Map<string, string | number | boolean>();
const shutdownCbs: ((id: string) => void)[] = [];
let workDir = "";
const host: PluginHostServices = {
	request: async () => ({}) as never,
	fetch: async () => new Response(""),
	prefs: {
		get: (n) => prefs.get(n),
		set: (n, v) => void prefs.set(n, v),
		clear: (n) => void prefs.delete(n),
		setDefault: () => {},
		observe: () => () => {},
	},
	l10n: {
		addFiles: () => {},
		format: (id, args) =>
			id === "menu-hello"
				? { value: null, attributes: { label: `Hello ${(args as { n?: string } | undefined)?.n ?? ""}`.trim() } }
				: null,
	},
	ui: {
		selectedItemKeys: () => [],
		selectedCollectionKey: () => null,
		libraryId: () => 1,
		selectItem: () => {},
		openUrl: () => {},
		notify: () => {},
	},
	dataDir: "",
	profileDir: "",
	log: (level, msg, id) => void logs.push(`${level}:${id ?? ""}:${msg}`),
	resolveURI: (u) => (u.startsWith("rootURI/") ? join(workDir, u.slice("rootURI/".length)) : null),
	getMainWindow: () => null,
	plugins: () => [],
	onPluginShutdown: (cb) => {
		shutdownCbs.push(cb);
		return () => {};
	},
};

const PID = "test@example.com";
let zotero: ZoteroGlobal;
const z = () => zotero as Record<string, any>;
const shutdown = (id: string) => shutdownCbs.forEach((cb) => cb(id));
const row = (over: Partial<ItemRow> = {}): ItemRow => ({ key: "AAAA1111", itemType: "journalArticle", title: "A Title", ...over });

beforeEach(() => {
	// drop whatever a previous test left registered, then start clean
	shutdown(PID);
	shutdown("other@example.com");
	logs.length = 0;
	prefs.clear();
	shutdownCbs.length = 0;
	workDir = mkdtempSync(join(tmpdir(), "zn-managers-test-"));
	zotero = {};
	setDomLayer(fakeDom as never);
	setInternalsAccessor(null); // the stand-in items
	installManagers(zotero, host);
});

// ---- ItemTreeManager ----

describe("ItemTreeManager", () => {
	test("registerColumn adds a column whose cells come from dataProvider(item, dataKey)", () => {
		const id = z().ItemTreeManager.registerColumn({
			pluginID: PID,
			dataKey: "abbr",
			label: "Abbr",
			width: "90",
			dataProvider: (item: any, key: string) => `${key}:${item.getField("title")}`,
		});
		expect(id).toBe(`plugin:${PID}:abbr`);
		expect(itemColumns().map((c) => c.id)).toEqual([id]);
		const col = itemColumns()[0]!;
		expect(col.label).toBe("Abbr");
		expect(col.width).toBe(90);
		expect(col.value(row({ title: "Hello" }))).toBe("abbr:Hello");
	});

	test("a throwing or async dataProvider gives an empty cell, not an exception", () => {
		z().ItemTreeManager.registerColumn({
			pluginID: PID,
			dataKey: "bad",
			label: "Bad",
			dataProvider: () => {
				throw new Error("x");
			},
		});
		z().ItemTreeManager.registerColumn({ pluginID: PID, dataKey: "async", label: "A", dataProvider: async () => "later" });
		expect(itemColumns().map((c) => c.value(row()))).toEqual(["", ""]);
	});

	test("the table resolves plugin columns live and they are known to the layout", () => {
		const id = z().ItemTreeManager.registerColumn({ pluginID: PID, dataKey: "t", label: "T", dataProvider: () => "v" });
		expect(isKnownColumn(id)).toBe(true);
		const c = getColumn(id);
		expect(c.sortable).toBe(false);
		expect(c.get(row())).toBe("v");
		expect(registeredColumn(id)).toBeDefined();
		z().ItemTreeManager.unregisterColumn(id);
		expect(registeredColumn(id)).toBeUndefined();
		expect(getColumn(id).get(row())).toBe(""); // saved id of a plugin that is gone
	});

	test("unregisterColumn accepts the plain dataKey; bad options return false", () => {
		z().ItemTreeManager.registerColumn({ pluginID: PID, dataKey: "k", label: "K", dataProvider: () => "" });
		expect(z().ItemTreeManager.unregisterColumn("k")).toBe(true);
		expect(z().ItemTreeManager.unregisterColumn("k")).toBe(false);
		expect(z().ItemTreeManager.registerColumn({ dataKey: "x" })).toBe(false);
	});
});

// ---- MenuManager ----

describe("MenuManager", () => {
	const ctx = (): ItemActionContext => ({ keys: ["AAAA1111", "BBBB2222"], item: row(), view: { kind: "library" } });

	test("main/library/item: label from Fluent, onShowing controls visibility, onCommand gets the items", () => {
		const calls: any[] = [];
		const menuID = z().MenuManager.registerMenu({
			menuID: "m1",
			pluginID: PID,
			target: "main/library/item",
			menus: [
				{
					menuType: "menuitem",
					l10nID: "menu-hello",
					l10nArgs: { n: "World" },
					onShowing: (_e: unknown, c: any) => c.setVisible(c.items.length === 2),
					onCommand: (e: any, c: any) => calls.push([e.type, c.items.map((i: any) => i.key)]),
				},
			],
		});
		expect(menuID).toBe("m1");
		const a = itemActions().find((x) => x.id.startsWith("plugin-menu:m1:"))!;
		const c = ctx();
		expect(a.visible!(c)).toBe(true);
		expect(typeof a.label === "function" ? a.label(c) : a.label).toBe("Hello World");
		a.run(c);
		expect(calls).toEqual([["command", ["AAAA1111", "BBBB2222"]]]);
		// a single selection hides it
		expect(a.visible!({ ...c, keys: ["AAAA1111"] })).toBe(false);
	});

	test("setL10nID / setL10nArgs from onShowing change the label", () => {
		z().MenuManager.registerMenu({
			menuID: "m2",
			pluginID: PID,
			target: "main/library/item",
			menus: [
				{
					menuType: "menuitem",
					l10nID: "none",
					onShowing: (_e: unknown, c: any) => (c.setL10nID("menu-hello"), c.setL10nArgs({ n: "X" })),
					onCommand() {},
				},
			],
		});
		const a = itemActions().find((x) => x.id.startsWith("plugin-menu:m2:"))!;
		const c = ctx();
		expect(typeof a.label === "function" ? a.label(c) : a.label).toBe("Hello X");
	});

	test("a submenu becomes actions sharing a submenu label; separators are dropped", () => {
		z().MenuManager.registerMenu({
			menuID: "m3",
			pluginID: PID,
			target: "main/library/item",
			menus: [
				{
					menuType: "submenu",
					l10nID: "menu-hello",
					menus: [
						{ menuType: "menuitem", l10nID: "a", onCommand() {} },
						{ menuType: "separator" },
						{ menuType: "menuitem", l10nID: "b", onCommand() {} },
					],
				},
			],
		});
		const mine = itemActions().filter((x) => x.id.startsWith("plugin-menu:m3:"));
		expect(mine).toHaveLength(2);
		expect(mine.map((a) => a.submenu)).toEqual(["Hello", "Hello"]);
	});

	test("main/library/collection and main/menubar/tools", () => {
		const seen: any[] = [];
		z().MenuManager.registerMenu({
			menuID: "m4",
			pluginID: PID,
			target: "main/library/collection",
			menus: [
				{
					menuType: "menuitem",
					l10nID: "menu-hello",
					onCommand: (_e: unknown, c: any) => seen.push(c.collectionTreeRows[0].ref.key),
				},
			],
		});
		z().MenuManager.registerMenu({
			menuID: "m5",
			pluginID: PID,
			target: "main/menubar/tools",
			menus: [
				{
					menuType: "menuitem",
					l10nID: "menu-hello",
					onShowing: (_e: unknown, c: any) => c.setVisible(false),
					onCommand: () => seen.push("tools"),
				},
			],
		});
		collectionActions()
			.find((a) => a.id.startsWith("plugin-menu:m4:"))!
			.run({ collectionKey: "CCCC3333", name: "Coll" });
		const tools = appActions().find((a) => a.id.startsWith("plugin-menu:m5:"))!;
		expect(tools.menu).toBe("tools");
		tools.run();
		expect(seen).toEqual(["CCCC3333", "tools"]);
	});

	test("unsupported targets are refused with a warning; unregisterMenu removes entries", () => {
		expect(z().MenuManager.registerMenu({ menuID: "x", pluginID: PID, target: "main/tab", menus: [] })).toBe(false);
		expect(logs.some((l) => l.includes("not supported"))).toBe(true);
		z().MenuManager.registerMenu({
			menuID: "m6",
			pluginID: PID,
			target: "main/library/item",
			menus: [{ menuType: "menuitem", l10nID: "a", onCommand() {} }],
		});
		expect(itemActions().some((a) => a.id.startsWith("plugin-menu:m6:"))).toBe(true);
		expect(z().MenuManager.unregisterMenu("m6")).toBe(true);
		expect(itemActions().some((a) => a.id.startsWith("plugin-menu:m6:"))).toBe(false);
	});

	test("menubar targets land in the Tools menu with the menu's name as a prefix", () => {
		let ran = 0;
		expect(
			z().MenuManager.registerMenu({
				menuID: "bar1",
				pluginID: PID,
				target: "main/menubar/file",
				menus: [{ menuType: "menuitem", l10nID: "file-entry", onCommand: () => ran++ }],
			}),
		).toBe("bar1");
		z().MenuManager.registerMenu({
			menuID: "bar2",
			pluginID: PID,
			target: "main/menubar/help",
			menus: [{ menuType: "menuitem", l10nID: "help-entry", onCommand() {} }],
		});
		const file = appActions().find((a) => a.id.startsWith("plugin-menu:bar1:"))!;
		expect(file.menu).toBe("tools");
		expect(String(typeof file.label === "function" ? file.label() : file.label)).toMatch(/^File: /);
		file.run();
		expect(ran).toBe(1);
		const help = appActions().find((a) => a.id.startsWith("plugin-menu:bar2:"))!;
		expect(String(typeof help.label === "function" ? help.label() : help.label)).toMatch(/^Help: /);
		z().MenuManager.unregisterMenu("bar1");
		z().MenuManager.unregisterMenu("bar2");
		expect(appActions().some((a) => a.id.startsWith("plugin-menu:bar"))).toBe(false);
	});

	test("a throwing onCommand is logged, not thrown", () => {
		z().MenuManager.registerMenu({
			menuID: "m7",
			pluginID: PID,
			target: "main/library/item",
			menus: [
				{
					menuType: "menuitem",
					l10nID: "a",
					onCommand: () => {
						throw new Error("boom");
					},
				},
			],
		});
		itemActions()
			.find((a) => a.id.startsWith("plugin-menu:m7:"))!
			.run(ctx());
		expect(logs.some((l) => l.includes("boom"))).toBe(true);
	});
});

// ---- ItemPaneManager ----

describe("ItemPaneManager", () => {
	const data = (key: string) => ({ key, itemType: "journalArticle", title: "T" }) as never;
	const sctx = (key: string) => ({ itemKey: key, item: data(key), libraryId: 1, editable: true, mode: "light" as const });

	test("section lifecycle: onInit once, onItemChange per item, onRender per render, onDestroy on destroy", () => {
		const log: string[] = [];
		const hook = (n: string) => (a: any) => log.push(`${n}:${a.item?.key ?? "-"}`);
		const id = z().ItemPaneManager.registerSection({
			paneID: "sec1",
			pluginID: PID,
			header: { l10nID: "menu-hello" },
			bodyXHTML: "<vbox/>",
			onInit: hook("init"),
			onItemChange: hook("change"),
			onRender: hook("render"),
			onDestroy: () => log.push("destroy"),
		});
		expect(id).toBe("sec1");
		const s = itemPaneSections()[0]!;
		expect((s.label as () => string)()).toBe("Hello");
		const body = s.render(sctx("AAAA1111")) as unknown as El;
		expect(body.children[0]!.textContent).toBe("<vbox/>"); // bodyXHTML parsed and appended
		s.render(sctx("AAAA1111"));
		s.render(sctx("BBBB2222"));
		s.destroy!();
		expect(log).toEqual([
			"init:AAAA1111",
			"change:AAAA1111",
			"render:AAAA1111",
			"render:AAAA1111",
			"change:BBBB2222",
			"render:BBBB2222",
			"destroy",
		]);
		// after destroy the next render builds a new body and initialises again
		s.render(sctx("BBBB2222"));
		expect(log.slice(-3)).toEqual(["init:BBBB2222", "change:BBBB2222", "render:BBBB2222"]);
	});

	test("setEnabled(false) shows the section empty; a duplicate paneID is refused; unregisterSection removes it", () => {
		z().ItemPaneManager.registerSection({
			paneID: "sec2",
			pluginID: PID,
			bodyXHTML: "<x/>",
			onItemChange: (a: any) => a.setEnabled(false),
		});
		expect(z().ItemPaneManager.registerSection({ paneID: "sec2", pluginID: PID })).toBe(false);
		const body = itemPaneSections()[0]!.render(sctx("AAAA1111")) as unknown as El;
		expect(body.children).toHaveLength(0);
		expect(z().ItemPaneManager.unregisterSection("sec2")).toBe(true);
		expect(itemPaneSections()).toHaveLength(0);
	});

	test("registerInfoRow: value from onGetData, editable rows get setValue", async () => {
		const set: string[] = [];
		z().ItemPaneManager.registerInfoRow({
			rowID: "row1",
			pluginID: PID,
			label: { l10nID: "menu-hello" },
			position: "afterCreators",
			editable: true,
			onGetData: ({ item, rowID }: any) => `${rowID}/${item.getField("title")}`,
			onSetData: ({ value }: any) => void set.push(value),
		});
		z().ItemPaneManager.registerInfoRow({ rowID: "row2", pluginID: PID, label: { l10nID: "x" }, onGetData: () => "ro" });
		const [r1, r2] = infoRows();
		expect(r1!.position).toBe("afterCreators");
		expect(r1!.value({ key: "K", itemType: "book", title: "Moby" } as never)).toBe("row1/Moby");
		await r1!.setValue!({ key: "K" } as never, "new");
		expect(set).toEqual(["new"]);
		expect(r2!.setValue).toBeUndefined();
		expect(r2!.position).toBe("end");
		expect(z().ItemPaneManager.unregisterInfoRow("row1")).toBe(true);
		expect(infoRows().map((r) => r.id)).toEqual(["row2"]);
	});
});

// ---- Reader.registerEventListener ----

describe("Reader.registerEventListener", () => {
	test("renderToolbar / renderTextSelectionPopup publish a ReaderPlugin; unregister removes it", () => {
		const h = () => {};
		z().Reader.registerEventListener("renderToolbar", h, PID);
		const p = readerPlugins().find((x) => x.id === `zotero-plugin:${PID}`)!;
		expect(p.toolbar).toBeDefined();
		expect(p.selectionPopup).toBeUndefined();
		z().Reader.registerEventListener("renderTextSelectionPopup", h, PID);
		expect(readerPlugins().find((x) => x.id === `zotero-plugin:${PID}`)!.selectionPopup).toBeDefined();
		z().Reader.unregisterEventListener("renderToolbar", h);
		z().Reader.unregisterEventListener("renderTextSelectionPopup", h);
		expect(readerPlugins().some((x) => x.id === `zotero-plugin:${PID}`)).toBe(false);
	});

	test("events with no reader hook are accepted but warned about, and publish nothing", () => {
		z().Reader.registerEventListener("createColorContextMenu", () => {}, PID);
		z().Reader.registerEventListener("renderSidebarAnnotationBody", () => {}, PID);
		expect(logs.filter((l) => l.includes("no counterpart"))).toHaveLength(2);
		expect(readerPlugins().some((x) => x.id === `zotero-plugin:${PID}`)).toBe(false);
	});
});

describe("Reader menus, annotation header and open readers", () => {
	const ctx = (key: string) => ({ attachmentKey: key, itemKey: "ITEM0001" }) as unknown as ReaderContext;
	const ann = { id: "ANNO0001", type: "highlight", color: "#ffd400", text: "hi" } as never;

	test("createAnnotationContextMenu / View / Thumbnail handlers fill the reader's menus", () => {
		const seen: any[] = [];
		z().Reader.registerEventListener(
			"createAnnotationContextMenu",
			(e: any) => {
				seen.push(e);
				e.append({ label: "Do it", onCommand: () => seen.push("ran") }, { label: "Off", disabled: true });
				e.append({ label: "Sub", groups: [{ label: "Inner", checked: true }] });
			},
			PID,
		);
		z().Reader.registerEventListener("createViewContextMenu", (e: any) => e.append({ label: "View thing" }), PID);
		z().Reader.registerEventListener("createThumbnailContextMenu", (e: any) => e.append({ label: `pages ${e.params.ids}` }), PID);
		const p = readerPlugins().find((x) => x.id === `zotero-plugin:${PID}`)!;
		const items = p.annotationMenu!(ctx("ATT00001"), { ids: ["ANNO0001"], annotation: ann });
		expect(items.map((i) => i.label)).toEqual(["Do it", "Off", "Sub"]);
		expect(items[1]!.disabled).toBe(true);
		expect(items[2]!.submenu![0]).toMatchObject({ label: "Inner", checked: true });
		expect(seen[0].params.ids).toEqual(["ANNO0001"]);
		expect(seen[0].reader.attachmentKey).toBe("ATT00001");
		items[0]!.onSelect!();
		expect(seen).toContain("ran");
		expect(p.viewMenu!(ctx("ATT00001")).map((i) => i.label)).toEqual(["View thing"]);
		expect(p.thumbnailMenu!(ctx("ATT00001"), [2, 3]).map((i) => i.label)).toEqual(["pages 2,3"]);
	});

	test("a failing handler adds nothing and is logged", () => {
		z().Reader.registerEventListener(
			"createAnnotationContextMenu",
			() => {
				throw new Error("boom");
			},
			PID,
		);
		const p = readerPlugins().find((x) => x.id === `zotero-plugin:${PID}`)!;
		expect(p.annotationMenu!(ctx("ATT00001"), { ids: ["A"], annotation: ann })).toEqual([]);
		expect(logs.some((l) => l.includes("boom"))).toBe(true);
	});

	test("renderSidebarAnnotationHeader publishes annotationHeader and runs the handler with params.annotation", () => {
		let got: any;
		z().Reader.registerEventListener("renderSidebarAnnotationHeader", (e: any) => (got = e), PID);
		const p = readerPlugins().find((x) => x.id === `zotero-plugin:${PID}`)!;
		expect(p.annotationHeader).toBeDefined();
		const dispose = createRoot((d) => {
			p.annotationHeader!(ctx("ATT00001"), () => ann);
			return d;
		});
		dispose();
		expect(got.params.annotation.id).toBe("ANNO0001");
		expect(got.reader.tabID).toBe("ATT00001");
	});

	test("Zotero.Reader._readers / getByTabID reflect the open readers, even after readerExtras is assigned over them", () => {
		Object.assign(z().Reader, { _readers: [], getByTabID: () => undefined });
		expect(z().Reader._readers).toEqual([]);
		const untrack = trackOpenReader(ctx("TAB00001"));
		try {
			expect(z().Reader._readers.map((r: any) => r.tabID)).toEqual(["TAB00001"]);
			const r = z().Reader.getByTabID("TAB00001");
			expect(r.type).toBe("pdf");
			expect(r.itemKey).toBe("ITEM0001");
			expect(r._internalReader.getSelectedAnnotations()).toEqual([]);
			expect(z().Reader.getByTabID("nope")).toBeUndefined();
		} finally {
			untrack();
		}
		expect(z().Reader._readers).toEqual([]);
	});
});

// ---- PreferencePanes ----

describe("PreferencePanes", () => {
	test("register adds a Settings section; the pane markup is read from the resolved path", () => {
		writeFileSync(join(workDir, "prefs.xhtml"), "<vbox/>");
		const id = z().PreferencePanes.register({
			pluginID: PID,
			src: "rootURI/prefs.xhtml",
			label: "My Plugin",
			scripts: ["rootURI/p.js"],
		});
		expect(id).toBe("zotero-prefpane-test-example-com");
		const s = settingsSections().find((x) => x.id === `plugin-pref:${id}`)!;
		expect(s.label).toBe("My Plugin");
		expect(z().PreferencePanes.pluginPanes.map((p: { id: string }) => p.id)).toEqual([id]);
		z().PreferencePanes.unregister(id);
		expect(z().PreferencePanes.pluginPanes).toEqual([]);
		expect(settingsSections().some((x) => x.id === `plugin-pref:${id}`)).toBe(false);
	});

	test("bindPreferences: checkbox and number input read and write host.prefs", () => {
		prefs.set("extensions.t.on", true);
		prefs.set("extensions.t.n", 3);
		const root = new El("vbox");
		const cb = root.appendChild(new El("checkbox"));
		cb.setAttribute("preference", "extensions.t.on");
		const inp = root.appendChild(new El("input"));
		inp.setAttribute("type", "number");
		inp.setAttribute("preference", "extensions.t.n");
		expect(bindPreferences(asEl(root), host)).toBe(2);
		expect((cb as any).checked).toBe(true);
		expect((inp as any).value).toBe("3");
		(cb as any).checked = false;
		cb.fire("command");
		(inp as any).value = "8";
		inp.fire("input");
		expect(prefs.get("extensions.t.on")).toBe(false);
		expect(prefs.get("extensions.t.n")).toBe(8);
	});
});

// ---- shutdown ----

test("everything a plugin registered is removed when it shuts down; other plugins are untouched", () => {
	const OTHER = "other@example.com";
	z().ItemTreeManager.registerColumn({ pluginID: PID, dataKey: "a", label: "A", dataProvider: () => "" });
	z().ItemTreeManager.registerColumn({ pluginID: OTHER, dataKey: "b", label: "B", dataProvider: () => "" });
	z().ItemPaneManager.registerSection({ paneID: "s", pluginID: PID });
	z().ItemPaneManager.registerInfoRow({ rowID: "r", pluginID: PID, label: { l10nID: "x" }, onGetData: () => "" });
	z().MenuManager.registerMenu({
		menuID: "mi",
		pluginID: PID,
		target: "main/library/item",
		menus: [{ menuType: "menuitem", l10nID: "a", onCommand() {} }],
	});
	z().MenuManager.registerMenu({
		menuID: "mc",
		pluginID: PID,
		target: "main/library/collection",
		menus: [{ menuType: "menuitem", l10nID: "a", onCommand() {} }],
	});
	z().MenuManager.registerMenu({
		menuID: "mt",
		pluginID: PID,
		target: "main/menubar/tools",
		menus: [{ menuType: "menuitem", l10nID: "a", onCommand() {} }],
	});
	z().PreferencePanes.register({ pluginID: PID, src: "rootURI/p.xhtml" });
	z().Reader.registerEventListener("renderToolbar", () => {}, PID);

	shutdown(PID);

	expect(itemColumns().map((c) => c.pluginId)).toEqual([OTHER]);
	expect(itemPaneSections()).toHaveLength(0);
	expect(infoRows()).toHaveLength(0);
	expect(itemActions().filter((a) => a.id.startsWith("plugin-menu:"))).toHaveLength(0);
	expect(collectionActions().filter((a) => a.id.startsWith("plugin-menu:"))).toHaveLength(0);
	expect(appActions().filter((a) => a.id.startsWith("plugin-menu:"))).toHaveLength(0);
	expect(settingsSections().filter((s) => s.id.startsWith("plugin-pref:"))).toHaveLength(0);
	expect(readerPlugins().some((x) => x.id.startsWith("zotero-plugin:"))).toBe(false);
	shutdown(OTHER);
});

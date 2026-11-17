// The assembled plugin system (system.ts) with a small fixture plugin on a throwaway core (zotero/testkit.ts, never the user's
// library): DOM menu entries reach the registry and run the plugin's command handler, Localization / Zotero.Plugins / ES modules /
// XULElementBase custom elements work from plugin code, and shutdown removes everything. Run: bun test src/plugins/system.test.ts
import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { appActions, itemActions, type ItemActionContext } from "../registry";
import type { PluginUiHooks } from "./contract";
import { createPluginSystem, type PluginSystem } from "./system";
import { makeTestHost, type TestHost } from "./zotero/testkit";

const ID = "sys@example.com";
const BOOTSTRAP = `
var added = [];
async function startup({ rootURI }) {
	await Zotero.uiReadyPromise;
	for (const win of Zotero.getMainWindows()) addUI(win);
	Zotero.Plugins.addObserver({ shutdown: ({ id }) => { Zotero.__observed = id; } });
	Zotero.__loc = new Localization(["sys.ftl"], true).formatValueSync("sys-hello");
	Zotero.__cc = typeof ChromeUtils.importESModule("resource://zotero/concurrentCaller.mjs").ConcurrentCaller;
}
function addUI(win) {
	const doc = win.document;
	const tool = doc.createXULElement("menuitem");
	tool.id = "sys-tool";
	tool.setAttribute("label", "Sys Tool");
	tool.addEventListener("command", () => { Zotero.__commanded = (Zotero.__commanded || 0) + 1; });
	doc.getElementById("menu_ToolsPopup").appendChild(tool);
	const item = doc.createXULElement("menuitem");
	item.id = "sys-item";
	item.setAttribute("data-l10n-id", "sys-item-label");
	const popup = doc.getElementById("zotero-itemmenu");
	popup.addEventListener("popupshowing", () => {
		item.setAttribute("hidden", win.ZoteroPane.getSelectedItems().length ? "false" : "true");
	});
	popup.appendChild(item);
	added.push(tool, item);
	// an element made before its definition is upgraded when the definition arrives
	const early = doc.createXULElement("sys-el");
	doc.getElementById("zotero-view-item").appendChild(early);
	added.push(early);
	win.customElements.define("sys-el", class extends win.XULElementBase {
		get content() { return win.MozXULElement.parseXULToFragment("<label value='inside'/>"); }
		init() { this.dataset.ready = "yes"; }
	});
}
function shutdown() { for (const e of added) e.remove(); added = []; }
`;

let th: TestHost;
let sys: PluginSystem;
let selected: string[] = [];
const root = join(tmpdir(), "zn-plugins", `test-system-${process.pid}`);

beforeAll(async () => {
	th = await makeTestHost();
	const dir = join(root, "src", "sys");
	mkdirSync(join(dir, "locale", "en-US"), { recursive: true });
	writeFileSync(
		join(dir, "manifest.json"),
		JSON.stringify({
			manifest_version: 2,
			name: "Sys",
			version: "1.0",
			applications: { zotero: { id: ID, strict_min_version: "6.999", strict_max_version: "10.*" } },
		}),
	);
	writeFileSync(join(dir, "bootstrap.js"), BOOTSTRAP);
	writeFileSync(join(dir, "locale", "en-US", "sys.ftl"), "sys-hello = Hello from Fluent\nsys-item-label =\n    .label = Sys Item\n");
	const ui: PluginUiHooks = {
		selectedItemKeys: () => selected,
		selectedCollectionKey: () => null,
		libraryId: () => 1,
		selectItem() {},
		openUrl() {},
		notify() {},
	};
	sys = await createPluginSystem({
		request: th.api as never,
		ui,
		workDir: join(root, "work"),
		sourceRoots: [join(root, "src")],
		log: () => {},
	});
});

afterAll(async () => {
	await sys?.close();
	th?.close();
	rmSync(root, { recursive: true, force: true });
});

test("a plugin starts into the open main window; its DOM menu entries become registry actions", async () => {
	const p = await sys.load(join(root, "src", "sys"));
	await sys.start(p);
	expect(p.state).toBe("started");
	await new Promise((r) => setTimeout(r, 20)); // the menu bridge rebuilds after a microtask

	const tool = appActions().find((a) => a.id.startsWith("plugin-dom:menu_ToolsPopup:"));
	expect(tool && (typeof tool.label === "function" ? tool.label() : tool.label)).toBe("Sys Tool");
	tool!.run();
	expect(sys.zotero.__commanded).toBe(1);

	// the item-menu entry: label from Fluent, visibility decided by the plugin's popupshowing handler
	const entry = itemActions().find((a) => a.id.startsWith("plugin-dom:zotero-itemmenu:"))!;
	const ctx = (): ItemActionContext => ({ keys: ["X"], item: { key: "X", itemType: "book", title: "" }, view: { kind: "library" } });
	selected = [];
	expect(entry.visible!(ctx())).toBe(false);
	selected = ["X"];
	const c = ctx();
	expect(entry.visible!(c)).toBe(true);
	expect(typeof entry.label === "function" ? entry.label(c) : entry.label).toBe("Sys Item");
});

test("Localization, ES modules and XULElementBase custom elements work from plugin code", () => {
	expect(sys.zotero.__loc).toBe("Hello from Fluent");
	expect(sys.zotero.__cc).toBe("function");
	const early = sys.document.getElementById("zotero-view-item")!.querySelector("sys-el")!;
	expect(early.getAttribute("data-ready")).toBe("yes"); // upgraded, connected, init() ran
	expect(early.querySelector("label")?.getAttribute("value")).toBe("inside");
});

test("shutdown removes the plugin's entries and tells Zotero.Plugins observers", async () => {
	const p = sys.plugins().find((x) => x.id === ID)!;
	await sys.stop(p);
	await new Promise((r) => setTimeout(r, 20));
	expect(appActions().some((a) => a.id.startsWith("plugin-dom:"))).toBe(false);
	expect(itemActions().some((a) => a.id.startsWith("plugin-dom:"))).toBe(false);
	expect(sys.document.getElementById("sys-tool")).toBeNull();
	expect(sys.zotero.__observed).toBe(ID);
	expect(sys.plugins().length).toBe(0);
});

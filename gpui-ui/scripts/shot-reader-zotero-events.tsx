// Headless check of the Zotero reader events in Zinc's real reader: a small fixture plugin, loaded through the plugin system (sandbox,
// membrane, Zotero.Reader.registerEventListener), uses all six mapped events; the real <Reader> opens an attachment from the core at
// ZN_URL (default http://127.0.0.1:23160, a COPY of the library), and each hook point is opened and screenshotted. No window opens.
//   bun scripts/shot-reader-zotero-events.tsx <attachment key with annotations> [--out DIR]
// Shots: <out>/zev-{toolbar,header,annotation-menu,view-menu,thumb-menu,selection}.png. Prints PASS/FAIL per event; exit 1 on a FAIL.
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createTestRoot } from "@gpuix/solid/testing";
import { apiRequest } from "../src/api";
import { registerFonts } from "../src/fonts";
import type { PluginUiHooks } from "../src/plugins/contract";
import { createPluginSystem } from "../src/plugins/system";
import { setReaderMode } from "../src/reader/env";
import { Reader, type ReaderController } from "../src/reader/Reader";
import { register } from "../src/reader/register";
import { OverlayHost } from "../src/ui";

const args = process.argv.slice(2);
const key = args.find((a, i) => !a.startsWith("--") && args[i - 1] !== "--out");
if (!key) {
	console.error("usage: bun scripts/shot-reader-zotero-events.tsx <attachment key> [--out DIR]");
	process.exit(2);
}
const oi = args.indexOf("--out");
const OUT = oi >= 0 ? args[oi + 1]! : join(tmpdir(), "zn-plugins", "shots-reader-events");
mkdirSync(OUT, { recursive: true });
process.env.ZN_READER_STATE = "off";
setReaderMode("dark");

// ---- the fixture plugin: one listener per mapped event, each leaving a visible "ZEV" mark
const ID = "zev@example.com";
const BOOTSTRAP = `
const handlers = [];
function on(type, fn) { Zotero.Reader.registerEventListener(type, fn, "${ID}"); handlers.push([type, fn]); }
function mark(doc, text) { const s = doc.createElement("span"); s.textContent = text; s.style.color = "#ffd400"; s.style.fontSize = "12px"; return s; }
async function startup() {
	await Zotero.uiReadyPromise;
	Zotero.__zev = { calls: {} };
	const hit = (t) => { Zotero.__zev.calls[t] = (Zotero.__zev.calls[t] || 0) + 1; };
	on("renderToolbar", ({ doc, append, reader }) => { hit("renderToolbar"); Zotero.__zev.reader = reader.attachmentKey; append(mark(doc, "ZEV toolbar")); });
	on("renderSidebarAnnotationHeader", ({ doc, append, params }) => { hit("renderSidebarAnnotationHeader"); append(mark(doc, "ZEV " + params.annotation.type)); });
	on("renderTextSelectionPopup", ({ doc, append, params }) => {
		hit("renderTextSelectionPopup");
		append(mark(doc, "ZEV sel: " + String(params.annotation && params.annotation.text || "").slice(0, 24)));
	});
	on("createAnnotationContextMenu", ({ append, params }) => {
		hit("createAnnotationContextMenu");
		append({ label: "ZEV annotation item", onCommand: () => { Zotero.__zev.annCmd = params.ids; } });
	});
	on("createViewContextMenu", ({ append }) => {
		hit("createViewContextMenu");
		append({ label: "ZEV view item", onCommand: () => { Zotero.__zev.viewCmd = true; } });
	});
	on("createThumbnailContextMenu", ({ append, params }) => {
		hit("createThumbnailContextMenu");
		append({ label: "ZEV thumbnail item", onCommand: () => { Zotero.__zev.thumbCmd = params.pageIndexes; } });
	});
}
function shutdown() { for (const [t, fn] of handlers) Zotero.Reader.unregisterEventListener(t, fn); }
`;
const root = join(tmpdir(), "zn-plugins", `zev-${process.pid}`);
const dir = join(root, "src", "zev");
mkdirSync(dir, { recursive: true });
writeFileSync(
	join(dir, "manifest.json"),
	JSON.stringify({
		manifest_version: 2,
		name: "ZEV",
		version: "1.0",
		applications: { zotero: { id: ID, strict_min_version: "6.999", strict_max_version: "10.*" } },
	}),
);
writeFileSync(join(dir, "bootstrap.js"), BOOTSTRAP);
const ui: PluginUiHooks = {
	selectedItemKeys: () => [],
	selectedCollectionKey: () => null,
	libraryId: () => 1,
	selectItem() {},
	openUrl() {},
	notify() {},
};
const logs: string[] = [];
const sys = await createPluginSystem({
	request: apiRequest,
	ui,
	workDir: join(root, "work"),
	sourceRoots: [join(root, "src")],
	log: (level, msg) => logs.push(`${level}: ${msg}`),
});
const plugin = await sys.load(dir);
await sys.start(plugin);
if (plugin.state !== "started") throw new Error(`fixture plugin did not start: ${plugin.state} ${plugin.error ?? ""}`);
const zev = () => (sys.zotero as unknown as { __zev: Record<string, any> }).__zev;

// ---- the real reader
register();
const t = createTestRoot({ width: 1400, height: 880 });
registerFonts(t.renderer);
let ctl!: ReaderController;
t.render(() => (
	<div style={{ display: "flex", flexDirection: "column", width: "100%", height: "100%", backgroundColor: "#141413" }}>
		<Reader attachmentKey={key} itemKey="" ephemeral active title="Reader events check" controller={(c) => (ctl = c)} />
		<OverlayHost />
	</div>
));
const r = t.renderer;
const pump = () => {
	r.flush();
	r.dispatchNativeEvents();
	r.flush();
};
const frame = async (ms: number) => {
	const t0 = performance.now();
	while (performance.now() - t0 < ms) {
		pump();
		await Bun.sleep(16);
	}
};
const shot = async (name: string) => {
	await frame(300);
	const f = join(OUT, `zev-${name}.png`);
	r.captureScreenshot(f);
	console.log("  wrote", f);
};
const centre = (el: { id: number } | undefined) => {
	const b = el ? r.getElementBounds(el.id) : null;
	return b ? { x: b.x + b.width / 2, y: b.y + b.height / 2 } : null;
};
const has = (text: string) => !!r.findByText(text);
const results: [string, boolean, string][] = [];
const check = (name: string, ok: boolean, detail = "") => {
	results.push([name, ok, detail]);
	console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` (${detail})` : ""}`);
};
const closeMenu = async () => {
	r.nativeSimulateClick(1390, 870);
	await frame(250);
};

await frame(200);
await Promise.race([ctl.ready(), Bun.sleep(20000)]);
if (ctl.error()) throw new Error(`reader failed to open ${key}: ${ctl.error()}`);
await frame(1500);
await ctl.idle();

// 1. renderToolbar
check("renderToolbar", has("ZEV toolbar") && zev().reader === key, `reader.attachmentKey=${zev().reader}`);
await shot("toolbar");

// 2. renderSidebarAnnotationHeader
ctl.setSidebar(true, "plugin:annotations:annotations"); // plugin panels are keyed plugin:<plugin>:<panel>
await frame(1200);
const headerEl = ["ZEV highlight", "ZEV note", "ZEV underline", "ZEV image", "ZEV ink", "ZEV text"].map((s) => r.findByText(s)).find(Boolean);
check("renderSidebarAnnotationHeader", !!headerEl, `calls=${zev().calls.renderSidebarAnnotationHeader ?? 0}`);
await shot("header");

// 3. createAnnotationContextMenu: right-click the first annotation card (left of the header mark, inside the card)
const hc = centre(headerEl);
if (hc) {
	r.nativeSimulateClick(hc.x - 120, hc.y + 20, 2);
	await frame(400);
	const item = r.findByText("ZEV annotation item");
	await shot("annotation-menu");
	const ic = centre(item);
	if (ic) {
		r.nativeSimulateClick(ic.x, ic.y);
		await frame(300);
	}
	check("createAnnotationContextMenu", !!item && Array.isArray(zev().annCmd) && zev().annCmd.length === 1, `onCommand ids=${JSON.stringify(zev().annCmd)}`);
	if (!zev().annCmd) await closeMenu();
} else check("createAnnotationContextMenu", false, "no annotation card to right-click");

// 4. createViewContextMenu: the toolbar's View menu
const vm = centre(r.findByTestId("reader-view-menu"));
if (vm) {
	r.nativeSimulateClick(vm.x, vm.y);
	await frame(400);
	const item = r.findByText("ZEV view item");
	await shot("view-menu");
	const ic = centre(item);
	if (ic) {
		r.nativeSimulateClick(ic.x, ic.y);
		await frame(300);
	}
	check("createViewContextMenu", !!item && zev().viewCmd === true, `onCommand ran=${!!zev().viewCmd}`);
	if (!zev().viewCmd) await closeMenu();
} else check("createViewContextMenu", false, "no View menu button");

// 5. createThumbnailContextMenu: right-click page 2's thumbnail (its label "2"; the row is above it)
ctl.setSidebar(true, "thumbs");
await frame(1500);
const lab = centre(r.findByText("2"));
if (lab) {
	r.nativeSimulateClick(lab.x, lab.y - 40, 2);
	await frame(400);
	const item = r.findByText("ZEV thumbnail item");
	await shot("thumb-menu");
	const ic = centre(item);
	if (ic) {
		r.nativeSimulateClick(ic.x, ic.y);
		await frame(300);
	}
	check(
		"createThumbnailContextMenu",
		!!item && JSON.stringify(zev().thumbCmd) === "[1]",
		`onCommand pageIndexes=${JSON.stringify(zev().thumbCmd)}`,
	);
	if (!zev().thumbCmd) await closeMenu();
} else check("createThumbnailContextMenu", false, "no thumbnail label 2");

// 6. renderTextSelectionPopup: select the first words of page 1 through the controller
ctl.setSidebar(false);
await frame(400);
await ctl.select({ page: 0, w: 0, c: 0 }, { page: 0, w: 4, c: 0 });
await frame(600);
const sel = ctl.selectedText() ?? "";
const popup = r.findByType("text").find((e) => String((e as { text?: string }).text ?? "").startsWith("ZEV sel: "));
check(
	"renderTextSelectionPopup",
	(zev().calls.renderTextSelectionPopup ?? 0) > 0 && (!!popup || has(`ZEV sel: ${sel.slice(0, 24)}`)),
	`selected ${JSON.stringify(sel.slice(0, 30))}`,
);
await shot("selection");

// shutdown removes the reader hooks
await sys.stop(plugin);
await frame(400);
check("shutdown removes the toolbar mark", !has("ZEV toolbar"));

const warns = logs.filter((l) => /^(warn|error)/.test(l));
if (warns.length) console.log("plugin log:", warns.slice(0, 8));
t.unmount();
await sys.close();
rmSync(root, { recursive: true, force: true });
const failed = results.filter(([, ok]) => !ok).length;
console.log(`${results.length - failed}/${results.length} passed`);
process.exit(failed ? 1 : 0);

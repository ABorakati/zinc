// Zotero.PreferencePanes: register({ pluginID, src, label, image, id, scripts, stylesheets }) adds a Settings section that draws the
// pane's XHTML with the dom layer. Controls with a `preference="extensions.x.y"` attribute (checkbox, text / number input, textarea,
// menulist) are bound to host.prefs: shown from the stored value, written back on command / change / input. The pane's `scripts` run
// in the plugin's sandbox with a window around the pane's own document (built when the section is first shown).
// The pane root's onload="" attribute runs once the pane is built (other attribute handlers are not supported).
// Not supported: `stylesheets`, `<preference>` type conversion beyond number / boolean / string, the
// image as a section icon (a puzzle icon is used), custom elements the plugin defined on the main window (the pane is its own document).
import { readFileSync } from "node:fs";
import { registerSettingsSection, unregisterSettingsSection } from "../../registry";
import type { PluginDocument, PluginElement, PluginHostServices, PrefValue } from "../contract";
import { domLayer } from "./bridge";
import { isObject, ownerId, type Registrations } from "./util";

const SECTION_ORDER = 900; // after Zinc's own sections

function walk(el: PluginElement, fn: (e: PluginElement) => void) {
	fn(el);
	for (const c of el.children ?? []) walk(c, fn);
}

/** Bind every control of a parsed pane that names a preference. Exported for tests. */
export function bindPreferences(root: PluginElement, host: PluginHostServices): number {
	// legacy <preference id=".." name=".." /> elements map ids to pref names
	const names = new Map<string, string>();
	walk(root, (e) => {
		if (e.localName.toLowerCase() === "preference") {
			const id = e.getAttribute("id");
			const name = e.getAttribute("name");
			if (id && name) names.set(id, name);
		}
	});
	let bound = 0;
	walk(root, (el) => {
		const ref = el.getAttribute("preference");
		if (!ref) return;
		const name = names.get(ref) ?? ref;
		const tag = el.localName.toLowerCase();
		const type = (el.getAttribute("type") ?? "").toLowerCase();
		const isCheck = tag === "checkbox" || type === "checkbox";
		const cur = host.prefs.get(name);
		const prop = el as unknown as Record<string, unknown>;
		if (isCheck) {
			const on = cur === true || cur === "true";
			prop.checked = on;
			if (on) el.setAttribute("checked", "true");
			else el.removeAttribute("checked");
			const read = () => (typeof prop.checked === "boolean" ? prop.checked : el.getAttribute("checked") === "true");
			const write = () => host.prefs.set(name, read());
			el.addEventListener("command", write);
			el.addEventListener("change", write);
		} else {
			const text = cur === undefined ? "" : String(cur);
			prop.value = text;
			el.setAttribute("value", text);
			const numeric = type === "number" || typeof cur === "number";
			const write = () => {
				const raw = typeof prop.value === "string" ? prop.value : (el.getAttribute("value") ?? "");
				const v: PrefValue = numeric && raw.trim() !== "" && Number.isFinite(Number(raw)) ? Number(raw) : raw;
				host.prefs.set(name, v);
			};
			el.addEventListener("input", write);
			el.addEventListener("change", write);
			el.addEventListener("command", write);
		}
		bound++;
	});
	return bound;
}

export function createPreferencePanes(host: PluginHostServices, regs: Registrations) {
	const panes = new Map<string, string>(); // pane id -> settings section id
	/** what Zotero.PreferencePanes.pluginPanes lists */
	const listed: Record<string, unknown>[] = [];

	/** The pane's `scripts`, run as Zotero runs them: in the plugin's own sandbox, with a window around the pane's document as their
	 *  scope (`window`, `document`), then a "load" event on that window. A failing script is logged; the pane stays. */
	function runPaneScripts(doc: PluginDocument, pluginID: string, scripts: unknown, root: PluginElement): void {
		const hasScripts = Array.isArray(scripts) && scripts.length > 0;
		/** The element carrying the pane's onload="" (the root, or a top-level child): the load event's target. */
		const onloadEl = root.getAttribute("onload") ? root : root.children?.find((c) => c.getAttribute("onload"));
		const onload = onloadEl?.getAttribute("onload");
		if (!hasScripts && !onload) return;
		const dom = domLayer();
		const plugin = host.plugins().find((p) => p.id === pluginID);
		const loadSubScript = (plugin?.sandbox.global.Services as { scriptloader?: { loadSubScript?: (u: string, t: object) => void } })
			?.scriptloader?.loadSubScript;
		if (!dom?.createPluginWindow || (hasScripts && !loadSubScript)) {
			host.log("warn", "PreferencePanes: the pane's scripts were not run", pluginID);
			return;
		}
		const main = host.getMainWindow();
		const win = dom.createPluginWindow(doc, { Zotero: main?.Zotero, MozXULElement: main?.MozXULElement, require: main?.require });
		for (const s of hasScripts ? (scripts as unknown[]) : []) {
			try {
				if (typeof s === "string") loadSubScript?.(s, win);
			} catch (e) {
				host.log("error", `PreferencePanes script ${s}: ${e instanceof Error ? e.message : String(e)}`, pluginID);
			}
		}
		// the pane's root <vbox onload="..."> (an attribute handler: Zotero compiles it with the pane's window in scope)
		if (onload) {
			try {
				// an attribute handler gets `event` too: PDF Translate's onPrefsLoad(event) reads event.target.ownerGlobal
				const event = { type: "load", target: onloadEl, currentTarget: onloadEl };
				new Function("window", "document", "Zotero", "event", onload)(win, doc, main?.Zotero, event);
			} catch (e) {
				host.log("error", `PreferencePanes onload: ${e instanceof Error ? e.message : String(e)}`, pluginID);
			}
		}
		try {
			const Ev = win.Event as (new (type: string) => unknown) | undefined;
			if (Ev) (win as unknown as { dispatchEvent(e: unknown): boolean }).dispatchEvent(new Ev("load"));
		} catch {
			/* a listener that throws is the plugin's problem */
		}
	}

	function register(options: unknown): string | false {
		if (!isObject(options)) return false;
		const { pluginID, src, label } = options;
		if (typeof pluginID !== "string" || typeof src !== "string") {
			host.log("warn", "PreferencePanes.register: pluginID and src are required", String(pluginID ?? ""));
			return false;
		}
		const paneId =
			typeof options.id === "string" && options.id ? options.id : `zotero-prefpane-${pluginID.replace(/[^a-zA-Z0-9]/g, "-")}`;
		if (panes.has(paneId)) return false;
		const sectionId = `plugin-pref:${paneId}`;
		let cache: PluginElement | null = null;
		const build = (): PluginElement | string => {
			const dom = domLayer();
			if (!dom) return "The plugin DOM layer is not installed.";
			if (cache) return cache;
			const path = host.resolveURI(src);
			if (!path) return `Cannot find ${src}`;
			let markup: string;
			try {
				markup = readFileSync(path, "utf8");
			} catch (e) {
				return `Cannot read the preferences page: ${e instanceof Error ? e.message : String(e)}`;
			}
			const doc = dom.createPluginDocument({ kind: "html", l10n: host.l10n });
			const root = doc.createElement("div");
			root.appendChild(dom.parsePluginMarkup(doc, markup, "xhtml"));
			(doc.body ?? doc.documentElement).appendChild(root); // connected, so getElementById finds the pane's controls
			bindPreferences(root, host);
			const l10n = doc.l10n as { translateFragment?: (n: unknown) => unknown } | undefined;
			try {
				l10n?.translateFragment?.(root);
			} catch {
				/* strings stay as written */
			}
			runPaneScripts(doc, pluginID, options.scripts, root);
			return (cache = root);
		};
		registerSettingsSection({
			id: sectionId,
			// Zotero falls back to the plugin's name
			label: typeof label === "string" && label ? label : (host.plugins().find((p) => p.id === pluginID)?.name ?? pluginID),
			icon: "puzzle",
			order: SECTION_ORDER,
			render: () => {
				const dom = domLayer();
				const root = build();
				return typeof root === "string" || !dom ? (
					<text style={{ color: "#888" }}>{typeof root === "string" ? root : ""}</text>
				) : (
					dom.renderPluginDom(root)
				);
			},
		});
		panes.set(paneId, sectionId);
		listed.push({ id: paneId, pluginID, src, label, scripts: options.scripts, stylesheets: options.stylesheets });
		regs.add(ownerId(host, pluginID, options), () => unregister(paneId));
		return paneId;
	}

	function unregister(paneId: string): boolean {
		const sectionId = panes.get(paneId);
		if (!sectionId) return false;
		panes.delete(paneId);
		const i = listed.findIndex((p) => p.id === paneId);
		if (i >= 0) listed.splice(i, 1);
		unregisterSettingsSection(sectionId);
		return true;
	}

	return { register, unregister, pluginPanes: listed };
}

// Zotero.ItemPaneManager: custom item-pane sections and Info rows. A section's body is an HTML element of the main window's document
// (under #zotero-view-item), built once from bodyXHTML (onInit) and re-filled for each item (onItemChange, onRender); the pane draws it
// with the dom layer. Zotero's section header buttons, sidenav entry, collapse persistence (onToggle) and onAsyncRender timing are only
// approximated: onAsyncRender runs right after onRender.
import { createSignal } from "solid-js";
import { registerInfoRow, registerItemPaneSection, unregisterInfoRow, unregisterItemPaneSection } from "../../registry";
import {
	HTML_NS,
	type InfoRow,
	type ItemPaneSection,
	type ItemPaneSectionContext,
	type PluginDocument,
	type PluginElement,
	type PluginHostServices,
	type ZoteroGlobal,
} from "../contract";
import { domLayer, internalsOf } from "./bridge";
import { guard, isObject, l10nText, ownerId, type Registrations } from "./util";

export function createItemPaneManager(zotero: ZoteroGlobal, host: PluginHostServices, regs: Registrations) {
	const sections = new Map<string, ItemPaneSection>();
	const rows = new Set<string>();

	function registerSection(options: unknown): string | false {
		if (!isObject(options)) return false;
		const { paneID, pluginID, header, sidenav, bodyXHTML } = options;
		if (typeof paneID !== "string" || typeof pluginID !== "string") {
			host.log("warn", "ItemPaneManager.registerSection: paneID and pluginID are required", String(pluginID ?? ""));
			return false;
		}
		if (sections.has(paneID)) return false; // Zotero refuses a duplicate id too
		// one body per section, created at first render
		let state: { doc: PluginDocument; body: PluginElement; key: string | null } | null = null;
		let enabled = true;
		// header text arguments (setL10nArgs): the label re-reads them
		const [l10nArgs, setL10nArgs] = createSignal<Record<string, unknown> | undefined>(undefined);
		const iconOf = (v: unknown): string | undefined => {
			const uri = isObject(v) && typeof v.icon === "string" ? v.icon : undefined;
			return uri ? (host.resolveURI(uri) ?? undefined) : undefined;
		};
		const call = (name: string, a: Record<string, unknown>) => guard(host, pluginID, `section ${paneID}.${name}`, options[name], a);

		const section: ItemPaneSection = {
			id: paneID,
			pluginId: pluginID,
			label: () =>
				l10nText(
					host,
					(isObject(header) ? header.l10nID : undefined) ?? (isObject(sidenav) ? sidenav.l10nID : undefined),
					l10nArgs(),
					paneID,
				),
			icon: iconOf(header) ?? iconOf(sidenav),
			render(ctx: ItemPaneSectionContext) {
				const dom = domLayer();
				if (!dom) throw new Error("the plugin DOM layer is not installed");
				const item = internalsOf(zotero).itemFromData(ctx.item, ctx.libraryId);
				const base = (): Record<string, unknown> => ({
					paneID,
					doc: state!.doc,
					body: state!.body,
					item,
					editable: ctx.editable,
					tabType: "library",
					setEnabled: (v: boolean) => {
						enabled = !!v;
					},
					setL10nArgs: (a: unknown) => {
						try {
							setL10nArgs((typeof a === "string" ? JSON.parse(a) : a) as Record<string, unknown> | undefined);
						} catch {
							/* malformed arguments: keep the previous ones */
						}
					},
					setSectionSummary: () => {},
					setSectionButtonStatus: () => {},
					refresh: () => {
						if (!state) return;
						call("onRender", base());
						call("onAsyncRender", base());
					},
				});
				let fresh = false;
				if (!state) {
					// the body lives in the main window's document, under the item pane, as in Zotero: the custom elements a plugin defined
					// (customElements is per document) upgrade there, and connectedCallback runs because the body is connected
					const main = host.getMainWindow()?.document ?? null;
					const doc = main ?? dom.createPluginDocument({ kind: "html", l10n: host.l10n });
					const body = doc.createElementNS(HTML_NS, "div");
					body.setAttribute("data-pane", paneID);
					(main?.getElementById("zotero-view-item") ?? doc.body ?? doc.documentElement).appendChild(body);
					if (typeof bodyXHTML === "string" && bodyXHTML.trim()) body.appendChild(dom.parsePluginMarkup(doc, bodyXHTML, "xhtml"));
					state = { doc, body, key: null };
					fresh = true;
					call("onInit", base());
				}
				if (fresh || state.key !== ctx.itemKey) {
					state.key = ctx.itemKey;
					enabled = true;
					call("onItemChange", base());
				}
				call("onRender", base());
				call("onAsyncRender", base());
				// a section that disabled itself is shown empty (Zotero hides it)
				return enabled ? state.body : state.doc.createElement("div");
			},
			destroy() {
				if (!state) return;
				call("onDestroy", { paneID, doc: state.doc, body: state.body });
				state.body.remove();
				state = null; // the next render builds a fresh body and runs onInit again
			},
		};
		registerItemPaneSection(section);
		sections.set(paneID, section);
		regs.add(ownerId(host, pluginID, options), () => unregisterSection(paneID));
		return paneID;
	}

	function unregisterSection(paneID: string): boolean {
		const s = sections.get(paneID);
		if (!s) return false;
		sections.delete(paneID);
		unregisterItemPaneSection(paneID);
		s.destroy?.(); // onDestroy and the body leaves the main window (a no-op if the pane already destroyed it)
		return true;
	}

	function registerRow(options: unknown): string | false {
		if (!isObject(options)) return false;
		const { rowID, pluginID, label } = options;
		if (typeof rowID !== "string" || typeof pluginID !== "string") {
			host.log("warn", "ItemPaneManager.registerInfoRow: rowID and pluginID are required", String(pluginID ?? ""));
			return false;
		}
		if (rows.has(rowID)) return false;
		const editable = options.editable === true && typeof options.onSetData === "function";
		const pos = options.position;
		const row: InfoRow = {
			id: rowID,
			pluginId: pluginID,
			label: () => l10nText(host, isObject(label) ? label.l10nID : undefined, undefined, rowID),
			position: pos === "start" || pos === "afterCreators" || pos === "end" ? pos : "end",
			multiline: options.multiline === true,
			value(data) {
				const item = internalsOf(zotero).itemFromData(data, host.ui.libraryId());
				const v = guard(host, pluginID, `info row ${rowID}.onGetData`, options.onGetData, {
					rowID,
					item,
					tabType: "library",
					editable,
				});
				return v == null || typeof (v as Promise<unknown>).then === "function" ? "" : String(v);
			},
			setValue: editable
				? async (data, value) => {
						const item = internalsOf(zotero).itemFromData(data, host.ui.libraryId());
						await (options.onSetData as (a: unknown) => unknown)({ rowID, item, tabType: "library", value });
					}
				: undefined,
		};
		registerInfoRow(row);
		rows.add(rowID);
		regs.add(ownerId(host, pluginID, options), () => unregisterRow(rowID));
		return rowID;
	}

	function unregisterRow(rowID: string): boolean {
		if (!rows.delete(rowID)) return false;
		unregisterInfoRow(rowID);
		return true;
	}

	return {
		registerSection,
		unregisterSection,
		registerInfoRow: registerRow,
		unregisterInfoRow: unregisterRow,
	};
}

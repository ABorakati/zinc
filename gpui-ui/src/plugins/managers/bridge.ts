// How the managers reach the dom/ and zotero/ layers. By default they are the real layers (static imports); tests swap in fakes with
// `setDomLayer` / `setInternalsAccessor`. With the DOM layer set to null, sections and pane markup show as plain text; an accessor
// that does not know the Zotero object gives a minimal stand-in Zotero.Item.
import type {
	CreatePluginDocument,
	CreatePluginWindow,
	GetZoteroInternals,
	ParsePluginMarkup,
	PluginHostServices,
	RenderPluginDom,
	ZoteroGlobal,
	ZoteroInternals,
} from "../contract";
import type { ItemRow } from "../../contracts";
import { createPluginDocument, createPluginWindow, parsePluginMarkup, renderPluginDom } from "../dom/index";
import { zoteroInternals } from "../zotero/index";

export interface DomLayer {
	createPluginDocument: CreatePluginDocument;
	parsePluginMarkup: ParsePluginMarkup;
	renderPluginDom: RenderPluginDom;
	/** a window around a document (pref pane scripts); optional so tests can leave it out */
	createPluginWindow?: CreatePluginWindow;
}

let dom: DomLayer | null = { createPluginDocument, createPluginWindow, parsePluginMarkup, renderPluginDom };
let internalsFn: GetZoteroInternals | null = zoteroInternals;

export const setDomLayer = (d: DomLayer | null) => {
	dom = d;
};
export const setInternalsAccessor = (f: GetZoteroInternals | null) => {
	internalsFn = f;
};
export const domLayer = () => dom;

/** A stand-in Zotero.Item for a list row: the fields a row carries, enough for a dataProvider that reads the title or the type. */
function stubItem(data: Record<string, unknown>, libraryID: number) {
	const key = String(data.key ?? "");
	return {
		key,
		id: key,
		libraryID,
		itemType: data.itemType,
		isRegularItem: () => data.itemType !== "attachment" && data.itemType !== "note",
		isNote: () => data.itemType === "note",
		isAttachment: () => data.itemType === "attachment",
		getField: (f: string) => {
			const v = data[f === "publicationTitle" && data.publication ? "publication" : f];
			return typeof v === "string" || typeof v === "number" ? String(v) : "";
		},
		getDisplayTitle: () => String(data.title ?? ""),
		getTags: () => ((data.tags as { tag: string; type?: number }[] | undefined) ?? []).map((t) => ({ tag: t.tag, type: t.type ?? 0 })),
	};
}

export const stubInternals: ZoteroInternals = {
	itemFromRow: (row: ItemRow) => stubItem(row, 1),
	itemFromData: (data, libraryId) => stubItem(data as unknown as Record<string, unknown>, libraryId),
	notify: () => {},
	markReady: () => {},
};

export function internalsOf(zotero: ZoteroGlobal): ZoteroInternals {
	try {
		return internalsFn?.(zotero) ?? stubInternals;
	} catch {
		return stubInternals;
	}
}

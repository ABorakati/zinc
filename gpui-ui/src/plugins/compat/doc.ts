// The document the compat components create elements in. Zotero's modules use the global `document`; here the table (or react-dom) sets the
// active document around the calls it makes, and anything called outside that falls back to a private HTML document.
import type { PluginDocument } from "../contract";
import { createPluginDocument } from "../dom/document";

let active: PluginDocument | null = null;
let fallback: PluginDocument | null = null;

export const currentDocument = (): PluginDocument => active ?? (fallback ??= createPluginDocument({ kind: "html" }));

export function withDocument<T>(doc: PluginDocument | null, fn: () => T): T {
	const prev = active;
	if (doc) active = doc;
	try {
		return fn();
	} finally {
		active = prev;
	}
}

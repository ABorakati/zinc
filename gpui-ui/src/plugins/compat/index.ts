// What `window.require(id)` resolves in Zinc: stand-ins for the few of Zotero's bundled modules plugins use to draw a table (see ../README.md).
// Anything else is not part of Zinc and throws.
import * as icons from "./icons";
import * as React from "./react";
import ReactDOM from "./react-dom";
import * as ReactDOMNs from "./react-dom";
import * as ReactIntl from "./react-intl";
import { createCollectionTreeModule, createItemTreeModule, type TreeContext } from "./trees";
import VirtualizedTable from "./virtualized-table";

export { VirtualizedTable, React, ReactDOM };
export type { TreeContext };

const treeModules = new WeakMap<TreeContext, { collection: unknown; item: unknown }>();
const modulesOf = (t: TreeContext) => {
	let m = treeModules.get(t);
	if (!m) treeModules.set(t, (m = { collection: createCollectionTreeModule(t), item: createItemTreeModule(t) }));
	return m;
};

/** CommonJS `require` of Zotero's window for the modules Zinc has a stand-in for. */
export function compatRequire(id: string, trees?: TreeContext): unknown {
	switch (id) {
		case "react":
			return React.default;
		case "react-dom":
			return { ...ReactDOM, ...ReactDOMNs, default: ReactDOM };
		case "react-intl":
			return ReactIntl;
		case "components/virtualized-table":
			return VirtualizedTable;
		case "components/icons":
			return icons;
		// Zotero's own trees: need the Zotero object (through `trees`) to read the library from
		case "chrome://zotero/content/collectionTree.js":
			if (trees) return modulesOf(trees).collection;
			break;
		case "chrome://zotero/content/itemTree.js":
		case "chrome://zotero/content/collectionViewItemTree.js":
			if (trees) return modulesOf(trees).item;
			break;
	}
	throw new Error(`window.require("${id}") is not supported in Zinc: Zotero's React components are not part of Zinc`);
}

// What `window.require(id)` resolves in Zinc: stand-ins for the few of Zotero's bundled modules plugins use to draw a table (see ../README.md).
// Anything else is not part of Zinc and throws.
import * as icons from "./icons";
import * as React from "./react";
import ReactDOM from "./react-dom";
import * as ReactDOMNs from "./react-dom";
import * as ReactIntl from "./react-intl";
import VirtualizedTable from "./virtualized-table";

export { VirtualizedTable, React, ReactDOM };

/** CommonJS `require` of Zotero's window for the modules Zinc has a stand-in for. */
export function compatRequire(id: string): unknown {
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
	}
	throw new Error(`window.require("${id}") is not supported in Zinc: Zotero's React components are not part of Zinc`);
}

// bun test src/plugins/dom/parser.test.ts -- raw-text elements (style, script) closed by a namespaced tag, as XHTML preference panes write them.
import { describe, expect, test } from "bun:test";
import { createPluginDocument, parsePluginMarkup } from "./document";
import type { DocumentImpl } from "./nodes";

// the shape of Actions & Tags' preferences.xhtml: a pane fragment with no xmlns declarations (Zotero supplies them when it loads
// the pane) and an <html:style> block before the content
const PANE = `<vbox id="pane" onload="init()">
	<html:style>.row { color: red; } .a > .b { margin: 0 }</html:style>
	<groupbox><html:div id="after-style"/></groupbox>
	<html:script>let x = 1;</html:script>
	<label id="after-script" value="ok"/>
</vbox>`;

type Q = { querySelector(s: string): { getAttribute(n: string): string | null } | null };

describe("namespaced raw-text close tags", () => {
	// "xhtml" is how managers/prefs.tsx parses a preference pane (into an HTML document); before the fix it lost everything after
	// the first </html:style>
	for (const mode of ["xhtml", "html"] as const)
		test(`${mode}: </html:style> and </html:script> end their element, so what follows is parsed (Actions & Tags' pane was empty)`, () => {
			const d = createPluginDocument({ kind: "html" }) as unknown as DocumentImpl;
			const f = parsePluginMarkup(d, PANE, mode) as unknown as Q;
			expect(f.querySelector("#after-style")).not.toBeNull();
			expect(f.querySelector("#after-script")?.getAttribute("value")).toBe("ok");
		});
});

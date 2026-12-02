// A bibliography entry ends with the spaces its style puts there ("...1321. "). The HTML cannot tell them from layout
// whitespace, so the formatter takes them from the engine's own plain-text output (the "trailing" of each entry) and
// htmlToRuns sets the entry's end to exactly that, whatever the HTML's indentation looks like.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { CslFormatter, type StyleSource } from "../../src/cite/docformat";
import { type CslItem, htmlToRuns, runsToPlain, trailingSpaces } from "../../src/cite/docfields";

const STYLE = `<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><id>zn-test-trailing</id><title>Trailing</title><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation><layout prefix="(" suffix=")" delimiter="; "><text variable="citation-number"/></layout></citation>
  <bibliography>
    <layout>
      <text variable="citation-number" suffix=". " display="left-margin"/>
      <group display="right-inline" suffix=". "><text variable="title"/></group>
    </layout>
  </bibliography>
</style>`;
const src: StyleSource = {
	styleXml: async () => STYLE,
	localeXml: async (l) => (l === "en-US" ? readFileSync(join(import.meta.dir, "fixtures", "locales-en-US.xml"), "utf8") : null),
};
const items = new Map<string, CslItem>([
	["1", { id: "1", type: "article-journal", title: "Outcomes" } as unknown as CslItem],
	["2", { id: "2", type: "article-journal", title: "More outcomes" } as unknown as CslItem],
]);
const citations = [{ citationID: "c1", noteIndex: 0, items: [{ id: "1" }, { id: "2" }] }];

describe("bibliography entry trailing space", () => {
	test("trailingSpaces reads the spaces before the line break that ends a plain-text entry", () => {
		expect(trailingSpaces("1.  Cho S. Outcomes. \n")).toBe(" ");
		expect(trailingSpaces("Cho S. Outcomes.\n")).toBe("");
		expect(trailingSpaces("Cho S. Outcomes.  \r\n")).toBe("  ");
		expect(trailingSpaces("Cho S. Outcomes. ")).toBe(" ");
		expect(trailingSpaces("")).toBe("");
	});
	test("htmlToRuns ends an entry with exactly the given spaces, whatever the closing div's indentation", () => {
		const entry = (indent: string) => `<div class="csl-entry">\n    <div class="csl-left-margin">1. </div><div class="csl-right-inline">Cho S. Outcomes.</div>\n${indent}</div>`;
		for (const indent of ["", " ", "  ", "   ", "      "]) {
			expect(runsToPlain(htmlToRuns(entry(indent), " "))).toBe("1. \tCho S. Outcomes. ");
			expect(runsToPlain(htmlToRuns(entry(indent), ""))).toBe("1. \tCho S. Outcomes.");
			expect(runsToPlain(htmlToRuns(entry(indent), "  "))).toBe("1. \tCho S. Outcomes.  ");
		}
		// a space the HTML holds inside the entry's text is the entry's own: it is not doubled
		const inline = '<div class="csl-entry">Smith J. Title. 2020; 1: 5. </div>';
		expect(runsToPlain(htmlToRuns(inline, " "))).toBe("Smith J. Title. 2020; 1: 5. ");
		expect(runsToPlain(htmlToRuns(inline, ""))).toBe("Smith J. Title. 2020; 1: 5.");
		// the space after italic text is plain text
		const runs = htmlToRuns('<div class="csl-entry">Smith J. <i>Title.</i></div>', " ");
		expect(runs[runs.length - 1]).toEqual({ t: " " });
	});
	test("the formatter gives each entry the trailing space of citeproc-js's own plain-text output", async () => {
		const fmt = await CslFormatter.create(src, "zn-test-trailing", "en-US");
		for (const out of [fmt.format(citations, items), fmt.formatDocument(citations, items), fmt.formatDocument(citations, items)]) {
			const entries = out.bibliography!.entries;
			expect(entries).toEqual(["1. \tOutcomes. ", "2. \tMore outcomes. "]);
			expect(out.bibliography!.all.map((e) => runsToPlain(e.defaultRuns))).toEqual(entries);
		}
	});
});

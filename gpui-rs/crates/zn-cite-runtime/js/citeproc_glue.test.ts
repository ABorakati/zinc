// Bun test: loads citeproc_commonjs.js through the same wrapper the browser build ships
// (citeproc_wrap_head.js + citeproc + citeproc_wrap_tail.js + citeproc_helpers.js, exactly as
// scripts/build-wasm-app.sh concatenates them) and formats the bundled APA / Vancouver styles.
// The expected output lives in citeproc_golden.json, which the native QuickJS worker test
// (`cargo test -p zn-cite-runtime`) checks too, so desktop and browser stay identical.
//
// Run:  bun test gpui-rs/crates/zn-cite-runtime/js
// Refresh the golden file (review the diff!):  ZN_UPDATE_GOLDEN=1 bun test gpui-rs/crates/zn-cite-runtime/js
import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const here = import.meta.dir;
const repo = resolve(here, "../../../..");
const fixtures = join(repo, "core/test/cite/fixtures");
const citeprocPath = [process.env.ZN_CITEPROC_JS, join(repo, "core/node_modules/citeproc/citeproc_commonjs.js")].find(
	(p): p is string => !!p && existsSync(p),
);
const goldenPath = join(here, "citeproc_golden.json");

const read = (p: string) => readFileSync(p, "utf8");

function loadGlue() {
	const g = globalThis as any;
	delete g.CSL;
	delete g.__znFormatItems;
	delete g.__znFormatDocument;
	const bundle =
		read(join(here, "citeproc_wrap_head.js")) +
		read(citeprocPath!) +
		read(join(here, "citeproc_wrap_tail.js")) +
		read(join(here, "citeproc_helpers.js"));
	(0, eval)(bundle); // classic global script, like <script src="citeproc-web.js">
	return g as {
		CSL: unknown;
		__znFormatItems: (...a: string[]) => string;
		__znFormatDocument: (...a: string[]) => string;
	};
}

const items = [
	{
		id: "ART00001",
		type: "article-journal",
		title: "Enhanced recovery after surgery in liver transplantation",
		author: [
			{ family: "Smith", given: "Jane" },
			{ family: "Jones", given: "Alan B" },
		],
		"container-title": "New England Journal of Medicine",
		volume: "382",
		issue: "5",
		page: "123-130",
		issued: { "date-parts": [[2020, 3, 15]] },
		DOI: "10.1000/xyz123",
	},
	{
		id: "BOOK0001",
		type: "book",
		title: "Principles of Surgery",
		author: [{ family: "Schwartz", given: "Seymour" }],
		publisher: "McGraw-Hill",
		"publisher-place": "New York",
		issued: { "date-parts": [[2019]] },
		edition: "11",
	},
];
const clusters = [["ART00001"], ["BOOK0001", "ART00001"], ["ART00001"]];

function run(glue: ReturnType<typeof loadGlue>) {
	const locale = read(join(fixtures, "locales-en-US.xml"));
	const out: Record<string, unknown> = {};
	for (const style of ["apa", "vancouver"]) {
		const xml = read(join(fixtures, `${style}.csl`));
		for (const fmt of ["text", "html"]) {
			out[`${style}/${fmt}/items`] = JSON.parse(
				glue.__znFormatItems(xml, locale, JSON.stringify(items), "both", fmt),
			);
			out[`${style}/${fmt}/document`] = JSON.parse(
				glue.__znFormatDocument(xml, locale, JSON.stringify(items), JSON.stringify(clusters), fmt),
			);
		}
	}
	return out;
}

describe.skipIf(!citeprocPath)("citeproc-js browser glue", () => {
	const glue = loadGlue();
	const result = run(glue);

	test("wrapper defines CSL and the glue functions without module/require", () => {
		expect(typeof (glue.CSL as any).Engine).toBe("function");
		expect(typeof glue.__znFormatItems).toBe("function");
		expect(typeof glue.__znFormatDocument).toBe("function");
		expect((globalThis as any).module).toBeUndefined();
	});

	test("APA text citation and bibliography", () => {
		const r = result["apa/text/items"] as { citations: string[]; bibliography: string };
		expect(r.citations[0]).toContain("Smith");
		expect(r.citations[0]).toContain("2020");
		expect(r.bibliography).toContain("Enhanced recovery after surgery in liver transplantation");
		expect(r.bibliography).toContain("Principles of Surgery");
	});

	test("Vancouver is numeric", () => {
		const r = result["vancouver/text/items"] as { citations: string[]; bibliography: string };
		expect(r.citations[0]).toMatch(/\d/);
		expect(r.bibliography).toContain("Smith");
	});

	test("document clusters produce one string per cluster and a bibliography", () => {
		const r = result["apa/html/document"] as { citations: string[]; bibliography: string };
		expect(r.citations).toHaveLength(clusters.length);
		expect(r.bibliography).toContain("csl-bib-body");
	});

	test("matches the golden output shared with the desktop QuickJS test", () => {
		if (process.env.ZN_UPDATE_GOLDEN) {
			writeFileSync(
				goldenPath,
				JSON.stringify({ items, clusters, expected: result }, null, 2) + "\n",
			);
		}
		const golden = JSON.parse(read(goldenPath));
		expect(result).toEqual(golden.expected);
	});

	test("the macro index changes nothing: same output as citeproc-js's own tree walk", () => {
		const proto = (glue.CSL as any).XmlJSON.prototype;
		const indexed = proto.getNodesByName;
		expect(typeof indexed.__znUnindexed).toBe("function");
		const locale = read(join(fixtures, "locales-en-US.xml"));
		const styles = [
			read(join(fixtures, "apa.csl")),
			read(join(fixtures, "vancouver.csl")),
			read(join(here, "../tests/fixtures/ieee.csl")),
			read(join(here, "../tests/fixtures/chicago-note.csl")),
		];
		const formatAll = () =>
			styles.flatMap((xml) =>
				["text", "html"].flatMap((fmt) => [
					glue.__znFormatItems(xml, locale, JSON.stringify(items), "both", fmt),
					glue.__znFormatDocument(xml, locale, JSON.stringify(items), JSON.stringify(clusters), fmt),
				]),
			);
		const g = globalThis as any;
		g.__znClearEngines();
		const withIndex = formatAll();
		try {
			proto.getNodesByName = indexed.__znUnindexed;
			g.__znClearEngines();
			expect(formatAll()).toEqual(withIndex);
		} finally {
			proto.getNodesByName = indexed;
			g.__znClearEngines();
		}
	});
});

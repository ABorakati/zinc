// Bun test: the sort-order oracle for the desktop collation shim (js/quickjs_intl_shim.js).
// Bun's JavaScriptCore has real ICU (like Firefox, which runs citeproc-js inside Zotero), so the
// APA bibliography and citation it produces here are the reference order. The native QuickJS test
// (`cargo test -p zn-cite-runtime`, `collation_matches_icu_oracle`) must reproduce
// citeproc_collation_golden.json exactly.
//
// Run:  bun test gpui-rs/crates/zn-cite-runtime/js
// Refresh the oracle (review the diff!):  ZN_UPDATE_GOLDEN=1 bun test gpui-rs/crates/zn-cite-runtime/js
import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const here = import.meta.dir;
const repo = resolve(here, "../../../..");
const fixtures = join(repo, "core/test/cite/fixtures");
const citeprocPath = [process.env.ZN_CITEPROC_JS, join(repo, "core/node_modules/citeproc/citeproc_commonjs.js")].find(
	(p): p is string => !!p && existsSync(p),
);
const goldenPath = join(here, "citeproc_collation_golden.json");
const read = (p: string) => readFileSync(p, "utf8");

// Author1..Author50 (numeric ordering), then names that need real collation: accents, case,
// particles, apostrophes and spaces (ignored by citeproc's ignorePunctuation).
const families = [
	...Array.from({ length: 50 }, (_, i) => `Author${i + 1}`),
	"Ångström",
	"Angstrom",
	"Zoë",
	"Zoe",
	"de la Cruz",
	"Delacroix",
	"van Gogh",
	"Vance",
	"Élise",
	"Elise",
	"smith",
	"Smith",
	"Äbel",
	"Abel",
	"Øberg",
	"Oberg",
	"O'Brien",
	"Obrien",
	"Müller",
	"Mueller",
	"Muller",
	"Çelik",
	"Celik",
	"Ibáñez",
	"Ibanez",
	"zimmermann",
	"Zimmermann",
	"Łukasz",
	"Lukas",
	"ßeta",
	"Ssang",
];

// Deterministic shuffle so input order never matches the expected order.
function shuffled<T>(list: T[]): T[] {
	const out = list.slice();
	let seed = 20261129;
	for (let i = out.length - 1; i > 0; i--) {
		seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
		const j = seed % (i + 1);
		[out[i], out[j]] = [out[j], out[i]];
	}
	return out;
}

const items = shuffled(families).map((family, i) => ({
	id: `ITEM${String(i).padStart(4, "0")}`,
	type: "book",
	title: `Collected works ${i}`,
	author: [{ family, given: "Ann" }],
	publisher: "Example Press",
	issued: { "date-parts": [[2000 + (i % 20)]] },
}));

function loadGlue() {
	const g = globalThis as any;
	delete g.CSL;
	delete g.__znFormatItems;
	delete g.__znFormatDocument;
	(0, eval)(
		read(join(here, "citeproc_wrap_head.js")) +
			read(citeprocPath!) +
			read(join(here, "citeproc_wrap_tail.js")) +
			read(join(here, "citeproc_helpers.js")),
	);
	return g.__znFormatItems as (...a: string[]) => string;
}

describe.skipIf(!citeprocPath)("citeproc-js sort order with ICU collation", () => {
	test("APA bibliography and citation match the committed oracle", () => {
		const formatItems = loadGlue();
		const locale = read(join(fixtures, "locales-en-US.xml"));
		const apa = read(join(fixtures, "apa.csl"));
		const result = JSON.parse(formatItems(apa, locale, JSON.stringify(items), "both", "text"));
		const order = (result.bibliography as string).split("\n").map((line) => line.split(",")[0]);
		if (process.env.ZN_UPDATE_GOLDEN) {
			writeFileSync(goldenPath, JSON.stringify({ items, order, expected: result }, null, 2) + "\n");
		}
		const golden = JSON.parse(read(goldenPath));
		expect(golden.items).toEqual(items);
		expect(order).toEqual(golden.order);
		expect(result).toEqual(golden.expected);
		// Sanity: this really is ICU order, not code-unit order.
		expect(order.indexOf("Author2")).toBeLessThan(order.indexOf("Author10"));
		expect(order.indexOf("Ångström")).toBeLessThan(order.indexOf("Author1"));
	});
});

// The measured figures the product pages show, read from the README's tables so they cannot drift from it.
import { section, tables } from "./readme";

export interface RaceData {
	id: string;
	label: string;
	icon: string;
	what: string;
	kind: "time" | "memory";
	zinc: number;
	zotero: number;
}

/** How many times larger the larger figure is: "31×", "4.1×". */
export function times(a: number, b: number): string {
	const n = Math.max(a, b) / Math.min(a, b);
	return `${n >= 10 ? Math.round(n) : Number(n.toFixed(1))}×`;
}

const pickFrom = (rows: string[][]) => (prefix: string) => {
	const row = rows.find((r) => r[0].startsWith(prefix));
	if (!row) throw new Error(`README.md: no table row starts with "${prefix}"`);
	return row;
};
const vs = pickFrom(tables(section("### Zinc against Zotero 10"))[0].rows);
const word = pickFrom(tables(section("## The Word add-in"))[0].rows);

/** "0.53 s (0.52 to 0.53)" as 530 (milliseconds), "783 MB (757 to 887)" as 783. */
function amount(cell: string): number {
	const m = /^([\d.,]+)\s*(ms|s|MB)/.exec(cell.trim());
	if (!m) throw new Error(`README.md: not a time or a size: "${cell}"`);
	const n = Number(m[1].replace(/,/g, ""));
	return m[2] === "s" ? Math.round(n * 1000) : n;
}
const ready = vs("Library ready");
const search = vs("Search through the local API, common word");
const memory = vs("Memory, working set");
const save = vs("Save a paper from the browser");
const references = vs("Reference list, 50 papers in Vancouver");
export const speedRaces: RaceData[] = [
	{ id: "ready", label: "Library ready", icon: "app-window", what: "From launch until the library answers.", kind: "time", zotero: amount(ready[1]), zinc: amount(ready[2]) },
	{ id: "search", label: "Search", icon: "search", what: "One search for a common word.", kind: "time", zotero: amount(search[1]), zinc: amount(search[2]) },
	{ id: "save", label: "Save", icon: "globe", what: "The app's own part: from the browser's request until the paper is in the library. With each app's own browser button, from the click that saves to the paper on screen took about 0.5 s in Zinc and 1.5 s in Zotero.", kind: "time", zotero: amount(save[1]), zinc: amount(save[2]) },
	{ id: "cite", label: "Cite", icon: "quote", what: "References for 50 papers in Vancouver style.", kind: "time", zotero: amount(references[1]), zinc: amount(references[2]) },
	{ id: "memory", label: "Memory", icon: "memory-stick", what: "Memory in use with the library open, counting every process.", kind: "memory", zotero: amount(memory[1]), zinc: amount(memory[2]) },
];

const wordRefresh = word("APA: refresh all");
const wordBib = word("APA: insert bibliography");
const wordStyleVan = word("Change style: APA to Vancouver");
const wordStyleApa = word("Change style: Vancouver to APA");
const wordInsertVanStart = word("Vancouver: insert one citation at the start");
const wordInsertApaWarm = word("APA: insert one citation (warm)");
export const citeRaces: RaceData[] = [
	{ id: "style-apa", label: "Change style", icon: "palette", what: "Switching a 200-citation Word document from Vancouver to APA (APA to Vancouver: 1.6 s vs 15.6 s).", kind: "time", zotero: amount(wordStyleApa[1]), zinc: amount(wordStyleApa[2]) },
	{ id: "refresh", label: "Refresh", icon: "refresh-cw", what: "Refreshing all 200 APA citations and the bibliography in visible Word.", kind: "time", zotero: amount(wordRefresh[1]), zinc: amount(wordRefresh[2]) },
	{ id: "bib", label: "Bibliography", icon: "list", what: "Inserting a 120-reference APA bibliography into Word.", kind: "time", zotero: amount(wordBib[1]), zinc: amount(wordBib[2]) },
	{ id: "insert-renum", label: "Insert (renumber)", icon: "plus", what: "Inserting a citation at the start of a 200-citation Vancouver document, renumbering every citation (warm APA insert: 1.3 s vs 2.3 s).", kind: "time", zotero: amount(wordInsertVanStart[1]), zinc: amount(wordInsertVanStart[2]) },
];
void wordStyleVan;
void wordInsertApaWarm;

/** "1872 ms (1823 to 1890)" as "1,872 ms". */
const shown = (cell: string) => cell.replace(/\s*\(.*$/, "").replace(/\d{4,}/, (n) => Number(n).toLocaleString("en-GB"));
export const speedTable = (
	[
		["app-window", "Window on screen", "Window on screen", "faster"],
		["library", "Library ready", "Library ready", "faster"],
		["search", "Search, common word", "Search through the local API, common word", "faster"],
		["file-search", "Search, notes and PDF text", "Search through the local API, full text", "faster"],
		["globe", "Save a paper, the app's part only", "Save a paper from the browser", "faster"],
		["quote", "References for 50 papers", "Reference list, 50 papers in Vancouver", "faster"],
		["memory-stick", "Memory in use", "Memory, working set", "less"],
		["package", "Program folder", "Program folder", "smaller"],
		["database", "Library file on disk", "Library database", "smaller"],
	] as const
).map(([icon, label, prefix, better]) => {
	const r = vs(prefix);
	const [zotero, zinc] = [amount(r[1]), amount(r[2])];
	return { icon, label, zotero: shown(r[1]), zinc: shown(r[2]), zincWins: zinc < zotero, times: `${times(zinc, zotero)} ${zinc < zotero ? better : "larger"}` };
});

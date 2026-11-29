// Writes tests/fixtures/html/expected/<fixture>.html: what Zotero's own note editor saves for each fixture note (the oracle's
// save(load(html))). tests/html.rs checks the Rust reader and writer against them byte for byte.
//   bun fuzz/gen-goldens.ts
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { loadOracle } from "./oracle";

const dir = new URL("../tests/fixtures/html/", import.meta.url).pathname;
const out = dir + "expected/";
mkdirSync(out, { recursive: true });
const o = await loadOracle();
for (const f of readdirSync(dir).filter((f) => f.endsWith(".html")).sort()) {
	const A = o.load(readFileSync(dir + f, "utf8").trim());
	writeFileSync(out + f, o.save(A.doc, A.metadata));
	console.log("wrote", f);
}

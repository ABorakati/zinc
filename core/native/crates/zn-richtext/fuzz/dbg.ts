// debugging aid: bun fuzz/dbg.ts <bridge> <html-file>   prints the first difference between Zotero's load and the Rust load
import { loadOracle } from "./oracle";
import { Bridge } from "./bridge";
import { firstDiff, stableDoc } from "./checks";
const o = await loadOracle();
const b = new Bridge(process.argv[2]!);
const html = await Bun.file(process.argv[3]!).text();
const A = o.load(html.replace(/\n$/, ""));
const r = await b.call({ op: "load", html: html.replace(/\n$/, "") });
console.log(firstDiff(stableDoc(r.doc), stableDoc(A.doc)));
console.log(JSON.stringify(A.doc).slice(0, 1500));
b.close();

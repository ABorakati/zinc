// Refresh Zinc's bundled CSL styles from the official repository.
//
//   bun gpui-rs/scripts/update-bundled-csl-styles.ts <commit-or-branch>
//
// Reads the file list from `BUNDLED_STYLES` in zn-cite-runtime/src/styles.rs and downloads each
// `<id>.csl` (or `dependent/<id>.csl`) from citation-style-language/styles at the given ref into
// zn-cite-runtime/styles/. It does not add or rename styles: edit styles.rs for that.
import { join } from "node:path";

const ref = process.argv[2];
if (!ref) {
  console.error("usage: bun update-bundled-csl-styles.ts <commit-or-branch>");
  process.exit(1);
}
const crate = join(import.meta.dir, "../crates/zn-cite-runtime");
const source = await Bun.file(join(crate, "src/styles.rs")).text();
const ids = [...source.matchAll(/include_str!\("\.\.\/styles\/([a-z0-9-]+)\.csl"\)/g)].map((m) => m[1]);
if (ids.length === 0) throw new Error("no bundled styles found in styles.rs");

const base = `https://raw.githubusercontent.com/citation-style-language/styles/${ref}/`;
let failed = 0;
for (const id of ids) {
  let res = await fetch(`${base}${id}.csl`);
  if (!res.ok) res = await fetch(`${base}dependent/${id}.csl`);
  if (!res.ok) {
    console.error(`missing: ${id} (${res.status})`);
    failed++;
    continue;
  }
  await Bun.write(join(crate, "styles", `${id}.csl`), await res.text());
  console.log(`updated ${id}`);
}
if (failed) process.exit(1);
console.log(`\n${ids.length} styles from ${ref}. Update the commit in styles/README.md.`);

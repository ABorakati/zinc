// Writes gpui-rs/assets/third-party/rust-crates.json: every crate the desktop app and the zinc command
// are built from (normal and build dependencies of zn-gpui-app and zn-cli, all platforms), with
// its version, licence and repository, for Settings > About. Run after changing dependencies:
//   bun scripts/third-party-licenses.ts
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dir, "..");
const meta = Bun.spawnSync(
  ["cargo", "metadata", "--offline", "--format-version", "1", "--manifest-path", "gpui-rs/Cargo.toml"],
  { cwd: root, stdout: "pipe", stderr: "inherit" },
);
if (meta.exitCode !== 0) process.exit(meta.exitCode ?? 1);
const md = JSON.parse(meta.stdout.toString());
const pkgs = new Map<string, any>(md.packages.map((p: any) => [p.id, p]));
const nodes = new Map<string, any>(md.resolve.nodes.map((n: any) => [n.id, n]));
const roots = ["zn-gpui-app", "zn-cli"]
  .map((name) => md.workspace_members.find((id: string) => pkgs.get(id)?.name === name))
  .filter(Boolean);
const seen = new Set<string>();
const stack = [...roots];
while (stack.length) {
  const id = stack.pop()!;
  if (seen.has(id)) continue;
  seen.add(id);
  for (const d of nodes.get(id).deps) {
    if (d.dep_kinds.some((k: any) => k.kind === null || k.kind === "build")) stack.push(d.pkg);
  }
}
// Zinc's own crates (path dependencies) are left out; vendored third-party copies are listed.
const vendored = new Set([
  "accesskit_macos",
  "citationberg",
  "gpui",
  "gpui_platform_linux",
  "gpui_platform_windows",
  "gpui_renderer_d3d11",
]);
const crates = [...seen]
  .map((id) => pkgs.get(id))
  .filter((p) => p.source !== null || vendored.has(p.name))
  .map((p) => {
    // Some sub-crates of the citeproc-rs fork declare no licence; the project is MPL-2.0.
    const citeproc = p.name.startsWith("citeproc") && String(p.source).includes("citeproc-rs");
    return {
      name: p.name,
      version: p.version,
      license:
        p.license ??
        (citeproc ? "MPL-2.0" : p.license_file ? `see ${p.license_file.split(/[\\/]/).pop()}` : "unknown"),
      repository: p.repository ?? p.homepage ?? (citeproc ? "https://github.com/ABorakati/citeproc-rs" : ""),
    };
  })
  .sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
const out = join(root, "gpui-rs", "assets", "third-party");
mkdirSync(out, { recursive: true });
writeFileSync(join(out, "rust-crates.json"), JSON.stringify(crates, null, 1) + "\n");
console.log(`${crates.length} crates written to gpui-rs/assets/third-party/rust-crates.json`);

// Copies what the site shows from outside website/ into public/ (run by the docs:* scripts before dev and build).
//   docs/screenshots/**  -> public/screenshots/**   (generated copy, git-ignored)
//   the app icon         -> public/icon.svg, icon.png (gpui-rs/assets, else gpui-ui/assets or app/assets)
//   the Word sidebar     -> public/word-demo/**      (live demo build, generated, git-ignored)
//   the browser app demo -> public/app-demo/**       (pure-Rust gpui-rs WASM build, generated, git-ignored)
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const site = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repo = resolve(site, "..");

const shots = join(repo, "docs", "screenshots");
const out = join(site, "public", "screenshots");
rmSync(out, { recursive: true, force: true });
if (existsSync(shots)) cpSync(shots, out, { recursive: true });
else mkdirSync(out, { recursive: true });

for (const dir of [join(repo, "gpui-rs", "assets"), join(repo, "gpui-ui", "assets"), join(repo, "app", "assets")]) {
	let copied = false;
	for (const f of ["icon.svg", "icon.png"]) {
		if (existsSync(join(dir, f))) {
			cpSync(join(dir, f), join(site, "public", f));
			copied = true;
		}
	}
	if (copied) break;
}
// The live Word sidebar demo (pages/demo.astro): the sidebar's own code with the demo host (word/sidebar/src/demo.ts), its
// stylesheet, an index.html that loads demo.js, and the styles and locales in word-demo/.
{
	const side = join(repo, "word", "sidebar");
	const demo = join(site, "public", "word-demo");
	rmSync(demo, { recursive: true, force: true });
	mkdirSync(demo, { recursive: true });
	const nativeBrowserStub: import("bun").BunPlugin = {
		name: "word-demo-native-stub",
		setup(b) {
			b.onResolve({ filter: /[/\\]native(\.ts)?$/ }, (a) =>
				a.importer.replaceAll("\\", "/").includes("/core/src/") ? { path: a.path, namespace: "native-stub" } : undefined,
			);
			b.onLoad({ filter: /.*/, namespace: "native-stub" }, () => ({
				contents: "export const nativeSlice = () => null; export const parseNativeHttpError = () => null;",
				loader: "js",
			}));
		},
	};
	const r = await Bun.build({
		entrypoints: [join(side, "src", "demo.ts")],
		outdir: demo,
		target: "browser",
		format: "esm",
		minify: true,
		plugins: [nativeBrowserStub],
	});
	if (!r.success) {
		for (const l of r.logs) console.error(l);
		throw new Error("word demo build failed");
	}
	cpSync(join(side, "style.css"), join(demo, "style.css"));
	const html = readFileSync(join(side, "index.html"), "utf8").replace('src="main.js"', 'src="demo.js"');
	if (!html.includes('src="demo.js"')) throw new Error("word demo: index.html no longer loads main.js");
	writeFileSync(join(demo, "index.html"), html);
	cpSync(join(site, "word-demo", "styles"), join(demo, "styles"), { recursive: true });
	cpSync(join(site, "word-demo", "locales"), join(demo, "locales"), { recursive: true });
}
// The app demo (pages/demo.astro, "The app"): the pure-Rust GPUI WebAssembly app built into gpui-rs/dist/web/ by
// gpui-rs/scripts/build-wasm-app.{ps1,sh}. Skipped with a note when not built yet, or when ZN_SKIP_APP_DEMO=1.
{
	const webDist = join(repo, "gpui-rs", "dist", "web");
	const webWasm = join(webDist, "pkg", "zn_gpui_web_bg.wasm");
	const demo = join(site, "public", "app-demo");
	if (process.env.ZN_SKIP_APP_DEMO === "1") console.log("[docs] app demo skipped (ZN_SKIP_APP_DEMO=1)");
	else if (existsSync(webWasm)) {
		rmSync(demo, { recursive: true, force: true });
		cpSync(webDist, demo, { recursive: true });
	} else {
		console.log(
			"[docs] app demo skipped: build gpui-rs/dist/web first with `pwsh -NoProfile -File gpui-rs/scripts/build-wasm-app.ps1 -Release` (or `bash gpui-rs/scripts/build-wasm-app.sh --release`)",
		);
	}
}
console.log("[docs] assets synced");

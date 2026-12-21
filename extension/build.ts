#!/usr/bin/env bun
// Clean-room MV3 browser extension bundler for Zinc (`Apache-2.0`).
// Uses Bun only (`Bun.build` + `node:crypto` + `node:fs` + `node:path` + `node:zlib`).
//
// Usage:
//   bun extension/build.ts [options]
//
// Options:
//   --out <dir>           Output directory (default: extension/dist)
//   --firefox             Transform staged manifest.json for Firefox MV3 (no offscreen, background.scripts)
//   --store               Drop the manifest "key" for a Chrome Web Store / Edge Add-ons upload
//   --update-url <url>    Set Firefox browser_specific_settings.gecko.update_url (requires --firefox, HTTPS)
//   --updates-json <file> Write Mozilla WebExtensions updates.json for the packaged --zip/.xpi archive
//   --download-url <url>  HTTPS update_link written into --updates-json
//   --reader-only         Build only the EPUB/snapshot reader into <out>/reader
//   --library <dir>       Copy compiled WASM browser library into <out>/library
//   --version <semver>    Stamp manifest.json version / version_name (e.g. 0.4.4-beta.1)
//   --zip <outfile>       Package the output directory into a zip or .xpi archive
//   --minify              Minify bundled JavaScript output
//   -h, --help            Show this help message

import { createHash } from "node:crypto";
import {
	cpSync,
	existsSync,
	mkdirSync,
	readFileSync,
	readdirSync,
	rmSync,
	statSync,
	writeFileSync,
} from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { deflateRawSync } from "node:zlib";

const EXT_DIR = import.meta.dir;

export type ExtensionTarget = "chrome" | "firefox";

export interface BuildOptions {
	outDir: string;
	readerOnly: boolean;
	firefox?: boolean;
	store?: boolean;
	libraryDir?: string;
	version?: string;
	zipPath?: string;
	updateUrl?: string;
	updatesJsonPath?: string;
	downloadUrl?: string;
	minify: boolean;
}

export interface FirefoxUpdatesManifestInput {
	addonId: string;
	version: string;
	updateLink: string;
	sha256: string;
}

export interface FirefoxUpdatesManifest {
	addons: Record<
		string,
		{
			updates: Array<{
				version: string;
				update_link: string;
				update_hash: string;
			}>;
		}
	>;
}

function assertHttpsUrl(raw: string, label: string): string {
	const trimmed = raw.trim();
	if (!trimmed) {
		throw new Error(`Invalid ${label}: URL cannot be empty.`);
	}
	let parsed: URL;
	try {
		parsed = new URL(trimmed);
	} catch {
		throw new Error(`Invalid ${label} "${raw}": must be a valid https:// URL.`);
	}
	if (parsed.protocol !== "https:") {
		throw new Error(`Invalid ${label} "${raw}": must use https://.`);
	}
	return trimmed;
}

/**
 * Build a Mozilla WebExtensions `updates.json` manifest for self-hosted Firefox `.xpi` auto-updates.
 */
export function buildFirefoxUpdatesManifest(
	input: FirefoxUpdatesManifestInput,
): FirefoxUpdatesManifest {
	const addonId = input.addonId.trim();
	if (!addonId) {
		throw new Error("Invalid Firefox updates manifest: addonId cannot be empty.");
	}
	const version = input.version.trim();
	if (!version) {
		throw new Error("Invalid Firefox updates manifest: version cannot be empty.");
	}
	const updateLink = assertHttpsUrl(input.updateLink, "Firefox update_link");
	const rawHash = input.sha256.trim().replace(/^sha256:/i, "").toLowerCase();
	if (!/^[0-9a-f]{64}$/.test(rawHash)) {
		throw new Error(
			`Invalid Firefox updates manifest sha256 "${input.sha256}": expected 64 hex characters.`,
		);
	}
	return {
		addons: {
			[addonId]: {
				updates: [
					{
						version,
						update_link: updateLink,
						update_hash: `sha256:${rawHash}`,
					},
				],
			},
		},
	};
}

/**
 * Transform the canonical MV3 manifest for the requested browser target.
 *
 * - `"chrome"`: keeps Chrome/Edge MV3 `service_worker` and `"offscreen"` permission.
 * - `"firefox"`: removes Chrome-only `"key"` and `"offscreen"` from `permissions`, converts
 *   `background: { service_worker, type }` to Firefox MV3
 *   `background: { scripts: ["background.js"], type: "module" }`, omits Chrome-only
 *   `version_name` to avoid AMO validator warnings, preserves `browser_specific_settings.gecko`,
 *   and optionally sets `browser_specific_settings.gecko.update_url` (HTTPS only).
 */
export function transformManifestForTarget(
	manifest: Record<string, unknown>,
	target: ExtensionTarget,
	updateUrl?: string,
): Record<string, unknown> {
	const out = structuredClone(manifest) as Record<string, unknown>;
	if (target === "firefox") {
		delete out.key;
		if (Array.isArray(out.permissions)) {
			out.permissions = out.permissions.filter((perm) => perm !== "offscreen");
		}
		const prevBg =
			out.background && typeof out.background === "object"
				? (out.background as Record<string, unknown>)
				: {};
		const script =
			typeof prevBg.service_worker === "string" && prevBg.service_worker.trim().length > 0
				? prevBg.service_worker.trim()
				: "background.js";
		const bgType =
			typeof prevBg.type === "string" && prevBg.type.trim().length > 0
				? prevBg.type.trim()
				: "module";
		out.background = {
			scripts: [script],
			type: bgType,
		};
		delete out.version_name;

		if (updateUrl !== undefined && updateUrl.trim().length > 0) {
			const validatedUrl = assertHttpsUrl(updateUrl, "Firefox update_url");
			const bss =
				out.browser_specific_settings && typeof out.browser_specific_settings === "object"
					? (out.browser_specific_settings as Record<string, unknown>)
					: {};
			const gecko =
				bss.gecko && typeof bss.gecko === "object"
					? (bss.gecko as Record<string, unknown>)
					: {};
			gecko.update_url = validatedUrl;
			bss.gecko = gecko;
			out.browser_specific_settings = bss;
		}
	}
	return out;
}

export interface ManifestVersion {
	version: string;
	version_name?: string;
}

/**
 * Convert a semver or tag string (e.g. "v0.4.4-beta.1", "0.4.4", "0.0.0-ci.42")
 * into Chrome/Edge MV3 manifest `version` (1-4 dot-separated integers 0..65535)
 * and optional `version_name` for prereleases.
 */
export function parseExtensionVersion(raw: string): ManifestVersion {
	const cleaned = raw.trim().replace(/^v/i, "");
	if (!cleaned) {
		throw new Error("Invalid --version: value cannot be empty.");
	}

	// Strip optional +build metadata from version_name comparison, keep cleaned as version_name if prerelease/build
	const [withoutBuild] = cleaned.split("+", 1);
	const dashIdx = withoutBuild!.indexOf("-");
	const corePart = dashIdx >= 0 ? withoutBuild!.slice(0, dashIdx) : withoutBuild!;
	const prePart = dashIdx >= 0 ? withoutBuild!.slice(dashIdx + 1) : "";

	const coreSegments = corePart.split(".");
	if (coreSegments.length < 1 || coreSegments.length > 4) {
		throw new Error(
			`Invalid --version "${raw}": expected 1 to 4 numeric segments (e.g. 0.4.4 or 0.4.4-beta.1).`,
		);
	}

	const nums: number[] = [];
	for (const seg of coreSegments) {
		if (!/^(0|[1-9][0-9]*)$/.test(seg)) {
			throw new Error(
				`Invalid --version "${raw}": segment "${seg}" must be a non-negative integer without leading zeros.`,
			);
		}
		const n = Number(seg);
		if (!Number.isInteger(n) || n < 0 || n > 65535) {
			throw new Error(
				`Invalid --version "${raw}": segment "${seg}" must be between 0 and 65535 for MV3 manifests.`,
			);
		}
		nums.push(n);
	}

	if (!prePart) {
		const hasBuildMeta = cleaned.includes("+");
		return hasBuildMeta
			? { version: nums.join("."), version_name: cleaned }
			: { version: nums.join(".") };
	}

	// Prerelease: pad core to 3 segments (major.minor.patch), then append numeric prerelease counter as 4th segment.
	if (nums.length > 3) {
		throw new Error(
			`Invalid --version "${raw}": prerelease versions may have at most 3 core numeric segments before "-".`,
		);
	}
	while (nums.length < 3) {
		nums.push(0);
	}

	// Extract the last numeric identifier in the prerelease (e.g. "beta.1" -> 1, "ci.42" -> 42, "alpha" -> 0).
	const preTokens = prePart.split(".");
	let preNum = 0;
	for (let i = preTokens.length - 1; i >= 0; i--) {
		const tok = preTokens[i]!;
		if (/^[0-9]+$/.test(tok)) {
			const parsed = Number(tok);
			if (!Number.isInteger(parsed) || parsed < 0 || parsed > 65535) {
				throw new Error(
					`Invalid --version "${raw}": prerelease number "${tok}" must be between 0 and 65535.`,
				);
			}
			preNum = parsed;
			break;
		}
	}

	nums.push(preNum);
	return {
		version: nums.join("."),
		version_name: cleaned,
	};
}

function usage(): string {
	return `Usage: bun extension/build.ts [options]

Options:
  --out <dir>           Output directory (default: extension/dist)
  --firefox             Stage Firefox MV3 manifest (background.scripts, no offscreen permission)
  --store               Drop the manifest "key" for a Chrome Web Store / Edge Add-ons upload
  --update-url <url>    Set Firefox gecko.update_url (requires --firefox, HTTPS)
  --updates-json <file> Write Mozilla updates.json for the packaged --zip/.xpi archive
  --download-url <url>  HTTPS update_link written into --updates-json
  --reader-only         Build only the reader bundle into <out>/reader
  --library <dir>       Copy compiled WASM browser library into <out>/library
  --version <semver>    Stamp manifest.json version / version_name
  --zip <outfile>       Package built output into a zip or .xpi archive
  --minify              Minify bundled JavaScript files
  -h, --help            Show this help message`;
}

export function parseArgs(argv: string[]): BuildOptions {
	let outDir = join(EXT_DIR, "dist");
	let readerOnly = false;
	let firefox = false;
	let store = false;
	let libraryDir: string | undefined;
	let version: string | undefined;
	let zipPath: string | undefined;
	let updateUrl: string | undefined;
	let updatesJsonPath: string | undefined;
	let downloadUrl: string | undefined;
	let minify = false;

	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i]!;
		if (arg === "-h" || arg === "--help") {
			console.log(usage());
			process.exit(0);
		} else if (arg === "--firefox") {
			firefox = true;
		} else if (arg === "--store") {
			store = true;
		} else if (arg === "--reader-only") {
			readerOnly = true;
		} else if (arg === "--minify") {
			minify = true;
		} else if (arg === "--out") {
			const val = argv[++i];
			if (!val) throw new Error("--out requires a directory path.");
			outDir = resolve(val);
		} else if (arg.startsWith("--out=")) {
			const val = arg.slice("--out=".length);
			if (!val) throw new Error("--out requires a directory path.");
			outDir = resolve(val);
		} else if (arg === "--library") {
			const val = argv[++i];
			if (!val) throw new Error("--library requires a directory path.");
			libraryDir = resolve(val);
		} else if (arg.startsWith("--library=")) {
			const val = arg.slice("--library=".length);
			if (!val) throw new Error("--library requires a directory path.");
			libraryDir = resolve(val);
		} else if (arg === "--version" || arg === "--tag") {
			const val = argv[++i];
			if (!val) throw new Error(`${arg} requires a semver value.`);
			version = val;
		} else if (arg.startsWith("--version=")) {
			const val = arg.slice("--version=".length);
			if (!val) throw new Error("--version requires a semver value.");
			version = val;
		} else if (arg.startsWith("--tag=")) {
			const val = arg.slice("--tag=".length);
			if (!val) throw new Error("--tag requires a semver value.");
			version = val;
		} else if (arg === "--zip") {
			const val = argv[++i];
			if (!val) throw new Error("--zip requires an output file path.");
			zipPath = resolve(val);
		} else if (arg.startsWith("--zip=")) {
			const val = arg.slice("--zip=".length);
			if (!val) throw new Error("--zip requires an output file path.");
			zipPath = resolve(val);
		} else if (arg === "--update-url") {
			const val = argv[++i];
			if (!val) throw new Error("--update-url requires an https:// URL.");
			updateUrl = val;
		} else if (arg.startsWith("--update-url=")) {
			const val = arg.slice("--update-url=".length);
			if (!val) throw new Error("--update-url requires an https:// URL.");
			updateUrl = val;
		} else if (arg === "--updates-json") {
			const val = argv[++i];
			if (!val) throw new Error("--updates-json requires an output file path.");
			updatesJsonPath = resolve(val);
		} else if (arg.startsWith("--updates-json=")) {
			const val = arg.slice("--updates-json=".length);
			if (!val) throw new Error("--updates-json requires an output file path.");
			updatesJsonPath = resolve(val);
		} else if (arg === "--download-url") {
			const val = argv[++i];
			if (!val) throw new Error("--download-url requires an https:// URL.");
			downloadUrl = val;
		} else if (arg.startsWith("--download-url=")) {
			const val = arg.slice("--download-url=".length);
			if (!val) throw new Error("--download-url requires an https:// URL.");
			downloadUrl = val;
		} else {
			throw new Error(`Unknown option: ${arg}\n\n${usage()}`);
		}
	}

	return {
		outDir,
		readerOnly,
		firefox,
		store,
		libraryDir,
		version,
		zipPath,
		updateUrl,
		updatesJsonPath,
		downloadUrl,
		minify,
	};
}

function assertExists(filePath: string, kind: "file" | "dir", label: string): void {
	if (!existsSync(filePath)) {
		throw new Error(`Missing required extension ${label}: ${filePath}`);
	}
	const st = statSync(filePath);
	if (kind === "file" && !st.isFile()) {
		throw new Error(`Expected file for extension ${label}, found directory: ${filePath}`);
	}
	if (kind === "dir" && !st.isDirectory()) {
		throw new Error(`Expected directory for extension ${label}, found file: ${filePath}`);
	}
}

function detectScriptFormat(htmlPath: string, scriptFileName: string): "esm" | "iife" {
	const html = readFileSync(htmlPath, "utf8");
	const escaped = scriptFileName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
	const tagRe = new RegExp(`<script\\b[^>]*\\bsrc=["'](?:\\.\\/)?${escaped}["'][^>]*>`, "i");
	const match = html.match(tagRe);
	if (match && /\btype=["']module["']/i.test(match[0])) {
		return "esm";
	}
	return "iife";
}

async function bundleEntry(opts: {
	entry: string;
	outDir: string;
	outFileName: string;
	format: "esm" | "iife";
	minify: boolean;
}): Promise<void> {
	mkdirSync(opts.outDir, { recursive: true });
	const result = await Bun.build({
		entrypoints: [opts.entry],
		outdir: opts.outDir,
		naming: opts.outFileName,
		target: "browser",
		format: opts.format,
		minify: opts.minify,
		sourcemap: "none",
	});
	if (!result.success) {
		const details = result.logs
			.map((log) => `${log.level}: ${log.message}`)
			.join("\n");
		throw new Error(
			`Bun.build failed for ${relative(EXT_DIR, opts.entry)}:\n${details || "(no bundler logs)"}`,
		);
	}
	const expectedOut = join(opts.outDir, opts.outFileName);
	if (!existsSync(expectedOut)) {
		throw new Error(`Bun.build succeeded but expected output was not created: ${expectedOut}`);
	}
}

function copyFileClean(src: string, dest: string): void {
	mkdirSync(dirname(dest), { recursive: true });
	cpSync(src, dest, { force: true });
}

function resolveQuickJsWasmSource(): string {
	const localPath = join(
		EXT_DIR,
		"node_modules",
		"@jitl",
		"quickjs-wasmfile-release-sync",
		"dist",
		"emscripten-module.wasm",
	);
	if (existsSync(localPath)) return localPath;
	try {
		const resolved = import.meta.resolve("@jitl/quickjs-wasmfile-release-sync/wasm");
		return resolved.startsWith("file://") ? fileURLToPath(resolved) : resolved;
	} catch {
		return localPath;
	}
}

async function buildReader(outDir: string, minify: boolean): Promise<string> {
	const readerSrcDir = join(EXT_DIR, "reader");
	const readerTs = join(readerSrcDir, "reader.ts");
	const readerHtml = join(readerSrcDir, "index.html");
	const readerCss = join(readerSrcDir, "reader.css");

	assertExists(readerTs, "file", "reader entrypoint (reader/reader.ts)");
	assertExists(readerHtml, "file", "reader page (reader/index.html)");
	assertExists(readerCss, "file", "reader stylesheet (reader/reader.css)");

	const readerOutDir = join(outDir, "reader");
	rmSync(readerOutDir, { recursive: true, force: true });
	mkdirSync(readerOutDir, { recursive: true });

	const readerFormat = detectScriptFormat(readerHtml, "reader.js");
	await bundleEntry({
		entry: readerTs,
		outDir: readerOutDir,
		outFileName: "reader.js",
		format: readerFormat,
		minify,
	});
	copyFileClean(readerHtml, join(readerOutDir, "index.html"));
	copyFileClean(readerCss, join(readerOutDir, "reader.css"));

	return readerOutDir;
}

interface ZipEntry {
	name: string;
	data: Uint8Array;
}

/** Write a standard cross-platform UTF-8 ZIP archive using node:zlib + Bun.hash.crc32. */
export function writeZip(entries: ZipEntry[]): Uint8Array {
	const chunks: Uint8Array[] = [];
	const central: Uint8Array[] = [];
	let offset = 0;
	const enc = new TextEncoder();
	const dosTime = 0;
	const dosDate = (1 << 5) | 1 | ((2026 - 1980) << 9);

	for (const entry of entries) {
		const nameBytes = enc.encode(entry.name);
		const crc = (Bun.hash.crc32(entry.data) as number) >>> 0;
		const deflated = new Uint8Array(deflateRawSync(entry.data));
		const useStore = deflated.length >= entry.data.length;
		const method = useStore ? 0 : 8;
		const payload = useStore ? entry.data : deflated;

		const local = new Uint8Array(30 + nameBytes.length);
		const lv = new DataView(local.buffer);
		lv.setUint32(0, 0x04034b50, true);
		lv.setUint16(4, 20, true);
		lv.setUint16(6, 0x0800, true);
		lv.setUint16(8, method, true);
		lv.setUint16(10, dosTime, true);
		lv.setUint16(12, dosDate, true);
		lv.setUint32(14, crc, true);
		lv.setUint32(18, payload.length, true);
		lv.setUint32(22, entry.data.length, true);
		lv.setUint16(26, nameBytes.length, true);
		local.set(nameBytes, 30);

		const cd = new Uint8Array(46 + nameBytes.length);
		const cv = new DataView(cd.buffer);
		cv.setUint32(0, 0x02014b50, true);
		cv.setUint16(4, 20, true);
		cv.setUint16(6, 20, true);
		cv.setUint16(8, 0x0800, true);
		cv.setUint16(10, method, true);
		cv.setUint16(12, dosTime, true);
		cv.setUint16(14, dosDate, true);
		cv.setUint32(16, crc, true);
		cv.setUint32(20, payload.length, true);
		cv.setUint32(24, entry.data.length, true);
		cv.setUint16(28, nameBytes.length, true);
		cv.setUint32(42, offset, true);
		cd.set(nameBytes, 46);

		chunks.push(local, payload);
		central.push(cd);
		offset += local.length + payload.length;
	}

	const cdSize = central.reduce((sum, c) => sum + c.length, 0);
	const eocd = new Uint8Array(22);
	const ev = new DataView(eocd.buffer);
	ev.setUint32(0, 0x06054b50, true);
	ev.setUint16(8, entries.length, true);
	ev.setUint16(10, entries.length, true);
	ev.setUint32(12, cdSize, true);
	ev.setUint32(16, offset, true);

	const parts = [...chunks, ...central, eocd];
	const totalLen = parts.reduce((sum, p) => sum + p.length, 0);
	const out = new Uint8Array(totalLen);
	let pos = 0;
	for (const part of parts) {
		out.set(part, pos);
		pos += part.length;
	}
	return out;
}

function collectFiles(rootDir: string, excludeAbsPath?: string): ZipEntry[] {
	const results: ZipEntry[] = [];
	const walk = (dir: string) => {
		const names = readdirSync(dir).sort();
		for (const name of names) {
			const full = join(dir, name);
			if (excludeAbsPath && resolve(full) === excludeAbsPath) {
				continue;
			}
			const st = statSync(full);
			if (st.isDirectory()) {
				walk(full);
			} else if (st.isFile()) {
				const rel = relative(rootDir, full).replace(/\\/g, "/");
				results.push({ name: rel, data: new Uint8Array(readFileSync(full)) });
			}
		}
	};
	walk(rootDir);
	return results;
}

function createZipArchive(
	sourceDir: string,
	zipOutPath: string,
): { fileCount: number; bytes: number; sha256: string } {
	const absZip = resolve(zipOutPath);
	const entries = collectFiles(sourceDir, absZip);
	if (entries.length === 0) {
		throw new Error(`Cannot create zip archive from empty directory: ${sourceDir}`);
	}
	const archive = writeZip(entries);
	mkdirSync(dirname(absZip), { recursive: true });
	writeFileSync(absZip, archive);
	const sha256 = createHash("sha256").update(archive).digest("hex");
	return { fileCount: entries.length, bytes: archive.length, sha256 };
}

export async function buildExtension(opts: BuildOptions): Promise<void> {
	if (opts.readerOnly) {
		const readerOutDir = await buildReader(opts.outDir, opts.minify);
		console.log(`[extension/build] Built clean-room reader -> ${readerOutDir}`);
		if (opts.zipPath) {
			const { fileCount, bytes } = createZipArchive(readerOutDir, opts.zipPath);
			console.log(
				`[extension/build] Packaged ${fileCount} reader files -> ${opts.zipPath} (${(bytes / 1024).toFixed(1)} KiB)`,
			);
		}
		return;
	}

	const manifestPath = join(EXT_DIR, "manifest.json");
	const backgroundTs = join(EXT_DIR, "src", "background.ts");
	const contentTs = join(EXT_DIR, "src", "content.ts");
	const detectTs = join(EXT_DIR, "src", "detect.ts");
	const popupDir = join(EXT_DIR, "src", "popup");
	const popupTs = join(popupDir, "popup.ts");
	const popupHtml = join(popupDir, "popup.html");
	const popupCss = join(popupDir, "popup.css");
	const optionsDir = join(EXT_DIR, "src", "options");
	const optionsTs = join(optionsDir, "options.ts");
	const optionsHtml = join(optionsDir, "options.html");
	const optionsCss = join(optionsDir, "options.css");
	const assetsDir = join(EXT_DIR, "assets");
	const quickJsWasmSrc = resolveQuickJsWasmSource();

	// Fail early with clear diagnostics if any required source entry is missing.
	assertExists(manifestPath, "file", "manifest (manifest.json)");
	assertExists(backgroundTs, "file", "background entrypoint (src/background.ts)");
	assertExists(contentTs, "file", "content entrypoint (src/content.ts)");
	assertExists(detectTs, "file", "page detector entrypoint (src/detect.ts)");
	assertExists(popupTs, "file", "popup entrypoint (src/popup/popup.ts)");
	assertExists(popupHtml, "file", "popup page (src/popup/popup.html)");
	assertExists(popupCss, "file", "popup stylesheet (src/popup/popup.css)");
	assertExists(optionsTs, "file", "options entrypoint (src/options/options.ts)");
	assertExists(optionsHtml, "file", "options page (src/options/options.html)");
	assertExists(optionsCss, "file", "options stylesheet (src/options/options.css)");
	assertExists(assetsDir, "dir", "assets directory (assets/)");
	assertExists(
		quickJsWasmSrc,
		"file",
		"QuickJS WASM binary (@jitl/quickjs-wasmfile-release-sync; run 'cd extension && bun install')",
	);
	if (opts.libraryDir) {
		assertExists(opts.libraryDir, "dir", `WASM library directory (--library ${opts.libraryDir})`);
	}

	const manifestRaw = readFileSync(manifestPath, "utf8");
	let manifest: Record<string, unknown>;
	try {
		manifest = JSON.parse(manifestRaw) as Record<string, unknown>;
	} catch (err) {
		throw new Error(`Failed to parse ${manifestPath} as JSON: ${(err as Error).message}`);
	}

	if (opts.updatesJsonPath) {
		if (!opts.zipPath) {
			throw new Error("--updates-json requires --zip <outfile>.");
		}
		if (!opts.downloadUrl) {
			throw new Error("--updates-json requires --download-url <https-url>.");
		}
		assertHttpsUrl(opts.downloadUrl, "--download-url");
	}

	if (opts.version) {
		const stamped = parseExtensionVersion(opts.version);
		manifest.version = stamped.version;
		if (stamped.version_name) {
			manifest.version_name = stamped.version_name;
		} else {
			delete manifest.version_name;
		}
	}

	const target: ExtensionTarget = opts.firefox ? "firefox" : "chrome";
	manifest = transformManifestForTarget(manifest, target, opts.updateUrl);
	// The key pins the id of unpacked installs; the stores assign their own and refuse a manifest that has one.
	if (opts.store) delete manifest.key;

	rmSync(opts.outDir, { recursive: true, force: true });
	mkdirSync(opts.outDir, { recursive: true });

	await bundleEntry({
		entry: backgroundTs,
		outDir: opts.outDir,
		outFileName: "background.js",
		format: "esm",
		minify: opts.minify,
	});

	await bundleEntry({
		entry: contentTs,
		outDir: opts.outDir,
		outFileName: "content.js",
		format: "iife",
		minify: opts.minify,
	});

	await bundleEntry({
		entry: detectTs,
		outDir: opts.outDir,
		outFileName: "detect.js",
		format: "iife",
		minify: opts.minify,
	});

	const popupOutDir = join(opts.outDir, "popup");
	await bundleEntry({
		entry: popupTs,
		outDir: popupOutDir,
		outFileName: "popup.js",
		format: detectScriptFormat(popupHtml, "popup.js"),
		minify: opts.minify,
	});
	copyFileClean(popupHtml, join(popupOutDir, "popup.html"));
	copyFileClean(popupCss, join(popupOutDir, "popup.css"));

	const optionsOutDir = join(opts.outDir, "options");
	await bundleEntry({
		entry: optionsTs,
		outDir: optionsOutDir,
		outFileName: "options.js",
		format: detectScriptFormat(optionsHtml, "options.js"),
		minify: opts.minify,
	});
	copyFileClean(optionsHtml, join(optionsOutDir, "options.html"));
	copyFileClean(optionsCss, join(optionsOutDir, "options.css"));

	await buildReader(opts.outDir, opts.minify);

	copyFileClean(quickJsWasmSrc, join(opts.outDir, "wasm", "quickjs.wasm"));
	cpSync(assetsDir, join(opts.outDir, "assets"), { recursive: true, force: true });
	writeFileSync(join(opts.outDir, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n", "utf8");

	if (opts.libraryDir) {
		const libOutDir = join(opts.outDir, "library");
		cpSync(opts.libraryDir, libOutDir, { recursive: true, force: true });
		console.log(`[extension/build] Copied WASM library -> ${libOutDir}`);
	}

	const verNote = manifest.version_name
		? `${String(manifest.version)} (${String(manifest.version_name)})`
		: String(manifest.version ?? "unversioned");
	const targetLabel = target === "firefox" ? "Firefox MV3" : "Chrome MV3";
	console.log(`[extension/build] Built Zinc ${targetLabel} extension v${verNote} -> ${opts.outDir}`);

	if (opts.zipPath) {
		const { fileCount, bytes, sha256 } = createZipArchive(opts.outDir, opts.zipPath);
		console.log(
			`[extension/build] Packaged ${fileCount} files -> ${opts.zipPath} (${(bytes / (1024 * 1024)).toFixed(2)} MiB)`,
		);
		if (opts.updatesJsonPath) {
			const gecko = (
				manifest.browser_specific_settings as { gecko?: { id?: unknown } } | undefined
			)?.gecko;
			const addonId = typeof gecko?.id === "string" ? gecko.id.trim() : "";
			if (!addonId) {
				throw new Error(
					"Cannot generate Firefox updates manifest: manifest.json is missing browser_specific_settings.gecko.id.",
				);
			}
			const updatesManifest = buildFirefoxUpdatesManifest({
				addonId,
				version: String(manifest.version ?? ""),
				updateLink: opts.downloadUrl!,
				sha256,
			});
			const absUpdates = resolve(opts.updatesJsonPath);
			mkdirSync(dirname(absUpdates), { recursive: true });
			writeFileSync(absUpdates, JSON.stringify(updatesManifest, null, 2) + "\n", "utf8");
			console.log(
				`[extension/build] Wrote Firefox updates manifest -> ${opts.updatesJsonPath} (sha256:${sha256.slice(0, 12)}...)`,
			);
		}
	}
}

if (import.meta.main) {
	try {
		const options = parseArgs(process.argv.slice(2));
		await buildExtension(options);
	} catch (err) {
		console.error(`[extension/build] Error: ${(err as Error).message}`);
		process.exit(1);
	}
}

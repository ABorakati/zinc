// Unpack a plugin: an .xpi (zip) or a folder (copied, so plugins never run out of the corpus) into <unpackedRoot>/<id>.
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { unzipSync } from "fflate";
import type { PluginManifest } from "../contract";
import { isInside } from "./paths";
import { zoteroSection } from "./version";

/** an .xpi is a few MB; refuse bombs well above the largest real plugin (17 MB unpacked) */
const MAX_UNPACKED_BYTES = 300 * 1024 * 1024;

export interface Unpacked {
	id: string;
	manifest: PluginManifest;
	rootDir: string;
}

/** path -> bytes of the files in the archive (directories skipped); rejects zip-slip names */
function readZip(xpi: string): Record<string, Uint8Array> {
	const files = unzipSync(new Uint8Array(readFileSync(xpi)));
	let total = 0;
	const out: Record<string, Uint8Array> = {};
	for (const [name, bytes] of Object.entries(files)) {
		if (name.endsWith("/")) continue;
		const parts = name.split("/");
		if (name.startsWith("/") || /^[A-Za-z]:/.test(name) || parts.includes("..") || name.includes("\\"))
			throw new Error(`unsafe path in archive: ${name}`);
		total += bytes.length;
		if (total > MAX_UNPACKED_BYTES) throw new Error("archive unpacks to too much data");
		out[name] = bytes;
	}
	return out;
}

function parseManifest(text: string): PluginManifest {
	return JSON.parse(text.replace(/^﻿/, "")) as PluginManifest;
}

/** an id becomes a folder name: keep it filesystem-safe (ids look like "name@example.com" or "{uuid}") */
export const safeId = (id: string) => id.replace(/[^A-Za-z0-9@._-]/g, "_");

/** the .xpi to use for a folder with no manifest.json of its own */
function findXpi(dir: string): string | null {
	const xpis = readdirSync(dir).filter((f) => f.endsWith(".xpi"));
	return xpis.length === 1 ? join(dir, xpis[0]!) : null;
}

function idOf(manifest: PluginManifest): string {
	const id = zoteroSection(manifest)?.id;
	if (!id) throw new Error("manifest.json has no applications.zotero.id");
	return id;
}

export function unpackPlugin(xpiOrDir: string, unpackedRoot: string): Unpacked {
	let src = resolve(xpiOrDir);
	if (!existsSync(src)) throw new Error(`plugin not found: ${src}`);
	if (statSync(src).isDirectory() && !existsSync(join(src, "manifest.json"))) {
		const xpi = findXpi(src);
		if (!xpi) throw new Error(`no manifest.json or single .xpi in ${src}`);
		src = xpi;
	}
	if (statSync(src).isDirectory()) {
		const manifest = parseManifest(readFileSync(join(src, "manifest.json"), "utf8"));
		const id = idOf(manifest);
		const rootDir = join(unpackedRoot, safeId(id));
		if (isInside(rootDir, src) || isInside(src, rootDir)) throw new Error("plugin folder overlaps its unpack target");
		rmSync(rootDir, { recursive: true, force: true });
		// the source folder may hold the .xpi it was unpacked from, and a src zip: neither is plugin code
		cpSync(src, rootDir, { recursive: true, filter: (p) => !/\.(xpi|zip)$/i.test(p) });
		return { id, manifest, rootDir };
	}
	const files = readZip(src);
	const mf = files["manifest.json"];
	if (!mf) throw new Error("manifest.json missing from the archive");
	const manifest = parseManifest(new TextDecoder().decode(mf));
	const id = idOf(manifest);
	const rootDir = join(unpackedRoot, safeId(id));
	rmSync(rootDir, { recursive: true, force: true });
	for (const [name, bytes] of Object.entries(files)) {
		const dest = join(rootDir, name);
		if (!isInside(dest, rootDir)) throw new Error(`unsafe path in archive: ${name}`);
		mkdirSync(dirname(dest), { recursive: true });
		writeFileSync(dest, bytes);
	}
	return { id, manifest, rootDir };
}

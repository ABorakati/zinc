// File access for plugin code (Zotero.File, IOUtils, PathUtils), confined to Zinc's scratch folders. Plugins may read their own
// unpacked files plus dataDir/profileDir and write only inside dataDir/profileDir. Everything else throws, symlinks included.
import { existsSync, realpathSync } from "node:fs";
import { dirname, resolve, sep, isAbsolute } from "node:path";
import { fileURLToPath } from "node:url";
import type { PluginHostServices } from "../contract";

const win = process.platform === "win32";
const norm = (p: string) => (win ? p.toLowerCase() : p);

/** realpath of the deepest existing ancestor + the not-yet-existing rest, so a symlink cannot lead out of a root */
function canonical(p: string): string {
	let cur = resolve(p);
	const rest: string[] = [];
	while (!existsSync(cur)) {
		const up = dirname(cur);
		if (up === cur) break;
		rest.unshift(cur.slice(up.length + (up.endsWith(sep) ? 0 : 1)));
		cur = up;
	}
	let real = cur;
	try {
		real = realpathSync(cur);
	} catch {}
	return rest.length ? resolve(real, ...rest) : real;
}

const inside = (p: string, root: string) => {
	const a = norm(p);
	const r = norm(root);
	return a === r || a.startsWith(r.endsWith(sep) ? r : r + sep);
};

export class FileAccessError extends Error {
	constructor(msg: string) {
		super(msg);
		this.name = "NotAllowedError";
	}
}

export interface FsScope {
	/** absolute, canonical path the plugin may read; throws FileAccessError */
	read(p: unknown): string;
	/** absolute, canonical path the plugin may write */
	write(p: unknown): string;
	/** turn a path / file: URL / resource:// URL / {path} object into a plain path without checking it */
	toPath(p: unknown): string;
}

export function createFsScope(host: PluginHostServices): FsScope {
	const toPath = (p: unknown): string => {
		let s: string;
		if (typeof p === "string") s = p;
		else if (p && typeof p === "object" && typeof (p as { path?: unknown }).path === "string") s = (p as { path: string }).path;
		else throw new TypeError("path must be a string");
		if (/^file:/i.test(s)) return fileURLToPath(s);
		if (/^(resource|chrome):/i.test(s)) {
			const r = host.resolveURI(s);
			if (!r) throw new FileAccessError(`cannot resolve ${s}`);
			return r;
		}
		if (!isAbsolute(s)) throw new FileAccessError(`path must be absolute: ${s}`);
		return s;
	};
	const writeRoots = () => [host.dataDir, host.profileDir].filter(Boolean).map(canonical);
	const readRoots = () => [...writeRoots(), ...host.plugins().map((x) => canonical(x.rootDir))];
	return {
		toPath,
		read(p) {
			const c = canonical(toPath(p));
			if (!readRoots().some((r) => inside(c, r))) throw new FileAccessError(`read outside the plugin folders refused: ${c}`);
			return c;
		},
		write(p) {
			const c = canonical(toPath(p));
			if (!writeRoots().some((r) => inside(c, r))) throw new FileAccessError(`write outside the plugin data folders refused: ${c}`);
			return c;
		},
	};
}

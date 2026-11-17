// IOUtils / PathUtils for plugin code, confined to Zinc's scratch folder: reads anywhere under the work dir (unpacked plugins, data,
// profile), writes only under data/, profile/ and tmp/. Anything else throws, so a plugin cannot read the user's files or edit
// another plugin's code.
import {
	cpSync,
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	renameSync,
	rmSync,
	statSync,
	writeFileSync,
	appendFileSync,
} from "node:fs";
import { basename, dirname, isAbsolute, join, normalize, parse, sep } from "node:path";
import { pathToFileURL } from "node:url";
import type { PluginHostServices } from "../contract";
import { hostInternals } from "./host";
import { fileURIToPath, isInside } from "./paths";

const denied = (op: string, path: string) =>
	Object.assign(new Error(`${op} not permitted outside Zinc's plugin folders: ${path}`), { name: "NotAllowedError" });

export function createIO(host: PluginHostServices, makeBytes: (b: Uint8Array) => Uint8Array) {
	const hi = hostInternals(host);
	const canRead = (p: string) => isInside(p, hi.workDir);
	const canWrite = (p: string) => [host.dataDir, host.profileDir, hi.tmpDir].some((d) => isInside(p, d));
	const rd = (op: string, p: string) =>
		canRead(p)
			? p
			: (() => {
					throw denied(op, p);
				})();
	const wr = (op: string, p: string) =>
		canWrite(p)
			? p
			: (() => {
					throw denied(op, p);
				})();
	const notFound = (e: unknown, p: string) => {
		if ((e as NodeJS.ErrnoException)?.code === "ENOENT")
			throw Object.assign(new Error(`file does not exist: ${p}`), { name: "NotFoundError" });
		throw e;
	};
	const guard = <T>(p: string, f: () => T): T => {
		try {
			return f();
		} catch (e) {
			return notFound(e, p);
		}
	};
	const bytesOf = (data: ArrayBufferView | ArrayBuffer) =>
		// isView, not instanceof: the buffer may come from the plugin's own realm
		ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data);

	const IOUtils = {
		readUTF8: async (p: string) => guard(p, () => readFileSync(rd("read", p), "utf8")),
		read: async (p: string, opts?: { maxBytes?: number }) =>
			guard(p, () => {
				const buf = readFileSync(rd("read", p));
				return makeBytes(new Uint8Array(opts?.maxBytes ? buf.subarray(0, opts.maxBytes) : buf));
			}),
		readJSON: async (p: string) => guard(p, () => JSON.parse(readFileSync(rd("read", p), "utf8"))),
		writeUTF8: async (p: string, text: string, opts?: { mode?: string; tmpPath?: string }) => {
			wr("write", p);
			mkdirSync(dirname(p), { recursive: true });
			if (opts?.mode === "append") appendFileSync(p, text);
			else writeFileSync(p, text);
			return Buffer.byteLength(text);
		},
		write: async (p: string, data: ArrayBufferView | ArrayBuffer) => {
			wr("write", p);
			mkdirSync(dirname(p), { recursive: true });
			const b = bytesOf(data);
			writeFileSync(p, b);
			return b.byteLength;
		},
		writeJSON: async (p: string, value: unknown) => {
			wr("write", p);
			mkdirSync(dirname(p), { recursive: true });
			writeFileSync(p, JSON.stringify(value));
		},
		exists: async (p: string) => canRead(p) && existsSync(p),
		remove: async (p: string, opts?: { recursive?: boolean; ignoreAbsent?: boolean }) => {
			wr("remove", p);
			if (!existsSync(p) && !opts?.ignoreAbsent)
				throw Object.assign(new Error(`file does not exist: ${p}`), { name: "NotFoundError" });
			rmSync(p, { recursive: !!opts?.recursive, force: true });
		},
		makeDirectory: async (p: string, opts?: { createAncestors?: boolean; ignoreExisting?: boolean }) => {
			wr("makeDirectory", p);
			if (existsSync(p) && opts?.ignoreExisting === false)
				throw Object.assign(new Error(`already exists: ${p}`), { name: "NoModificationAllowedError" });
			mkdirSync(p, { recursive: opts?.createAncestors !== false });
		},
		getChildren: async (p: string) => guard(p, () => readdirSync(rd("getChildren", p)).map((n) => join(p, n))),
		stat: async (p: string) =>
			guard(p, () => {
				const s = statSync(rd("stat", p));
				return {
					path: p,
					type: s.isDirectory() ? "directory" : "regular",
					size: s.size,
					lastModified: s.mtimeMs,
					creationTime: s.birthtimeMs,
					permissions: s.mode & 0o777,
				};
			}),
		copy: async (src: string, dest: string, opts?: { recursive?: boolean }) =>
			guard(src, () => cpSync(rd("copy", src), wr("copy", dest), { recursive: !!opts?.recursive })),
		move: async (src: string, dest: string) =>
			guard(src, () => {
				wr("move", src);
				mkdirSync(dirname(wr("move", dest)), { recursive: true });
				renameSync(src, dest);
			}),
	};

	const PathUtils = {
		join: (...parts: string[]) => join(...parts),
		joinRelative: (base: string, rel: string) => join(base, rel),
		filename: (p: string) => basename(p),
		parent: (p: string, depth = 1) => {
			let cur = p;
			for (let i = 0; i < depth; i++) cur = dirname(cur);
			return cur === p ? null : cur;
		},
		normalize: (p: string) => normalize(p),
		split: (p: string) => normalize(p).split(sep).filter(Boolean),
		isAbsolute: (p: string) => isAbsolute(p),
		splitExt: (p: string) => ({ dir: parse(p).dir, base: parse(p).name, ext: parse(p).ext }),
		toFileURI: (p: string) => pathToFileURL(p).href,
		fromFileURI: (u: string) => fileURIToPath(u),
		get profileDir() {
			return host.profileDir;
		},
		get localProfileDir() {
			return host.profileDir;
		},
		get tempDir() {
			return hi.tmpDir;
		},
		get osTempDir() {
			return hi.tmpDir;
		},
	};
	return { IOUtils, PathUtils };
}

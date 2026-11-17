// Zotero.File plus minimal IOUtils / PathUtils polyfills. All go through FsScope, so plugins only touch dataDir/profileDir (and read
// their own files). createIOUtils / createPathUtils are exported for the loader to put into each plugin sandbox.
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, extname, join, normalize, isAbsolute, sep } from "node:path";
import { pathToFileURL } from "node:url";
import type { PluginHostServices } from "../contract";
import { createFsScope, type FsScope } from "./fs-scope";

const enoent = (p: string) => Object.assign(new Error(`NotFoundError: ${p} does not exist`), { name: "NotFoundError" });

function mkdirp(p: string): void {
	mkdirSync(p, { recursive: true });
}

export function createIOUtils(host: PluginHostServices, scope: FsScope = createFsScope(host)) {
	const readBytes = (p: string) => {
		const abs = scope.read(p);
		if (!existsSync(abs)) throw enoent(abs);
		return readFileSync(abs);
	};
	const writeBytes = (p: string, data: Uint8Array | string, o?: { mode?: string; tmpPath?: string }) => {
		const abs = scope.write(p);
		if (o?.mode === "create" && existsSync(abs))
			throw Object.assign(new Error(`${abs} exists`), { name: "NoModificationAllowedError" });
		mkdirp(dirname(abs));
		writeFileSync(abs, data, { flag: o?.mode === "append" ? "a" : "w" });
		return typeof data === "string" ? Buffer.byteLength(data) : data.byteLength;
	};
	return {
		async read(p: string) {
			const b = readBytes(p);
			return new Uint8Array(b.buffer, b.byteOffset, b.byteLength);
		},
		async readUTF8(p: string) {
			return readBytes(p).toString("utf8");
		},
		async readJSON(p: string) {
			return JSON.parse(readBytes(p).toString("utf8"));
		},
		async write(p: string, data: Uint8Array, o?: { mode?: string }) {
			return writeBytes(p, data, o);
		},
		async writeUTF8(p: string, text: string, o?: { mode?: string }) {
			return writeBytes(p, text, o);
		},
		async writeJSON(p: string, v: unknown, o?: { mode?: string }) {
			return writeBytes(p, JSON.stringify(v), o);
		},
		async exists(p: string) {
			return existsSync(scope.read(p));
		},
		async makeDirectory(p: string, o?: { createAncestors?: boolean; ignoreExisting?: boolean }) {
			const abs = scope.write(p);
			if (existsSync(abs) && o?.ignoreExisting === false)
				throw Object.assign(new Error(`${abs} exists`), { name: "NoModificationAllowedError" });
			mkdirSync(abs, { recursive: o?.createAncestors !== false });
		},
		async remove(p: string, o?: { ignoreAbsent?: boolean; recursive?: boolean }) {
			const abs = scope.write(p);
			if (!existsSync(abs)) {
				if (o?.ignoreAbsent) return;
				throw enoent(abs);
			}
			rmSync(abs, { recursive: !!o?.recursive, force: true });
		},
		async getChildren(p: string, _o?: unknown) {
			const abs = scope.read(p);
			if (!existsSync(abs)) throw enoent(abs);
			return readdirSync(abs).map((n) => join(abs, n));
		},
		async stat(p: string) {
			const abs = scope.read(p);
			if (!existsSync(abs)) throw enoent(abs);
			const s = statSync(abs);
			return {
				path: abs,
				type: s.isDirectory() ? "directory" : "regular",
				size: s.size,
				lastModified: s.mtimeMs,
				creationTime: s.birthtimeMs,
			};
		},
		async copy(from: string, to: string) {
			const src = scope.read(from);
			const dst = scope.write(to);
			mkdirp(dirname(dst));
			copyFileSync(src, dst);
		},
		async move(from: string, to: string) {
			const src = scope.write(from);
			const dst = scope.write(to);
			mkdirp(dirname(dst));
			renameSync(src, dst);
		},
	};
}

export function createPathUtils(host: PluginHostServices) {
	const norm = (p: string) => normalize(p);
	return {
		join: (...parts: string[]) => join(...parts),
		joinRelative: (base: string, ...parts: string[]) => join(base, ...parts),
		filename: (p: string) => basename(p),
		parent: (p: string) => {
			const d = dirname(p);
			return d === p ? null : d;
		},
		normalize: norm,
		isAbsolute: (p: string) => isAbsolute(p),
		split: (p: string) => norm(p).split(sep).filter(Boolean),
		toFileURI: (p: string) => pathToFileURL(p).href,
		/** these two are the scratch folders, never the user's real Zotero folders */
		profileDir: host.profileDir,
		localProfileDir: host.profileDir,
		tempDir: join(host.dataDir, "tmp"),
		get osTempDir() {
			return join(host.dataDir, "tmp");
		},
	};
}

/** Zotero.File: the async content helpers, path helpers and directory iteration the corpus uses. */
export function createZoteroFile(host: PluginHostServices) {
	const scope = createFsScope(host);
	const io = createIOUtils(host, scope);
	const decode = (b: Uint8Array, charset?: string) => new TextDecoder(charset || "utf-8").decode(b);
	return {
		normalizeToUnix: (p: string) => String(p).replace(/\\/g, "/"),
		pathToFile: (p: string) => {
			const abs = scope.toPath(p);
			return {
				path: abs,
				leafName: basename(abs),
				get parent() {
					return { path: dirname(abs) };
				},
				exists: () => existsSync(scope.read(abs)),
				isDirectory: () => existsSync(abs) && statSync(abs).isDirectory(),
			};
		},
		getExtension: (p: string) => extname(String(p)).replace(/^\./, ""),
		getFileBaseName: (p: string) => basename(String(p), extname(String(p))),
		getContents(p: unknown, charset?: string, maxLength?: number): string {
			const s = decode(readFileSync(scope.read(p)), charset);
			return maxLength ? s.slice(0, maxLength) : s;
		},
		async getContentsAsync(p: unknown, charset?: string, maxLength?: number): Promise<string> {
			const abs = scope.read(p);
			if (!existsSync(abs)) throw enoent(abs);
			const s = decode(readFileSync(abs), charset);
			return maxLength ? s.slice(0, maxLength) : s;
		},
		/** the file as a binary string (one char per byte), as Zotero returns it */
		async getBinaryContentsAsync(p: unknown): Promise<string> {
			return readFileSync(scope.read(p)).toString("latin1");
		},
		/** read a chrome:// / resource:// resource of a plugin */
		async getResourceAsync(uri: string): Promise<string> {
			return this.getContentsAsync(uri);
		},
		/** data: string, Uint8Array or a stream-less blob; charset only matters for strings */
		async putContentsAsync(p: unknown, data: string | Uint8Array, _charset?: string): Promise<unknown> {
			const abs = scope.write(p);
			mkdirp(dirname(abs));
			writeFileSync(abs, data);
			return this.pathToFile(abs);
		},
		async createDirectoryIfMissingAsync(p: unknown): Promise<void> {
			mkdirp(scope.write(p));
		},
		async removeIfExists(p: unknown): Promise<boolean> {
			const abs = scope.write(p);
			if (!existsSync(abs)) return false;
			rmSync(abs, { recursive: true, force: true });
			return true;
		},
		async iterateDirectory(
			p: unknown,
			fn: (entry: { name: string; path: string; isDir: boolean }, index: number, stop: () => void) => unknown,
		) {
			const abs = scope.read(p);
			let stopped = false;
			const entries = readdirSync(abs, { withFileTypes: true });
			for (let i = 0; i < entries.length && !stopped; i++) {
				const e = entries[i];
				await fn({ name: e.name, path: join(abs, e.name), isDir: e.isDirectory() }, i, () => (stopped = true));
			}
		},
		/** copy to a name not taken yet ("a.txt" -> "a-1.txt") */
		copyToUnique(from: unknown, to: unknown): string {
			const src = scope.read(from);
			let dst = scope.write(to);
			const ext = extname(dst);
			const stem = dst.slice(0, dst.length - ext.length);
			for (let i = 1; existsSync(dst); i++) dst = `${stem}-${i}${ext}`;
			mkdirp(dirname(dst));
			copyFileSync(src, dst);
			return dst;
		},
		/** no shell to show a folder in: the path goes to the user as a notification instead */
		reveal(p: unknown): void {
			host.ui.notify(`Reveal: ${scope.toPath(p)}`, "info");
		},
		exists: (p: unknown) => existsSync(scope.read(p)),
	};
}

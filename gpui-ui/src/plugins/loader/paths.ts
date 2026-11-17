// Where plugin code may come from and where the sandbox may touch the disk. Plugins are third-party: sources must sit in the corpus
// (or a root a test registered), and file access from inside the sandbox is confined to Zinc's own scratch folder.
import { realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join, relative, resolve, sep } from "node:path";
import { CORPUS_DIR_NAME, WORK_DIR_NAME } from "../contract";

export const defaultCorpusDir = () => join(tmpdir(), CORPUS_DIR_NAME);
export const defaultWorkDir = () => join(tmpdir(), WORK_DIR_NAME);

const extraSourceRoots = new Set<string>();
/** Permit plugin sources under another folder: test fixtures, and the app's own installed-plugins folder (src/plugins/app.tsx). */
export function allowPluginSource(dir: string): void {
	extraSourceRoots.add(real(dir));
}

/** realpath when the path exists, else the lexical absolute path (so a symlink cannot smuggle a path out of its root) */
export function real(p: string): string {
	const abs = resolve(p);
	try {
		return realpathSync.native(abs);
	} catch {
		return abs;
	}
}

export function isInside(child: string, root: string): boolean {
	const rel = relative(real(root), real(child));
	return rel === "" || (!rel.startsWith("..") && !isAbsolute(rel));
}

/** throws unless `source` is inside the corpus (or a registered test root) */
export function assertAllowedSource(source: string): void {
	const roots = [defaultCorpusDir(), ...extraSourceRoots];
	if (!roots.some((r) => isInside(source, r))) throw new Error(`plugin source is outside the plugin corpus: ${source}`);
}

/** forward-slash path of a file URL's path part, with a "file:///" prefix; the form plugins expect for rootURI */
export function dirToFileURI(dir: string): string {
	const p = resolve(dir).split(sep).join("/");
	const enc = encodeURI(p).replace(/#/g, "%23").replace(/\?/g, "%3F");
	return `file://${enc.startsWith("/") ? "" : "/"}${enc}/`;
}

export function fileURIToPath(uri: string): string | null {
	if (!uri.startsWith("file://")) return null;
	let p = decodeURIComponent(uri.slice("file://".length).split(/[?#]/)[0]!);
	if (/^\/[A-Za-z]:/.test(p)) p = p.slice(1);
	return resolve(p.replace(/\/{2,}/g, "/"));
}

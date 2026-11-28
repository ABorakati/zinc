// Auto-export: keep a Better BibTeX/BibLaTeX/CSL file on disk in sync with a library or collection.
//
// The export list lives in bbt_autoexport. A scheduler polls bbt_state.changes (bumped by SQL triggers on every item /
// collection write, from any writer), waits for the quiet period of each export ("change": settings.autoExportDelay
// seconds after the last change, "idle": settings.autoExportIdle seconds), re-renders, and writes the file atomically
// (temp file in the same folder, then rename) only when the text actually changed.
import type { Database } from "bun:sqlite";
import { mkdirSync, renameSync, rmSync, writeFileSync, existsSync, readFileSync } from "node:fs";
import { dirname, extname, isAbsolute, join, resolve } from "node:path";
import { HttpError } from "../db";
import { gatherItems } from "../io/export";
import { exportBetterFormat, isBbtFormat } from "./export";
import { getSettings } from "./settings";
import type { AutoExport, AutoExportOptions, AutoExportScope, BbtExportFormat } from "./types";

interface Row {
	id: number;
	path: string;
	format: string;
	scope_type: string;
	scope_key: string | null;
	trigger: string;
	options: string;
	status: string;
	error: string | null;
	last_export: string | null;
	count: number | null;
	hash: string | null;
}

function toExport(db: Database, r: Row): AutoExport {
	let scopeName = "My Library";
	if (r.scope_type === "collection") {
		const c = db.query("SELECT name FROM collections WHERE key = ?").get(r.scope_key) as { name: string } | null;
		scopeName = c?.name ?? "(deleted collection)";
	}
	return {
		id: r.id,
		path: r.path,
		format: r.format as BbtExportFormat,
		scope: { type: r.scope_type as "library" | "collection", ...(r.scope_key ? { key: r.scope_key } : {}) },
		trigger: r.trigger === "idle" ? "idle" : "change",
		options: JSON.parse(r.options || "{}") as AutoExportOptions,
		status: r.status as AutoExport["status"],
		error: r.error,
		lastExport: r.last_export,
		count: r.count,
		scopeName,
	};
}

export function listAutoExports(db: Database): AutoExport[] {
	return (db.query("SELECT * FROM bbt_autoexport ORDER BY id").all() as Row[]).map((r) => toExport(db, r));
}

function getRow(db: Database, id: number): Row {
	const r = db.query("SELECT * FROM bbt_autoexport WHERE id = ?").get(id) as Row | null;
	if (!r) throw new HttpError(404, "auto-export not found");
	return r;
}

/** File types an auto-export may write: bibliography formats only, never a script, shortcut, config or document. */
const EXPORT_EXTENSIONS = new Set([".bib", ".bibtex", ".biblatex", ".json", ".yaml", ".yml", ".csl", ".txt", ".ris"]);

/** Folders no export may be written into (system and autostart locations). Compared case-insensitively on the normalised path. */
const PROTECTED_DIRS = [
	"c:/windows",
	"c:/program files",
	"c:/program files (x86)",
	"c:/programdata",
	"c:/system volume information",
	"/etc",
	"/bin",
	"/sbin",
	"/usr",
	"/boot",
	"/lib",
	"/lib64",
	"/proc",
	"/sys",
	"/dev",
	"/system",
	"/library",
	"/private/etc",
];
const PROTECTED_FRAGMENTS = ["/start menu/", "/startup/", "/appdata/roaming/microsoft/", "/.ssh/", "/.gnupg/", "/.config/autostart/"];

/** Refuse export targets that could damage the system or turn an export into code: UNC / device paths, odd extensions, system folders. */
export function checkExportTarget(path: string): string {
	if (typeof path !== "string" || !path.trim()) throw new HttpError(400, "path is required");
	if (!isAbsolute(path)) throw new HttpError(400, "path must be an absolute file path");
	if (/^[\\/]{2}/.test(path)) throw new HttpError(400, "network and device paths are not allowed as export targets");
	if (/[\x00-\x1f]/.test(path) || /:/.test(path.slice(2))) throw new HttpError(400, "invalid export path");
	const full = resolve(path);
	const ext = extname(full).toLowerCase();
	if (!EXPORT_EXTENSIONS.has(ext)) throw new HttpError(400, `export files must end in ${[...EXPORT_EXTENSIONS].join(", ")}`);
	const norm = full.replace(/\\/g, "/").toLowerCase();
	if (PROTECTED_DIRS.some((d) => norm === d || norm.startsWith(d + "/")) || PROTECTED_FRAGMENTS.some((p) => (norm + "/").includes(p))) {
		throw new HttpError(400, "exports cannot be written into system or startup folders");
	}
	return full;
}

/** Whether an existing file looks like a bibliography export (or is empty), so overwriting it with an export is plausible. */
export function looksLikeExport(file: string, format: string): boolean {
	try {
		return headLooksLikeExport(readFileSync(file, "utf8").slice(0, 4096), format);
	} catch {
		return false;
	}
}

/** Format-specific signature of the first bytes of a file (empty counts): an arbitrary .json/.yml/.txt is not an export. */
export function headLooksLikeExport(raw: string, format: string): boolean {
	const head = raw.replace(/^﻿/, "").trimStart();
	if (head === "") return true;
	if (format === "betterbibtex" || format === "betterbiblatex") {
		// optional % / # comment lines, then an entry, @string, @preamble or @comment
		return /^(?:[%#][^\n]*\n\s*)*@\w+\s*[{(]/.test(head);
	}
	if (format === "bettercsljson") {
		// a JSON array of objects (Better CSL JSON) with an "id" or "type", or an empty array
		return /^\[\s*\]/.test(head) || /^\[\s*\{[\s\S]*?"(?:id|type)"\s*:/.test(head);
	}
	if (format === "bettercslyaml") return /^(?:#[^\n]*\n\s*)*---\s*\n(?:[\s\S]*?\n)?references:/.test(head);
	return false;
}

export function addAutoExport(
	db: Database,
	a: { path: string; format: string; scope: AutoExportScope; trigger?: "change" | "idle"; options?: AutoExportOptions },
): AutoExport {
	if (!isBbtFormat(a.format)) throw new HttpError(400, "format must be betterbibtex, betterbiblatex, bettercsljson or bettercslyaml");
	checkExportTarget(a.path);
	const scope = a.scope ?? { type: "library" };
	if (scope.type !== "library" && scope.type !== "collection") throw new HttpError(400, "scope.type must be library or collection");
	if (scope.type === "collection") {
		if (!scope.key || !db.query("SELECT 1 FROM collections WHERE key = ?").get(scope.key))
			throw new HttpError(404, "collection not found");
	}
	const trigger = a.trigger === "idle" ? "idle" : "change";
	const id = Number(
		db
			.query(
				"INSERT INTO bbt_autoexport(path, format, scope_type, scope_key, trigger, options, status) VALUES(?, ?, ?, ?, ?, ?, 'pending')",
			)
			.run(
				resolve(a.path),
				a.format,
				scope.type,
				scope.type === "collection" ? scope.key! : null,
				trigger,
				JSON.stringify(a.options ?? {}),
			).lastInsertRowid,
	);
	return runAutoExport(db, id);
}

export function removeAutoExport(db: Database, id: number): boolean {
	return db.query("DELETE FROM bbt_autoexport WHERE id = ?").run(id).changes > 0;
}

const nowIso = () => new Date().toISOString().replace(/\.\d{3}Z$/, "Z");

/** Atomic write: temp file in the target folder, then rename over the destination. */
export function writeFileAtomic(path: string, text: string): void {
	mkdirSync(dirname(path), { recursive: true });
	const tmp = join(dirname(path), `.${Math.random().toString(36).slice(2)}.bbt-tmp`);
	try {
		writeFileSync(tmp, text);
		renameSync(tmp, path);
	} catch (e) {
		rmSync(tmp, { force: true });
		throw e;
	}
}

/** Render the export now and write the file when its text changed (or the file is gone). */
export function runAutoExport(db: Database, id: number): AutoExport {
	const r = getRow(db, id);
	db.query("UPDATE bbt_autoexport SET status = 'running' WHERE id = ?").run(id);
	try {
		const opts = JSON.parse(r.options || "{}") as AutoExportOptions;
		const scope = r.scope_type === "collection" ? { collectionKey: r.scope_key! } : {};
		const items = gatherItems(db, { format: "bibtex", includeNotes: !!opts.includeNotes, ...scope });
		const text = exportBetterFormat(db, r.format as BbtExportFormat, items, { ascii: opts.ascii, includeNotes: opts.includeNotes });
		const hash = Bun.hash(text).toString(36);
		checkExportTarget(r.path);
		const exists = existsSync(r.path);
		// a file Zinc never wrote (no recorded hash) is only replaced when it already looks like a bibliography export
		if (exists && r.hash === null && !looksLikeExport(r.path, r.format))
			throw new Error("refusing to overwrite an existing file that is not a bibliography export");
		if (hash !== r.hash || !exists || readFileSync(r.path, "utf8") !== text) writeFileAtomic(r.path, text);
		db.query("UPDATE bbt_autoexport SET status = 'done', error = NULL, last_export = ?, count = ?, hash = ? WHERE id = ?").run(
			nowIso(),
			items.length,
			hash,
			id,
		);
	} catch (e) {
		db.query("UPDATE bbt_autoexport SET status = 'error', error = ? WHERE id = ?").run(e instanceof Error ? e.message : String(e), id);
	}
	return toExport(db, getRow(db, id));
}

/** Same as runAutoExport, but the existing file is read asynchronously (the scheduler yields between exports). */
export async function runAutoExportAsync(db: Database, id: number): Promise<AutoExport> {
	const r = getRow(db, id);
	db.query("UPDATE bbt_autoexport SET status = 'running' WHERE id = ?").run(id);
	try {
		const opts = JSON.parse(r.options || "{}") as AutoExportOptions;
		const scope = r.scope_type === "collection" ? { collectionKey: r.scope_key! } : {};
		const items = gatherItems(db, { format: "bibtex", includeNotes: !!opts.includeNotes, ...scope });
		const text = exportBetterFormat(db, r.format as BbtExportFormat, items, { ascii: opts.ascii, includeNotes: opts.includeNotes });
		const hash = Bun.hash(text).toString(36);
		checkExportTarget(r.path);
		const file = Bun.file(r.path);
		const exists = await file.exists();
		if (exists && r.hash === null) {
			const head = await file
				.slice(0, 4096)
				.text()
				.catch(() => null);
			if (head === null || !headLooksLikeExport(head, r.format))
				throw new Error("refusing to overwrite an existing file that is not a bibliography export");
		}
		if (hash !== r.hash || !exists || (await file.text()) !== text) writeFileAtomic(r.path, text);
		db.query("UPDATE bbt_autoexport SET status = 'done', error = NULL, last_export = ?, count = ?, hash = ? WHERE id = ?").run(
			nowIso(),
			items.length,
			hash,
			id,
		);
	} catch (e) {
		db.query("UPDATE bbt_autoexport SET status = 'error', error = ? WHERE id = ?").run(e instanceof Error ? e.message : String(e), id);
	}
	return toExport(db, getRow(db, id));
}

export interface SchedulerOptions {
	/** how often to look for changes (ms) */
	pollMs?: number;
	/** run every export once at start */
	runAtStart?: boolean;
}

/** Start the scheduler for this database. Returns stop(). */
export function startAutoExport(db: Database, o: SchedulerOptions = {}): { stop(): void; tick(now?: number): Promise<void> } {
	let seen = readChanges(db);
	const ranAt = new Map<number, number>(); // export id -> change counter its last successful run rendered
	let queue: Promise<void> = Promise.resolve(); // batches run one after another, never overlapping
	const yieldLoop = () => new Promise<void>((r) => setTimeout(r, 0));
	const due = new Map<number, number>(); // export id -> time it should run
	const schedule = (now: number) => {
		const st = getSettings(db);
		for (const r of db.query("SELECT id, trigger FROM bbt_autoexport").all() as { id: number; trigger: string }[]) {
			due.set(r.id, now + (r.trigger === "idle" ? st.autoExportIdle : st.autoExportDelay) * 1000);
			db.query("UPDATE bbt_autoexport SET status = 'pending' WHERE id = ? AND status <> 'error'").run(r.id);
		}
	};
	const runDue = async (now: number) => {
		for (const [id, at] of [...due]) {
			if (at > now) continue;
			due.delete(id);
			const row = db.query("SELECT status FROM bbt_autoexport WHERE id = ?").get(id) as { status: string } | null;
			if (!row) {
				ranAt.delete(id);
				continue;
			}
			const counter = readChanges(db);
			if (ranAt.get(id) === counter && row.status !== "error") {
				// nothing changed since this export last ran: do not render it again
				db.query("UPDATE bbt_autoexport SET status = 'done' WHERE id = ? AND status = 'pending'").run(id);
				continue;
			}
			const out = await runAutoExportAsync(db, id);
			if (out.status === "done") ranAt.set(id, counter);
			else ranAt.delete(id);
			await yieldLoop(); // let requests and timers run between exports
		}
	};
	const tick = (now = Date.now()): Promise<void> => {
		const cur = readChanges(db);
		if (cur !== seen) {
			seen = cur;
			schedule(now);
		}
		const p = queue.then(() => runDue(now));
		queue = p.catch(() => {});
		return p;
	};
	if (o.runAtStart !== false) {
		for (const r of db.query("SELECT id FROM bbt_autoexport").all() as { id: number }[]) due.set(r.id, Date.now());
	}
	const timer = setInterval(() => {
		tick().catch((e) => console.error("[bbt] auto-export:", e));
	}, o.pollMs ?? 1000);
	(timer as { unref?: () => void }).unref?.();
	return { stop: () => clearInterval(timer), tick };
}

function readChanges(db: Database): number {
	return (db.query("SELECT value FROM bbt_state WHERE name = 'changes'").get() as { value: number } | null)?.value ?? 0;
}

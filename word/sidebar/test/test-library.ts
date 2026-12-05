// Builds the throwaway library files the Word and LibreOffice tests read, with the Rust app's own code.
// `zinc-test-library` (gpui-rs/crates/zn-bench/src/bin/test_library.rs) creates the file through Zinc's migrations and item
// code, so the layout always matches what the app writes and no test keeps its own copy of the schema or of the search index.
//
// Build it once (debug is enough):
//   cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-test-library
// It is found under $CARGO_TARGET_DIR or gpui-rs/target (the newer of debug and release), or at ZN_TEST_LIBRARY_EXE.
import { existsSync, statSync } from "node:fs";
import { join } from "node:path";

const ROOT = join(import.meta.dir, "..", "..", "..");

/** One Zotero item `data` object. `key` (8 letters or digits) is required; `parentItem`, `dateAdded` and `deleted` are honoured. */
export type LibraryItem = { key: string; itemType: string } & Record<string, unknown>;
export type LibrarySpec = {
	items: LibraryItem[];
	/** the value of meta `library_key` (citation item URIs are built from it) */
	libraryKey?: string;
	/** drop the full-text `search` table, as in a SQLite build without FTS5 */
	withoutFts?: boolean;
};

/** The path of the built `zinc-test-library`, or null when it has not been built. */
export function testLibraryExe(): string | null {
	const env = process.env.ZN_TEST_LIBRARY_EXE;
	if (env) return existsSync(env) ? env : null;
	const exe = process.platform === "win32" ? "zinc-test-library.exe" : "zinc-test-library";
	const targets = [process.env.CARGO_TARGET_DIR, join(ROOT, "gpui-rs", "target")].filter((d): d is string => !!d);
	const found = targets.flatMap((t) => ["release", "debug"].map((p) => join(t, p, exe))).filter((p) => existsSync(p));
	found.sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
	return found[0] ?? null;
}

/** Creates a new library file at `path` (it must not exist). Throws with the tool's message when it fails or is not built. */
export function buildTestLibrary(path: string, spec: LibrarySpec): void {
	const exe = testLibraryExe();
	if (!exe) {
		throw new Error(
			"zinc-test-library is not built: cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-test-library (or set ZN_TEST_LIBRARY_EXE)",
		);
	}
	const r = Bun.spawnSync([exe, path], { stdin: new TextEncoder().encode(JSON.stringify(spec)), stdout: "pipe", stderr: "pipe" });
	if (r.exitCode !== 0) throw new Error(`zinc-test-library failed (${r.exitCode}): ${r.stderr.toString() || r.stdout.toString()}`);
}

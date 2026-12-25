// Runs every real-Word test suite, each with its own private invisible Word, and prints one summary.
// One suite at a time by default: Word instances on one machine block each other, so suites run side by side took
// 3-10 times longer each (measured 2026-12-02, 16 cores) and the total did not drop. ZN_WORD_PARALLEL=<n> runs n at once.
//
//   cd word/sidebar && bun test/run-word-e2e.ts
//
// Before: build the harness (pwsh word/build.ps1 -Harness). Formatting needs a test Zinc (an empty in-memory library, never
// the user's): ZN_CITE_API=<url>, or the runner starts zinc-cite-api itself from $CARGO_TARGET_DIR (or gpui-rs/target)
// debug/ or release/ (build it: cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --features
// zn-cite-runtime/v8 --bin zinc-cite-api).
// Optional: ZN_TEST_DB=<a COPY of a library.sqlite> runs word-e2e and the MCP suite too (they skip without it).
// The other suites make their own small library with zinc-test-library (cargo build --offline --manifest-path
// gpui-rs/Cargo.toml -p zn-bench --bin zinc-test-library; found like zinc-cite-api, or at ZN_TEST_LIBRARY_EXE).
// ZN_WORD_ENGINES=citeproc-rs (the default; a list runs the identical-output test once per engine). The Word path is the
// same for both engines, and gpui-rs zn-cite-runtime tests/citeproc_parity.rs compares the engines without Word.
// ZN_WORD_LOG_DIR=<dir> keeps each suite's output there (default: a temp folder, printed at the end).
// The timing test is left out: timings need a quiet machine (run it on its own).
//
// Each harness closes only the Word it started (by PID). With the user's own Word open the runner stops, unless
// ZN_HARNESS_ALLOW_OTHER_WORD=1 says it may run next to it.
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HARNESS_EXE } from "./harness-host";
import { testLibraryExe } from "./test-library";

const SIDEBAR = join(import.meta.dir, "..");
const ROOT = join(SIDEBAR, "..", "..");

function wordRunning(): boolean {
	const r = Bun.spawnSync(["tasklist", "/FI", "IMAGENAME eq WINWORD.EXE", "/NH"]);
	return /WINWORD\.EXE/i.test(new TextDecoder().decode(r.stdout));
}

if (!existsSync(HARNESS_EXE)) {
	console.error(`No harness at ${HARNESS_EXE}. Build it: pwsh word/build.ps1 -Harness`);
	process.exit(2);
}
if (wordRunning() && process.env.ZN_HARNESS_ALLOW_OTHER_WORD !== "1") {
	console.error("Word is already running. Close it, or set ZN_HARNESS_ALLOW_OTHER_WORD=1 to run next to it (each test closes only its own Word).");
	process.exit(2);
}
// The suites that build their own library (track, coverage, same-as-Zotero) make it with zinc-test-library.
const libraryTool = testLibraryExe();
if (!libraryTool) {
	console.error("zinc-test-library is not built: cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-test-library (or set ZN_TEST_LIBRARY_EXE)");
	process.exit(2);
}

// ---------------------------------------------------------------- the test Zinc

let zinc: Bun.Subprocess | null = null;
let citeApi = process.env.ZN_CITE_API ?? "";
let citeApiToken = process.env.ZN_API_TOKEN ?? "";
if (!citeApi) {
	const targets = [process.env.CARGO_TARGET_DIR, join(ROOT, "gpui-rs", "target")].filter((d): d is string => !!d);
	// Debug first: this machine builds only debug locally (AGENTS.md); a release build is used if that is all there is.
	const exe = targets
		.flatMap((d) => ["debug", "release"].map((p) => join(d, p, "zinc-cite-api.exe")))
		.find((p) => existsSync(p));
	if (!exe) {
		console.error("Set ZN_CITE_API, or build zinc-cite-api (see the header of this file).");
		process.exit(2);
	}
	if (!citeApiToken && !process.env.ZN_API_TOKEN_FILE) {
		citeApiToken = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("hex");
	}
	const zincEnv: Record<string, string | undefined> = { ...process.env };
	if (citeApiToken) zincEnv.ZN_API_TOKEN = citeApiToken;
	const proc = Bun.spawn([exe, "--port", "0"], { env: zincEnv, stdout: "pipe", stderr: "inherit", stdin: "ignore" });
	zinc = proc;
	const reader = proc.stdout.getReader();
	let seen = "";
	const deadline = Date.now() + 60_000;
	while (!citeApi && Date.now() < deadline) {
		const { value, done } = await reader.read();
		if (done) break;
		seen += new TextDecoder().decode(value);
		citeApi = /listening on (http:\/\/\S+)/.exec(seen)?.[1] ?? "";
	}
	reader.releaseLock();
	if (!citeApi) {
		proc.kill();
		console.error("zinc-cite-api did not start:\n" + seen);
		process.exit(2);
	}
}

// ---------------------------------------------------------------- the suites

type Suite = { name: string; file: string; env?: Record<string, string>; needsDb?: boolean };
type SuiteResult = Suite & { code: number; pass: number; fail: number; skip: number; secs: number; log: string };
const engines = (process.env.ZN_WORD_ENGINES ?? "citeproc-rs").split(",").map((e) => e.trim()).filter(Boolean);
const allSuites: Suite[] = [
	{ name: "core flow", file: "test/word-e2e.test.ts", needsDb: true },
	{ name: "Track Changes and notes", file: "test/word-track.test.ts" },
	{ name: "tracked edits, ibid, tables", file: "test/word-e2e-coverage.test.ts" },
	{ name: "fast insert structure", file: "test/word-e2e-structure.test.ts" },
	{ name: "MCP agent", file: "test/mcp-e2e.test.ts", needsDb: true },
	...engines.map((e) => ({ name: `same as Zotero (${e})`, file: "test/word-e2e-identical.test.ts", env: { ZN_CITE_ENGINE: e } })),
];
// The suites that need a copy of a library are left out (not run, not failed) when there is none.
const skipped = process.env.ZN_TEST_DB ? [] : allSuites.filter((s) => s.needsDb);
const suites = allSuites.filter((s) => !skipped.includes(s));
if (skipped.length) console.warn(`ZN_TEST_DB is not set: skipping ${skipped.map((s) => s.name).join(" and ")} (they need a copy of a library).`);

const logDir = process.env.ZN_WORD_LOG_DIR || mkdtempSync(join(tmpdir(), "zn-word-e2e-"));
mkdirSync(logDir, { recursive: true });
const baseEnv: Record<string, string | undefined> = {
	...process.env,
	ZN_WORD_E2E: "1",
	ZN_MCP_E2E: "1",
	ZN_CITE_API: citeApi,
	...(citeApiToken ? { ZN_API_TOKEN: citeApiToken } : {}),
	ZN_TEST_LIBRARY_EXE: libraryTool,
	// the other suites' harness Words are running too: each harness still closes only the Word it started
	ZN_HARNESS_ALLOW_OTHER_WORD: "1",
};

const children: Bun.Subprocess[] = [];
// Ctrl+C: kill each suite with its process tree (bun -> harness); a harness's own Word goes with it (Job Object)
const stopAll = () => {
	for (const c of children) Bun.spawnSync(["taskkill", "/T", "/F", "/PID", String(c.pid)]);
	zinc?.kill();
};
process.on("SIGINT", () => {
	stopAll();
	process.exit(130);
});

const lanes = Math.max(1, Number(process.env.ZN_WORD_PARALLEL) || 1);
async function runSuite(s: Suite, i: number): Promise<SuiteResult> {
	{
		const log = join(logDir, `${String(i + 1).padStart(2, "0")}-${s.name.replace(/[^a-z0-9]+/gi, "-").toLowerCase()}.log`);
		const started = performance.now();
		const child = Bun.spawn(["bun", "test", s.file, "--timeout", "1800000"], {
			cwd: SIDEBAR,
			env: { ...baseEnv, ...s.env },
			stdout: "pipe",
			stderr: "pipe",
			stdin: "ignore",
		});
		children.push(child);
		const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
		const text = out + err;
		writeFileSync(log, text);
		const count = (w: string) => Number(new RegExp(`(\\d+) ${w}`).exec(text)?.[1] ?? 0);
		const secs = (performance.now() - started) / 1000;
		console.log(`${code === 0 ? "ok    " : "FAILED"} ${s.name} (${secs.toFixed(0)} s)`);
		return { ...s, code, pass: count("pass"), fail: count("fail"), skip: count("skip"), secs, log };
	}
}

const t0 = performance.now();
const results: SuiteResult[] = [];
let next = 0;
await Promise.all(
	Array.from({ length: Math.min(lanes, suites.length) }, async () => {
		while (next < suites.length) {
			const i = next++;
			results[i] = await runSuite(suites[i]!, i);
		}
	}),
);
zinc?.kill();

const total = (performance.now() - t0) / 1000;
const pad = (s: string, n: number) => s.padEnd(n);
console.log(`\n${pad("Suite", 32)}${pad("Result", 10)}${pad("Pass", 6)}${pad("Fail", 6)}${pad("Skip", 6)}Time`);
for (const r of results) {
	const ok = r.code === 0;
	console.log(`${pad(r.name, 32)}${pad(ok ? "ok" : "FAILED", 10)}${pad(String(r.pass), 6)}${pad(String(r.fail), 6)}${pad(String(r.skip), 6)}${r.secs.toFixed(0)} s`);
	if (!ok) {
		const lines = readFileSync(r.log, "utf8").split(/\r?\n/).filter((l) => l.startsWith("(fail)") || /^error:/.test(l));
		for (const l of lines.slice(0, 6)) console.log("    " + l);
	}
}
for (const s of skipped) console.log(`${pad(s.name, 32)}skipped   (set ZN_TEST_DB to a copy of a library)`);
console.log(`\nAll suites: ${total.toFixed(0)} s. Logs: ${logDir}`);
// A closed Word can take a few seconds to exit: wait for it before calling it left over.
for (let i = 0; i < 15 && wordRunning(); i++) Bun.sleepSync(1000);
if (wordRunning() && process.env.ZN_HARNESS_ALLOW_OTHER_WORD !== "1") console.warn("A WINWORD.EXE is still running after the tests.");
process.exit(results.every((r) => r.code === 0) ? 0 : 1);

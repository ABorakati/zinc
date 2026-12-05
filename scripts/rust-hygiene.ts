#!/usr/bin/env bun
/**
 * Zinc Rust hygiene CLI (adapted from agnogad/ohmyrust for Zinc's dual Rust workspaces).
 *
 * Subcommands:
 *   bun scripts/rust-hygiene.ts doctor [--json]
 *   bun scripts/rust-hygiene.ts audit  [--changed] [--strict] [--json] [paths...]
 *   bun scripts/rust-hygiene.ts clean  [--apply] [--json]
 *   bun scripts/rust-hygiene.ts gate   [--workspace gpui-rs|core|all] [--json]
 *
 * Exit codes:
 *   0 = clean / pass
 *   2 = blocking issue or gate failure
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dir, "..");
const WORKSPACES = [
	{
		id: "gpui-rs",
		dir: "gpui-rs",
		manifest: "gpui-rs/Cargo.toml",
		wasmPkg: "zn-gpui-web",
		extraTargetArgs: [] as string[],
	},
	{
		id: "core",
		dir: "core/native",
		manifest: "core/native/Cargo.toml",
		wasmPkg: "zn-core-wasm",
		extraTargetArgs: ["--target-dir", "core/native/target"],
	},
] as const;

export interface ToolProbe {
	installed: boolean;
	version: string | null;
}

export interface WrapperSource {
	source: string;
	value: string;
	committedInRepo: boolean;
}

export interface AuditFinding {
	rule: string;
	severity: "error" | "warn";
	file: string;
	line: number;
	message: string;
}

export interface AuditReport {
	status: "pass" | "warn" | "fail";
	exit_code: number;
	files_scanned: number;
	errors: number;
	warnings: number;
	findings: AuditFinding[];
}

export interface TargetDirStat {
	label: string;
	path: string;
	exists: boolean;
	size_mb: number;
	stale_release_build_dirs: string[];
	stale_release_build_mb: number;
}

function readTextSafe(filePath: string): string | null {
	try {
		return fs.readFileSync(filePath, "utf8");
	} catch {
		return null;
	}
}

function probeCommand(cmd: string, args: string[] = ["--version"]): ToolProbe {
	try {
		const res = Bun.spawnSync([cmd, ...args], {
			stdout: "pipe",
			stderr: "pipe",
			timeout: 5000,
		});
		if (res.exitCode !== 0) return { installed: false, version: null };
		const firstLine = res.stdout.toString("utf8").trim().split(/\r?\n/)[0] || "installed";
		return { installed: true, version: firstLine };
	} catch {
		return { installed: false, version: null };
	}
}

export function extractRustcWrappers(tomlText: string | null): string[] {
	if (!tomlText) return [];
	const wrappers: string[] = [];
	for (const line of tomlText.split(/\r?\n/)) {
		const stripped = line.replace(/#.*$/, "");
		const m = stripped.match(/^\s*rustc-wrapper\s*=\s*["']([^"']+)["']/);
		if (m?.[1]) wrappers.push(m[1]);
	}
	return wrappers;
}

function dirSizeBytes(dir: string): number {
	if (!fs.existsSync(dir)) return 0;
	let total = 0;
	const stack = [dir];
	while (stack.length > 0) {
		const current = stack.pop()!;
		let entries: fs.Dirent[];
		try {
			entries = fs.readdirSync(current, { withFileTypes: true });
		} catch {
			continue;
		}
		for (const entry of entries) {
			const full = path.join(current, entry.name);
			if (entry.isDirectory()) {
				stack.push(full);
			} else if (entry.isFile()) {
				try {
					total += fs.statSync(full).size;
				} catch {
					// ignore transient files
				}
			}
		}
	}
	return total;
}

function toMb(bytes: number): number {
	return Number((bytes / (1024 * 1024)).toFixed(1));
}

function inspectTargetDirs(root: string): TargetDirStat[] {
	const candidates: Array<{ label: string; path: string }> = [];
	const seen = new Set<string>();
	const add = (label: string, p: string) => {
		const resolved = path.resolve(p);
		const key = process.platform === "win32" ? resolved.toLowerCase() : resolved;
		if (seen.has(key)) return;
		seen.add(key);
		candidates.push({ label, path: resolved });
	};

	if (process.env.CARGO_TARGET_DIR) {
		add("env:CARGO_TARGET_DIR", process.env.CARGO_TARGET_DIR);
		add("cranelift:<CARGO_TARGET_DIR>-clif", `${process.env.CARGO_TARGET_DIR.replace(/[\\/]+$/, "")}-clif`);
	}
	if (process.env.ZN_CRANELIFT_TARGET_DIR) {
		add("env:ZN_CRANELIFT_TARGET_DIR", process.env.ZN_CRANELIFT_TARGET_DIR);
	}
	add("gpui-rs/target", path.join(root, "gpui-rs", "target"));
	add("gpui-rs/target-clif", path.join(root, "gpui-rs", "target-clif"));
	add("core/native/target", path.join(root, "core", "native", "target"));

	return candidates.map(({ label, path: dir }) => {
		const exists = fs.existsSync(dir);
		const sizeBytes = exists ? dirSizeBytes(dir) : 0;
		const staleDirs: string[] = [];
		let staleBytes = 0;
		const releaseBuild = path.join(dir, "release", "build");
		if (exists && fs.existsSync(releaseBuild)) {
			try {
				for (const entry of fs.readdirSync(releaseBuild, { withFileTypes: true })) {
					if (entry.isDirectory() && entry.name.startsWith("zn-")) {
						const full = path.join(releaseBuild, entry.name);
						staleDirs.push(full);
						staleBytes += dirSizeBytes(full);
					}
				}
			} catch {
				// ignore permission errors
			}
		}
		return {
			label,
			path: dir,
			exists,
			size_mb: toMb(sizeBytes),
			stale_release_build_dirs: staleDirs,
			stale_release_build_mb: toMb(staleBytes),
		};
	});
}

export function runDoctor(root: string = REPO_ROOT) {
	const core = {
		rustc: probeCommand("rustc"),
		cargo: probeCommand("cargo"),
		rustfmt: probeCommand("rustfmt"),
		clippy: probeCommand("cargo", ["clippy", "--version"]),
	};

	const wasmTargetInstalled = (() => {
		try {
			const res = Bun.spawnSync(["rustup", "target", "list", "--installed"], {
				stdout: "pipe",
				stderr: "pipe",
				timeout: 5000,
			});
			return res.exitCode === 0 && res.stdout.toString("utf8").includes("wasm32-unknown-unknown");
		} catch {
			return false;
		}
	})();

	const tooling = {
		build_and_cache: {
			kache: probeCommand("kache"),
			cargo_gc: probeCommand("cargo", ["gc", "--version"]),
			cargo_steward: probeCommand("cargo", ["steward", "--version"]),
			cargo_hakari: probeCommand("cargo", ["hakari", "--version"]),
			sccache: probeCommand("sccache"),
		},
		fast_iteration: {
			cargo_nextest: probeCommand("cargo", ["nextest", "--version"]),
			bacon: probeCommand("bacon"),
		},
		quality_and_security: {
			cargo_deny: probeCommand("cargo", ["deny", "--version"]),
			cargo_audit: probeCommand("cargo", ["audit", "--version"]),
			cargo_machete: probeCommand("cargo", ["machete", "--version"]),
			cargo_llvm_cov: probeCommand("cargo", ["llvm-cov", "--version"]),
			cargo_mutants: probeCommand("cargo", ["mutants", "--version"]),
		},
	};

	const wrapperSources: WrapperSource[] = [];
	if (process.env.RUSTC_WRAPPER) {
		wrapperSources.push({
			source: "env:RUSTC_WRAPPER",
			value: process.env.RUSTC_WRAPPER,
			committedInRepo: false,
		});
	}
	const repoConfigs = [
		".cargo/config.toml",
		"gpui-rs/.cargo/config.toml",
		"core/native/.cargo/config.toml",
	];
	for (const rel of repoConfigs) {
		const txt = readTextSafe(path.join(root, rel));
		for (const w of extractRustcWrappers(txt)) {
			wrapperSources.push({ source: `repo:${rel}`, value: w, committedInRepo: true });
		}
	}
	const homeConfig = readTextSafe(path.join(os.homedir(), ".cargo", "config.toml"));
	for (const w of extractRustcWrappers(homeConfig)) {
		wrapperSources.push({ source: "home:~/.cargo/config.toml", value: w, committedInRepo: false });
	}

	const uniqueWrappers = [...new Set(wrapperSources.map((w) => path.basename(w.value).toLowerCase()))];
	const wrapperConflict = uniqueWrappers.length > 1;
	const committedWrappers = wrapperSources.filter((w) => w.committedInRepo);

	const workspaceHealth = WORKSPACES.map((ws) => {
		const manifestTxt = readTextSafe(path.join(root, ws.manifest)) ?? "";
		return {
			id: ws.id,
			has_clippy_toml: fs.existsSync(path.join(root, ws.dir, "clippy.toml")),
			has_workspace_lints: /\[workspace\.lints\b/m.test(manifestTxt),
		};
	});
	const hasDenyToml = fs.existsSync(path.join(root, "deny.toml"));
	const targetDirs = inspectTargetDirs(root);

	const blocking: string[] = [];
	const recommendations: string[] = [];

	if (!core.rustc.installed || !core.cargo.installed) {
		blocking.push("Missing core Rust toolchain (rustc/cargo).");
	}
	if (wrapperConflict) {
		blocking.push(
			`Multiple RUSTC_WRAPPER binaries configured (${wrapperSources
				.map((w) => `${w.source}=${w.value}`)
				.join(", ")}). Keep only one.`,
		);
	}
	for (const cw of committedWrappers) {
		blocking.push(
			`Repo config ${cw.source} sets rustc-wrapper="${cw.value}". Keep rustc-wrapper machine-local (~/.cargo/config.toml) so CI does not break.`,
		);
	}
	if (!wasmTargetInstalled) {
		recommendations.push("Install wasm32-unknown-unknown target: rustup target add wasm32-unknown-unknown");
	}
	if (!tooling.fast_iteration.cargo_nextest.installed) {
		recommendations.push("Install cargo-nextest for parallel local test runs (https://get.nexte.st).");
	}
	if (tooling.build_and_cache.kache.installed && !tooling.build_and_cache.cargo_gc.installed) {
		recommendations.push(
			"Consider cargo-gc (compatible with kache) to keep Cargo target dirs bounded across long agent loops.",
		);
	}
	if (hasDenyToml && !tooling.quality_and_security.cargo_deny.installed) {
		recommendations.push("Install cargo-deny to enforce deny.toml license and advisory checks.");
	}
	for (const t of targetDirs) {
		if (t.exists && t.size_mb > 20_480) {
			recommendations.push(
				`Target dir ${t.label} (${t.path}) is ${(t.size_mb / 1024).toFixed(1)} GB — run \`bun run rust:clean\` to inspect reclaimable artifacts.`,
			);
		}
	}

	return {
		status: blocking.length > 0 ? "issues" : "ok",
		exit_code: blocking.length > 0 ? 2 : 0,
		core,
		wasm32_target_installed: wasmTargetInstalled,
		tooling,
		rustc_wrappers: wrapperSources,
		rustc_wrapper_conflict: wrapperConflict,
		workspaces: workspaceHealth,
		has_deny_toml: hasDenyToml,
		target_dirs: targetDirs,
		blocking,
		recommendations,
	};
}

function isTestOrBenchFile(relPath: string): boolean {
	const norm = relPath.replace(/\\/g, "/");
	return (
		norm.includes("/tests/") ||
		norm.startsWith("tests/") ||
		norm.includes("/benches/") ||
		norm.includes("/examples/") ||
		norm.includes("/zn-ui-tests/") ||
		norm.includes("/zn-bench/") ||
		norm.endsWith("_test.rs") ||
		norm.endsWith("_tests.rs")
	);
}

interface LineScanState {
	inBlockComment: number;
	inRawStringHashes: number | null;
	inString: boolean;
}

/**
 * Strips comments and string/raw-string contents from one Rust source line while keeping
 * delimiters and multi-line state intact so brace counting and regex checks stay accurate.
 */
export function stripRustLine(line: string, state: LineScanState): string {
	let out = "";
	let i = 0;
	const n = line.length;

	while (i < n) {
		const ch = line[i]!;
		const next = line[i + 1];

		if (state.inBlockComment > 0) {
			if (ch === "/" && next === "*") {
				state.inBlockComment += 1;
				i += 2;
			} else if (ch === "*" && next === "/") {
				state.inBlockComment -= 1;
				i += 2;
			} else {
				i += 1;
			}
			continue;
		}

		if (state.inRawStringHashes !== null) {
			if (ch === '"') {
				let h = 0;
				while (h < state.inRawStringHashes && line[i + 1 + h] === "#") h += 1;
				if (h === state.inRawStringHashes) {
					state.inRawStringHashes = null;
					out += '"';
					i += 1 + h;
					continue;
				}
			}
			i += 1;
			continue;
		}

		if (state.inString) {
			if (ch === "\\") {
				i += 2;
				continue;
			}
			if (ch === '"') {
				state.inString = false;
				out += '"';
			}
			i += 1;
			continue;
		}

		if (ch === "/" && next === "/") {
			break;
		}
		if (ch === "/" && next === "*") {
			state.inBlockComment += 1;
			i += 2;
			continue;
		}

		// Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
		if ((ch === "r" || ((ch === "b" || ch === "c") && next === "r")) && (i === 0 || !/[A-Za-z0-9_]/.test(line[i - 1]!))) {
			const start = ch === "r" ? i : i + 1;
			let j = start + 1;
			while (j < n && line[j] === "#") j += 1;
			if (j < n && line[j] === '"') {
				state.inRawStringHashes = j - (start + 1);
				out += '"';
				i = j + 1;
				continue;
			}
		}

		// Char literal (e.g. '{', '}', '"') — skip so braces inside char literals don't skew depth.
		if (ch === "'") {
			if (next === "\\" && line[i + 2] && line[i + 3] === "'") {
				out += "' '";
				i += 4;
				continue;
			}
			if (next && next !== "'" && line[i + 2] === "'") {
				out += "' '";
				i += 3;
				continue;
			}
		}

		if (ch === '"') {
			state.inString = true;
			out += '"';
			i += 1;
			continue;
		}

		out += ch;
		i += 1;
	}

	return out;
}

export function auditRustSource(content: string, relPath: string): AuditFinding[] {
	const norm = relPath.replace(/\\/g, "/");
	const lines = content.split(/\r?\n/);
	const findings: AuditFinding[] = [];
	const fileIsTest = isTestOrBenchFile(norm);
	const hasAsyncFn = /\basync\s+fn\b/.test(content);

	const scanState: LineScanState = {
		inBlockComment: 0,
		inRawStringHashes: null,
		inString: false,
	};

	let cfgTestPending = false;
	let cfgTestActive = false;
	let cfgTestDepth = 0;

	for (let i = 0; i < lines.length; i += 1) {
		const rawLine = lines[i]!;
		const trimmed = rawLine.trim();
		const lineNum = i + 1;

		// Zinc invariant: never open or touch data/library.sqlite in tests or benches.
		if (
			(fileIsTest || cfgTestActive) &&
			!trimmed.startsWith("//") &&
			/(?:open_library|open_existing|Connection::open|File::open|fs::(?:read|write|remove_file|copy|rename))\s*\([^)]*data[\\/]library\.sqlite/.test(
				rawLine,
			)
		) {
			findings.push({
				rule: "DATA_LIBRARY_SQLITE",
				severity: "error",
				file: norm,
				line: lineNum,
				message: "Never open or modify data/library.sqlite in tests or benchmarks; use :memory: or a temp dir.",
			});
		}

		const code = stripRustLine(rawLine, scanState);
		const codeTrimmed = code.trim();
		if (!codeTrimmed) continue;

		if (/^#\[cfg\([^)]*\btest\b[^)]*\)\]/.test(codeTrimmed)) {
			cfgTestPending = true;
		}

		const inTest = fileIsTest || cfgTestActive || cfgTestPending;

		if (cfgTestPending || cfgTestActive) {
			let sawBrace = false;
			for (const ch of code) {
				if (ch === "{") {
					cfgTestDepth += 1;
					cfgTestActive = true;
					cfgTestPending = false;
					sawBrace = true;
				} else if (ch === "}") {
					cfgTestDepth -= 1;
				}
			}
			if (cfgTestPending && !sawBrace && codeTrimmed.endsWith(";")) {
				cfgTestPending = false;
			}
			if (cfgTestActive && cfgTestDepth <= 0) {
				cfgTestActive = false;
				cfgTestDepth = 0;
			}
		}

		// Every `unsafe {` block (even in tests, matching clippy::undocumented_unsafe_blocks) needs // SAFETY:.
		if (/\bunsafe\s*\{/.test(code)) {
			let hasSafety = rawLine.includes("SAFETY:");
			for (let back = 1; back <= 4 && !hasSafety && i - back >= 0; back += 1) {
				const prev = lines[i - back]!.trim();
				if (prev.includes("SAFETY:")) hasSafety = true;
				else if (!prev.startsWith("//") && prev !== "" && !prev.startsWith("#[")) break;
			}
			if (!hasSafety) {
				findings.push({
					rule: "UNDOCUMENTED_UNSAFE",
					severity: "error",
					file: norm,
					line: lineNum,
					message: "unsafe block missing preceding `// SAFETY:` comment (enforced by clippy::undocumented_unsafe_blocks).",
				});
			}
		}

		if (/^#\[allow\([^)]+\)\]/.test(codeTrimmed) && !codeTrimmed.includes("reason =")) {
			findings.push({
				rule: "ALLOW_WITHOUT_REASON",
				severity: "warn",
				file: norm,
				line: lineNum,
				message: 'Add `reason = "..."` to #[allow(...)] (or prefer #[expect(..., reason = "...")]).',
			});
		}

		if (!inTest && /\b(dbg!|todo!)\s*\(/.test(code)) {
			findings.push({
				rule: "DBG_OR_TODO",
				severity: "error",
				file: norm,
				line: lineNum,
				message: "Remove dbg!()/todo!() from production code.",
			});
		}

		if (!inTest && /\.(unwrap|expect)\s*\(/.test(code)) {
			findings.push({
				rule: "PROD_UNWRAP",
				severity: "warn",
				file: norm,
				line: lineNum,
				message: "Avoid .unwrap()/.expect() in production code; propagate with ? or handle explicitly.",
			});
		}

		if (!inTest && /\b(panic!|unimplemented!|unreachable!)\s*\(/.test(code)) {
			findings.push({
				rule: "PROD_PANIC_MACRO",
				severity: "warn",
				file: norm,
				line: lineNum,
				message: "Avoid panic!()/unimplemented!()/unreachable!() in production code; return a Result.",
			});
		}

		if (!inTest && /^\s*let\s+_\s*=.*\b(send|write|write_all|flush|remove_file|create_dir_all)\s*\(/.test(code)) {
			findings.push({
				rule: "SILENT_ERROR_DROP",
				severity: "warn",
				file: norm,
				line: lineNum,
				message: "Silent `let _ = ...` drops Result from fallible I/O or channel call; handle or log explicitly.",
			});
		}

		if (/\bpub\s+(?:async\s+)?fn\b/.test(code) && /Box<\s*dyn\s+(?:std::error::)?Error\b/.test(code)) {
			findings.push({
				rule: "BOX_DYN_ERROR_API",
				severity: "warn",
				file: norm,
				line: lineNum,
				message: "Prefer a structured thiserror enum or anyhow::Error over Box<dyn Error> in public APIs.",
			});
		}

		if (!inTest && hasAsyncFn && /\b(std::thread::sleep|std::fs::)\b/.test(code)) {
			findings.push({
				rule: "BLOCKING_IN_ASYNC_FILE",
				severity: "warn",
				file: norm,
				line: lineNum,
				message: "Blocking std::fs/std::thread::sleep in a file with async fn; verify it does not run on an async executor.",
			});
		}
	}

	return findings;
}

export function auditCargoTomlContent(content: string, relPath: string, hasLib: boolean): AuditFinding[] {
	const norm = relPath.replace(/\\/g, "/");
	const findings: AuditFinding[] = [];
	const lines = content.split(/\r?\n/);

	for (let i = 0; i < lines.length; i += 1) {
		const line = lines[i]!;
		if (line.trim().startsWith("#")) continue;
		if (hasLib && /\btokio\s*=\s*\{[^}]*features\s*=\s*\[[^\]]*"full"[^\]]*\]/.test(line)) {
			findings.push({
				rule: "TOKIO_FULL_IN_LIB",
				severity: "warn",
				file: norm,
				line: i + 1,
				message: 'Library crate enables tokio features=["full"]; enable only required features.',
			});
		}
	}
	return findings;
}

export function auditCargoConfigContent(content: string, relPath: string): AuditFinding[] {
	const norm = relPath.replace(/\\/g, "/");
	const findings: AuditFinding[] = [];
	const lines = content.split(/\r?\n/);
	for (let i = 0; i < lines.length; i += 1) {
		const stripped = lines[i]!.replace(/#.*$/, "");
		if (/^\s*rustc-wrapper\s*=/.test(stripped)) {
			findings.push({
				rule: "COMMITTED_RUSTC_WRAPPER",
				severity: "error",
				file: norm,
				line: i + 1,
				message: "Never commit rustc-wrapper (e.g. kache) in repo .cargo/config.toml; keep it in ~/.cargo/config.toml.",
			});
		}
	}
	return findings;
}

function collectFiles(dir: string, predicate: (name: string) => boolean, results: string[] = []): string[] {
	if (!fs.existsSync(dir)) return results;
	for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
		if (["target", "target-clif", "target-cranelift", ".git", "node_modules", "third_party"].includes(entry.name)) continue;
		const full = path.join(dir, entry.name);
		if (entry.isDirectory()) {
			collectFiles(full, predicate, results);
		} else if (predicate(entry.name)) {
			results.push(full);
		}
	}
	return results;
}

function listChangedFiles(root: string): string[] {
	const res = Bun.spawnSync(["git", "status", "--porcelain"], {
		cwd: root,
		stdout: "pipe",
		stderr: "pipe",
	});
	if (res.exitCode !== 0) return [];
	const out: string[] = [];
	for (const line of res.stdout.toString("utf8").split(/\r?\n/)) {
		if (line.length < 4) continue;
		const status = line.slice(0, 2);
		if (status.includes("D")) continue;
		let rel = line.slice(3).trim();
		const arrow = rel.indexOf(" -> ");
		if (arrow !== -1) rel = rel.slice(arrow + 4);
		rel = rel.replace(/^"|"$/g, "");
		const full = path.join(root, rel);
		if (fs.existsSync(full) && fs.statSync(full).isFile()) {
			out.push(full);
		}
	}
	return out;
}

export function runAudit(opts: { root?: string; changed?: boolean; strict?: boolean; paths?: string[] } = {}): AuditReport {
	const root = path.resolve(opts.root ?? REPO_ROOT);
	let targets: string[] = [];

	if (opts.paths && opts.paths.length > 0) {
		for (const p of opts.paths) {
			const full = path.resolve(root, p);
			if (!fs.existsSync(full)) continue;
			if (fs.statSync(full).isDirectory()) {
				collectFiles(full, (n) => n.endsWith(".rs") || n === "Cargo.toml" || n === "config.toml", targets);
			} else {
				targets.push(full);
			}
		}
	} else if (opts.changed) {
		targets = listChangedFiles(root).filter((f) => {
			const rel = path.relative(root, f).replace(/\\/g, "/");
			if (rel.includes("/third_party/")) return false;
			return (
				rel.endsWith(".rs") ||
				path.basename(rel) === "Cargo.toml" ||
				rel.endsWith(".cargo/config.toml")
			);
		});
	} else {
		for (const sub of ["gpui-rs/crates", "core/native/crates"]) {
			collectFiles(path.join(root, sub), (n) => n.endsWith(".rs") || n === "Cargo.toml", targets);
		}
		for (const cfg of [".cargo/config.toml", "gpui-rs/.cargo/config.toml", "core/native/.cargo/config.toml"]) {
			const full = path.join(root, cfg);
			if (fs.existsSync(full)) targets.push(full);
		}
	}

	const findings: AuditFinding[] = [];
	for (const file of targets) {
		const rel = path.relative(root, file).replace(/\\/g, "/");
		const content = readTextSafe(file);
		if (content === null) continue;
		if (file.endsWith(".rs")) {
			findings.push(...auditRustSource(content, rel));
		} else if (path.basename(file) === "Cargo.toml") {
			const hasLib = /\[lib\]/m.test(content) || fs.existsSync(path.join(path.dirname(file), "src", "lib.rs"));
			findings.push(...auditCargoTomlContent(content, rel, hasLib));
		} else if (rel.endsWith(".cargo/config.toml")) {
			findings.push(...auditCargoConfigContent(content, rel));
		}
	}

	const errors = findings.filter((f) => f.severity === "error").length;
	const warnings = findings.filter((f) => f.severity === "warn").length;
	const failed = errors > 0 || (Boolean(opts.strict) && warnings > 0);

	return {
		status: failed ? "fail" : warnings > 0 ? "warn" : "pass",
		exit_code: failed ? 2 : 0,
		files_scanned: targets.length,
		errors,
		warnings,
		findings,
	};
}

export function runClean(opts: { root?: string; apply?: boolean } = {}) {
	const root = path.resolve(opts.root ?? REPO_ROOT);
	const apply = Boolean(opts.apply);
	const before = inspectTargetDirs(root);

	const hasSteward = probeCommand("cargo", ["steward", "--version"]).installed;
	const hasGc = probeCommand("cargo", ["gc", "--version"]).installed;
	const actions: Array<{ action: string; exit_code: number; output: string }> = [];

	if (hasSteward) {
		const args = apply ? ["steward", "gc", "--apply"] : ["steward", "gc"];
		const res = Bun.spawnSync(["cargo", ...args], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 60_000 });
		actions.push({
			action: `cargo ${args.join(" ")}`,
			exit_code: res.exitCode ?? 1,
			output: (res.stdout.toString("utf8") + res.stderr.toString("utf8")).trim().slice(0, 1200),
		});
	} else if (hasGc) {
		const args = apply ? ["gc", "--unused"] : ["gc", "--unused", "--dry-run"];
		const res = Bun.spawnSync(["cargo", ...args], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 60_000 });
		actions.push({
			action: `cargo ${args.join(" ")}`,
			exit_code: res.exitCode ?? 1,
			output: (res.stdout.toString("utf8") + res.stderr.toString("utf8")).trim().slice(0, 1200),
		});
	}

	const removedDirs: string[] = [];
	if (apply) {
		for (const stat of before) {
			for (const stale of stat.stale_release_build_dirs) {
				try {
					fs.rmSync(stale, { recursive: true, force: true });
					removedDirs.push(stale);
				} catch {
					// ignore locked build dirs
				}
			}
		}
	}

	const after = apply ? inspectTargetDirs(root) : before;
	const totalBeforeMb = Number(before.reduce((acc, d) => acc + d.size_mb, 0).toFixed(1));
	const totalAfterMb = Number(after.reduce((acc, d) => acc + d.size_mb, 0).toFixed(1));
	const staleTotalMb = Number(before.reduce((acc, d) => acc + d.stale_release_build_mb, 0).toFixed(1));

	return {
		status: !hasSteward && !hasGc && totalBeforeMb > 20_480 ? "degraded" : "ok",
		exit_code: 0,
		applied: apply,
		strategy: hasSteward ? "cargo-steward" : hasGc ? "cargo-gc" : "release-build-zn-prune",
		total_mb_before: totalBeforeMb,
		total_mb_after: totalAfterMb,
		reclaimable_release_build_mb: staleTotalMb,
		removed_dirs: removedDirs,
		target_dirs: after,
		actions,
		recommendation:
			!hasSteward && !hasGc
				? "Install cargo-gc (compatible with kache) for automatic target compaction, or pass --apply to prune old release/build/zn-* folders."
				: null,
	};
}

function runShellGate(name: string, cmd: string[], cwd: string) {
	const start = Date.now();
	const res = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
	const duration_ms = Date.now() - start;
	const ok = res.exitCode === 0;
	const out = ok ? "" : (res.stderr.toString("utf8") || res.stdout.toString("utf8")).trim().slice(-1500);
	return {
		name,
		command: cmd.join(" "),
		status: ok ? ("pass" as const) : ("fail" as const),
		exit_code: res.exitCode ?? 1,
		duration_ms,
		output: out,
	};
}

export function runGate(opts: { root?: string; workspace?: "gpui-rs" | "core" | "all" } = {}) {
	const root = path.resolve(opts.root ?? REPO_ROOT);
	const wsFilter = opts.workspace ?? "all";
	const selected = WORKSPACES.filter((w) => wsFilter === "all" || w.id === wsFilter);

	const gates: Array<Record<string, unknown>> = [];

	const doc = runDoctor(root);
	gates.push({
		name: "doctor",
		status: doc.blocking.length > 0 ? "fail" : "pass",
		blocking: doc.blocking,
	});

	const audit = runAudit({ root, changed: true });
	gates.push({
		name: "audit_changed",
		status: audit.errors > 0 ? "fail" : "pass",
		files_scanned: audit.files_scanned,
		errors: audit.errors,
		warnings: audit.warnings,
		...(audit.errors > 0
			? {
					output: audit.findings
						.filter((f) => f.severity === "error")
						.slice(0, 10)
						.map((f) => `${f.file}:${f.line} [${f.rule}] ${f.message}`)
						.join("\n"),
				}
			: {}),
	});

	const hasNextest = probeCommand("cargo", ["nextest", "--version"]).installed;
	const hasDeny = probeCommand("cargo", ["deny", "--version"]).installed;
	const hasMachete = probeCommand("cargo", ["machete", "--version"]).installed;

	for (const ws of selected) {
		gates.push(
			runShellGate(
				`clippy:${ws.id}`,
				["cargo", "clippy", "--offline", "--manifest-path", ws.manifest, "--workspace", "--lib", ...ws.extraTargetArgs],
				root,
			),
		);

		if (hasNextest) {
			gates.push(
				runShellGate(
					`nextest:${ws.id}`,
					["cargo", "nextest", "run", "--offline", "--manifest-path", ws.manifest, "--workspace", ...ws.extraTargetArgs],
					root,
				),
			);
			gates.push(
				runShellGate(
					`doctest:${ws.id}`,
					["cargo", "test", "--offline", "--manifest-path", ws.manifest, "--workspace", "--doc", ...ws.extraTargetArgs],
					root,
				),
			);
		} else {
			gates.push(
				runShellGate(
					`test:${ws.id}`,
					["cargo", "test", "--offline", "--manifest-path", ws.manifest, "--workspace", ...ws.extraTargetArgs],
					root,
				),
			);
		}

		gates.push(
			runShellGate(
				`wasm32:${ws.id}`,
				[
					"cargo",
					"check",
					"--offline",
					"--manifest-path",
					ws.manifest,
					"-p",
					ws.wasmPkg,
					"--target",
					"wasm32-unknown-unknown",
					...ws.extraTargetArgs,
				],
				root,
			),
		);

		if (fs.existsSync(path.join(root, "deny.toml"))) {
			if (hasDeny) {
				gates.push(
					runShellGate(
						`deny:${ws.id}`,
						["cargo", "deny", "--manifest-path", ws.manifest, "check"],
						root,
					),
				);
			} else {
				gates.push({ name: `deny:${ws.id}`, status: "degraded", reason: "cargo-deny not installed" });
			}
		}

		if (hasMachete) {
			gates.push(runShellGate(`machete:${ws.id}`, ["cargo", "machete", ws.dir], root));
		} else {
			gates.push({ name: `machete:${ws.id}`, status: "degraded", reason: "cargo-machete not installed" });
		}
	}

	const failed = gates.some((g) => g.status === "fail");
	return {
		status: failed ? "fail" : "pass",
		exit_code: failed ? 2 : 0,
		workspace: wsFilter,
		gates,
	};
}

function formatDoctor(r: ReturnType<typeof runDoctor>): string {
	const lines = [
		`zinc rust doctor — ${r.status.toUpperCase()}`,
		"",
		"Core toolchain:",
		`  - rustc:   ${r.core.rustc.version ?? "MISSING"}`,
		`  - cargo:   ${r.core.cargo.version ?? "MISSING"}`,
		`  - rustfmt: ${r.core.rustfmt.version ?? "MISSING"}`,
		`  - clippy:  ${r.core.clippy.version ?? "MISSING"}`,
		`  - wasm32:  ${r.wasm32_target_installed ? "installed" : "MISSING"}`,
		"",
		"Optional tooling:",
		...Object.entries(r.tooling).map(
			([group, tools]) =>
				`  - ${group}: ${Object.entries(tools)
					.map(([k, v]) => `${k}=${v.installed ? "yes" : "no"}`)
					.join(", ")}`,
		),
		"",
		"RUSTC_WRAPPER sources:",
		...(r.rustc_wrappers.length
			? r.rustc_wrappers.map((w) => `  - ${w.source} = ${w.value}${w.committedInRepo ? " [IN REPO!]" : ""}`)
			: ["  - (none)"]),
		"",
		"Workspaces:",
		...r.workspaces.map(
			(w) => `  - ${w.id}: clippy.toml=${w.has_clippy_toml ? "yes" : "no"}, [workspace.lints]=${w.has_workspace_lints ? "yes" : "no"}`,
		),
		`  - root deny.toml: ${r.has_deny_toml ? "yes" : "no"}`,
		"",
		"Target directories:",
		...r.target_dirs.map(
			(t) =>
				`  - ${t.label} (${t.path}): ${t.exists ? `${t.size_mb} MB` : "absent"}${
					t.stale_release_build_dirs.length
						? ` (${t.stale_release_build_dirs.length} release/build/zn-* dirs, ${t.stale_release_build_mb} MB)`
						: ""
				}`,
		),
	];
	if (r.blocking.length) {
		lines.push("", "BLOCKING:");
		for (const b of r.blocking) lines.push(`  ! ${b}`);
	}
	if (r.recommendations.length) {
		lines.push("", "Recommendations:");
		for (const rec of r.recommendations) lines.push(`  * ${rec}`);
	}
	return lines.join("\n");
}

function printUsage() {
	console.log(`Usage: bun scripts/rust-hygiene.ts <command> [options]

Commands:
  doctor [--json]                               Check Rust toolchain, RUSTC_WRAPPER conflicts, workspace lints, target sizes
  audit  [--changed] [--strict] [--json] [path] Fast static scan for Rust & Zinc invariants
  clean  [--apply] [--json]                     Inspect target dir sizes and compact or prune stale release/build/zn-* dirs
  gate   [--workspace gpui-rs|core|all] [--json] Run deterministic Rust verification gates`);
}

if (import.meta.main) {
	const args = process.argv.slice(2);
	const cmd = args[0];
	const rest = args.slice(1);
	const json = rest.includes("--json");

	if (!cmd || cmd === "-h" || cmd === "--help") {
		printUsage();
		process.exit(0);
	}

	if (cmd === "doctor") {
		const report = runDoctor(REPO_ROOT);
		console.log(json ? JSON.stringify(report, null, 2) : formatDoctor(report));
		process.exit(report.exit_code);
	}

	if (cmd === "audit") {
		const changed = rest.includes("--changed");
		const strict = rest.includes("--strict");
		const paths = rest.filter((a) => !a.startsWith("-"));
		const report = runAudit({ root: REPO_ROOT, changed, strict, paths });
		if (json) {
			console.log(JSON.stringify(report, null, 2));
		} else {
			console.log(
				`zinc rust audit — ${report.status.toUpperCase()} (${report.files_scanned} files, ${report.errors} errors, ${report.warnings} warnings)`,
			);
			for (const f of report.findings) {
				console.log(`  [${f.severity.toUpperCase()}] ${f.file}:${f.line} (${f.rule}) ${f.message}`);
			}
		}
		process.exit(report.exit_code);
	}

	if (cmd === "clean") {
		const apply = rest.includes("--apply");
		const report = runClean({ root: REPO_ROOT, apply });
		if (json) {
			console.log(JSON.stringify(report, null, 2));
		} else {
			console.log(
				`zinc rust clean — ${report.total_mb_before} MB -> ${report.total_mb_after} MB (strategy: ${report.strategy}, applied: ${report.applied})`,
			);
			for (const t of report.target_dirs) {
				console.log(
					`  - ${t.label}: ${t.exists ? `${t.size_mb} MB` : "absent"}${
						t.stale_release_build_dirs.length
							? ` (${t.stale_release_build_dirs.length} stale release/build/zn-* = ${t.stale_release_build_mb} MB)`
							: ""
					}`,
				);
			}
			if (report.removed_dirs.length) {
				console.log(`  Removed ${report.removed_dirs.length} stale release/build/zn-* dirs.`);
			}
			if (report.recommendation) console.log(`  * ${report.recommendation}`);
		}
		process.exit(report.exit_code);
	}

	if (cmd === "gate") {
		let workspace: "gpui-rs" | "core" | "all" = "all";
		const wsIdx = rest.indexOf("--workspace");
		if (wsIdx !== -1 && rest[wsIdx + 1]) {
			const v = rest[wsIdx + 1];
			if (v === "gpui-rs" || v === "core" || v === "all") workspace = v;
		}
		const report = runGate({ root: REPO_ROOT, workspace });
		if (json) {
			console.log(JSON.stringify(report, null, 2));
		} else {
			console.log(`zinc rust gate (${report.workspace}) — ${report.status.toUpperCase()}`);
			for (const g of report.gates) {
				const extra = g.reason
					? ` (${g.reason})`
					: typeof g.duration_ms === "number"
						? ` (${g.duration_ms}ms)`
						: "";
				console.log(`  - ${g.name}: ${String(g.status).toUpperCase()}${extra}`);
				if (g.output) console.log(String(g.output));
			}
		}
		process.exit(report.exit_code);
	}

	console.error(`Unknown command: ${cmd}`);
	printUsage();
	process.exit(2);
}

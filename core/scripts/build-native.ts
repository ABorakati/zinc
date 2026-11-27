#!/usr/bin/env bun
// Build the Rust workspace under core/native/ (zn-core-napi -> zn_core.node, optional --wasm and --host).
import { chmodSync, cpSync, existsSync, mkdirSync, readdirSync, renameSync, rmSync, statSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";

const coreDir = resolve(import.meta.dir, "..");
const nativeDir = join(coreDir, "native");
const isWin = process.platform === "win32";
const EXE = isWin ? ".exe" : "";

const argv = process.argv.slice(2);
const args = new Set(argv);
const flagVal = (name: string): string | undefined => {
	const i = argv.indexOf(name);
	const v = i >= 0 ? argv[i + 1] : undefined;
	return v && !v.startsWith("--") ? v : undefined;
};
const release = args.has("--release") || !args.has("--fast");
const hostOnly = args.has("--host-only");
const wasmOnly = args.has("--wasm-only");
const buildNapi = !hostOnly && !wasmOnly;
const buildWasm = args.has("--wasm") || wasmOnly;
const buildHost = args.has("--host") || hostOnly;
const hostOutArg = flagVal("--host-out");
const offline = args.has("--offline");

const home = process.env.USERPROFILE || process.env.HOME || "";
const rustupTcRoot = join(home, ".rustup", "toolchains");
let rustupStableBin: string | undefined;
try {
	if (existsSync(rustupTcRoot)) {
		rustupStableBin = readdirSync(rustupTcRoot)
			.filter((d) => d.startsWith("stable-"))
			.map((d) => join(rustupTcRoot, d, "bin"))
			.find((p) => existsSync(p));
	}
} catch {}
const extraBins = [join(home, ".cargo", "bin"), rustupStableBin].filter((p): p is string => !!p && existsSync(p));
const pathSep = isWin ? ";" : ":";
const cargoEnv: Record<string, string | undefined> = {
	...process.env,
	...(extraBins.length ? { PATH: `${extraBins.join(pathSep)}${pathSep}${process.env.PATH ?? ""}` } : {}),
};
const cargoCmd = Bun.which("cargo", { PATH: cargoEnv.PATH }) || `cargo${EXE}`;

if (isWin) {
	const wrapper = process.env.RUSTC_WRAPPER || Bun.which("kache", { PATH: cargoEnv.PATH }) || undefined;
	if (wrapper && existsSync(wrapper) && basename(wrapper).toLowerCase().startsWith("kache")) {
		const toolsDir = join(nativeDir, "target", "tools");
		mkdirSync(toolsDir, { recursive: true });
		const kacheRustcExe = join(toolsDir, "kache-rustc.exe");
		if (!existsSync(kacheRustcExe) || statSync(kacheRustcExe).size !== statSync(wrapper).size) {
			cpSync(wrapper, kacheRustcExe);
		}
		const engine = join(dirname(wrapper), "kache-engine.exe");
		const engineCopy = join(toolsDir, "kache-engine.exe");
		if (existsSync(engine) && (!existsSync(engineCopy) || statSync(engineCopy).size !== statSync(engine).size)) {
			cpSync(engine, engineCopy);
		}
		cargoEnv.RUSTC_WRAPPER = kacheRustcExe;
	}
}

const profileFlag = release ? ["--release"] : ["--profile", "fast"];
const profileDir = release ? "release" : "fast";
const offlineFlag = offline ? ["--offline"] : [];
const targetDir = process.env.CARGO_TARGET_DIR || join(nativeDir, "target");

function findBuilt(file: string, subTarget?: string): string {
	const rel = subTarget ? join(subTarget, profileDir, file) : join(profileDir, file);
	const cands = [
		join(targetDir, rel),
		join(nativeDir, "target", rel),
		isWin ? join("C:/dev/cache/cargo-target", rel) : undefined,
	].filter(Boolean) as string[];
	const found = cands.filter((p) => existsSync(p)).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
	if (!found) throw new Error(`${file} not found after cargo build (tried ${cands.join(", ")})`);
	return found;
}

function run(cmd: string[], cwd = nativeDir) {
	const r = Bun.spawnSync(cmd, { cwd, env: cargoEnv, stdout: "inherit", stderr: "inherit" });
	if (r.exitCode !== 0) throw new Error(`command failed (exit ${r.exitCode}): ${cmd.join(" ")}`);
}

// 1. zn-core-napi -> core/native/zn_core.node
if (buildNapi) {
	const t0 = performance.now();
	run([cargoCmd, "build", ...profileFlag, ...offlineFlag, "-p", "zn-core-napi", "--target-dir", targetDir]);
	const libName = isWin ? "zn_core.dll" : process.platform === "darwin" ? "libzn_core.dylib" : "libzn_core.so";
	const built = findBuilt(libName);
	const out = join(nativeDir, "zn_core.node");
	try {
		cpSync(built, out);
	} catch (e) {
		const code = (e as NodeJS.ErrnoException)?.code;
		if (isWin && (code === "EBUSY" || code === "EACCES") && existsSync(out)) {
			// On Windows an open DLL can be renamed out of the way (into gitignored targetDir) while mapped.
			mkdirSync(targetDir, { recursive: true });
			for (const f of readdirSync(targetDir)) {
				if (f.startsWith("zn_core.node.old.")) {
					try {
						rmSync(join(targetDir, f), { force: true });
					} catch {}
				}
			}
			renameSync(out, join(targetDir, `zn_core.node.old.${Date.now()}`));
			cpSync(built, out);
		} else {
			throw e;
		}
	}
	console.log(`[zn-core-napi] ${out} (${(statSync(out).size / 1024).toFixed(1)} KB, ${((performance.now() - t0) / 1000).toFixed(1)} s)`);
}

// 2. optional zn-core-wasm -> core/native/pkg-wasm/
if (buildWasm) {
	const t0 = performance.now();
	run([
		cargoCmd,
		"build",
		...profileFlag,
		...offlineFlag,
		"-p",
		"zn-core-wasm",
		"--target",
		"wasm32-unknown-unknown",
		"--target-dir",
		targetDir,
	]);
	const builtWasm = findBuilt("zn_core_wasm.wasm", "wasm32-unknown-unknown");
	const bindgen = Bun.which("wasm-bindgen", { PATH: cargoEnv.PATH });
	const outDir = join(nativeDir, "pkg-wasm");
	mkdirSync(outDir, { recursive: true });
	if (bindgen) {
		run([bindgen, "--target", "web", "--out-dir", outDir, builtWasm]);
	} else {
		cpSync(builtWasm, join(outDir, "zn_core_wasm.wasm"));
		console.warn("[zn-core-wasm] wasm-bindgen CLI not found on PATH; copied raw .wasm only");
	}
	console.log(`[zn-core-wasm] ${outDir} (${((performance.now() - t0) / 1000).toFixed(1)} s)`);
}

// 3. optional zn-connector-host -> connector-host/dist/zotero-next-host(.exe) (or --host-out)
if (buildHost) {
	const t0 = performance.now();
	run([cargoCmd, "build", ...profileFlag, ...offlineFlag, "-p", "zn-connector-host", "--target-dir", targetDir]);
	const built = findBuilt(`zotero-next-host${EXE}`);
	const out = hostOutArg ? resolve(hostOutArg) : resolve(coreDir, "..", "connector-host", "dist", `zotero-next-host${EXE}`);
	mkdirSync(dirname(out), { recursive: true });
	cpSync(built, out);
	if (!isWin) chmodSync(out, 0o755);
	console.log(`[zn-connector-host] ${out} (${(statSync(out).size / 1048576).toFixed(2)} MB, ${((performance.now() - t0) / 1000).toFixed(1)} s)`);
}

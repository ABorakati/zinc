// Run a BUILT plugin (a folder with manifest.json + plugin.wasm, or a .zplugin) in Zinc's own runtime, from a TypeScript test or script.
//
// The runtime is the Rust crate `zn-wasm-runtime` (the same Wasmtime host the app uses, in-process). This file starts its
// `plugin_run` example (gpui-rs/crates/zn-wasm-runtime/examples/plugin_run.rs) and talks to it with one JSON object per line.
//
//   const p = await openPluginRun("dist", { "library.count-items": () => 42 });
//   await p.call("extend-handlers", "on-menu-command", [menuId, entryId, undefined, ctx]);
//   p.calledWith("extend.register-menu");   // every import the plugin made, with its arguments and what it got back
//   await p.shutdown();
//
// Stubs (`answers`): imports named `iface.fn` (kebab-case, like `extend.register-menu`) are answered by your function; every other
// import runs the real handler against a throwaway in-memory library (nothing outside %TEMP% is read or written).
//
// Values are JSON: camelCase record fields, enums as strings, variants as `{ tag, val }`, option as the value or null/undefined,
// u64 as a number (a bigint you pass is sent as a number; numbers above 2^53 lose precision). Build the runner first with
// `cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run` (debug profile), or set
// ZN_PLUGIN_RUN to the built binary; otherwise `cargo run` builds it on the first use.
import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { validatePatchObject, validateTreeObject } from "./ui-validate";

export interface RecordedCall {
	iface: string;
	fn: string;
	args: unknown[];
	/** What the import returned (a stub's answer or the real handler's value). Undefined when it failed. */
	result?: unknown;
	/** The typed error the plugin received (`{ tag, val }`) or the trap text. */
	error?: unknown;
}

/** A stub: receives the call's arguments, returns the answer. Throw `{ tag: "unavailable", val: "why" }` to give the plugin that typed error. */
// `any[]` on purpose: each stub declares its own argument types, which no single function type can express.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type Answers = Record<string, (...args: any[]) => unknown>;

export interface RunOptions {
	/** Print the plugin's own log lines (`log.write`). Default true. */
	echoLog?: boolean;
	/** Grant the manifest's optional permissions too (as if the plugin had asked with `permissions.request`). Default false. */
	grantOptional?: boolean;
	/** Milliseconds to wait for the build, install and `startup` (a cold `cargo run` builds the runner first). Default 600000. */
	openTimeoutMs?: number;
	/** Milliseconds to wait for one call. Default 60000. */
	callTimeoutMs?: number;
	/** The command that speaks the `plugin_run` protocol (default: `runnerCommand()`). For tests of the client itself. */
	command?: string[];
}

/** What `plugin_run` knows about the installed plugin. */
export interface PluginRunInfo {
	id: string;
	summary: Record<string, unknown>;
	grants: { capabilities: string[]; netHosts: string[] } | null;
	/** Why `startup` (or an earlier step) failed; null when the plugin is running. */
	failure: string | null;
	contributions: Record<string, unknown>[];
}

export class PluginRunError extends Error {
	constructor(
		message: string,
		public readonly payload?: unknown,
	) {
		super(message);
		this.name = "PluginRunError";
	}
}

export interface PluginRun {
	id: string;
	info: PluginRunInfo;
	/** Every import call so far, oldest first. */
	calls: RecordedCall[];
	/** Call an exported function, e.g. `call("ui-events", "mount", [1, viewContext])`. Rejects with the plugin's error. */
	// `any`: the value is JSON from the plugin, and tests read fields off it (`result.content.val`) without a schema.
	// eslint-disable-next-line @typescript-eslint/no-explicit-any
	call(iface: string, fn: string, args?: unknown[]): Promise<any>;
	/** Recorded calls of one import, `calledWith("extend.register-menu")`. */
	calledWith(name: string): RecordedCall[];
	/**
	 * Call a host import as the plugin would (the real handler). `elevate` grants library and file access for this call only: use it
	 * to put items into the in-memory library before the plugin runs, e.g. `importHost("library", "apply", [...], { elevate: true })`.
	 */
	importHost(iface: string, fn: string, args?: unknown[], o?: { elevate?: boolean }): Promise<unknown>;
	/** Everything the plugin registered (menus, columns, sections, MCP tools). */
	contributions(): Promise<Record<string, unknown>[]>;
	/** Stop the plugin (its `shutdown` runs) and delete the scratch folder. */
	shutdown(): Promise<void>;
}

const uiProblems = new WeakMap<object, string>();

/**
 * The problem the runtime found in a UI tree or patch a call returned (the same checks the app applies), or undefined when it is
 * valid or the result is not a UI render result.
 */
export function uiProblem(result: unknown): string | undefined {
	return typeof result === "object" && result !== null ? uiProblems.get(result) : undefined;
}

/** The prop-level check of a UI render result against ui-tree.schema.json (the Rust runtime checks kinds and limits, not props). */
function schemaProblem(value: object): string | undefined {
	if (!("content" in value) || typeof value.content !== "object" || value.content === null) return undefined;
	const { tag, val } = value.content as { tag?: unknown; val?: unknown }; // a variant `{ tag, val }`; both are checked below
	if ((tag !== "json" && tag !== "patch") || typeof val !== "string") return undefined;
	let parsed: unknown;
	try {
		parsed = JSON.parse(val);
	} catch (e) {
		return `content is not JSON: ${(e as Error).message}`;
	}
	return tag === "json" ? validateTreeObject(parsed) : validatePatchObject(parsed);
}

/** The folder that holds plugin-api/ (the Zinc checkout): ZINC_ROOT, the working folder or this file, searched upwards. */
export function findZincRoot(): string {
	for (const c of [process.env.ZINC_ROOT, process.cwd(), import.meta.dir].filter(Boolean) as string[]) {
		let d = resolve(c);
		for (let i = 0; i < 12; i++) {
			if (existsSync(join(d, "plugin-api", "wit", "world.wit"))) return d;
			const up = dirname(d);
			if (up === d) break;
			d = up;
		}
	}
	throw new Error("cannot find the Zinc root (the folder with plugin-api/wit): set ZINC_ROOT or run from inside the checkout");
}

/** The command that starts `plugin_run`: a built binary when there is one, else `cargo run` (debug profile). */
export function runnerCommand(zincRoot = findZincRoot()): string[] {
	const exe = process.platform === "win32" ? "plugin_run.exe" : "plugin_run";
	if (process.env.ZN_PLUGIN_RUN) return [process.env.ZN_PLUGIN_RUN];
	const targets = [process.env.CARGO_TARGET_DIR, join(zincRoot, "gpui-rs", "target")].filter(Boolean) as string[];
	for (const t of targets) {
		const built = join(t, "debug", "examples", exe);
		if (existsSync(built)) return [built];
	}
	return ["cargo", "run", "--quiet", "--offline", "--manifest-path", join(zincRoot, "gpui-rs", "Cargo.toml"), "-p", "zn-wasm-runtime", "--example", "plugin_run"];
}

const encode = (v: unknown) => JSON.stringify(v, (_k, x) => (typeof x === "bigint" ? Number(x) : x));

interface Pending {
	resolve(v: Record<string, unknown>): void;
	reject(e: Error): void;
	clear(): void;
}

/** Install the built plugin in a throwaway folder, run `startup`, and return a handle. Throws when startup fails. */
export async function openPluginRun(source: string, answers: Answers = {}, o: RunOptions = {}): Promise<PluginRun> {
	const calls: RecordedCall[] = [];
	const echo = o.echoLog ?? true;
	const proc = Bun.spawn(o.command ?? runnerCommand(), { stdin: "pipe", stdout: "pipe", stderr: "inherit" });
	const pending = new Map<number, Pending>();
	let nextId = 1;
	let closed: Error | undefined;

	const send = (msg: unknown) => {
		proc.stdin.write(encode(msg) + "\n");
		proc.stdin.flush();
	};

	const record = (trace: unknown) => {
		for (const t of (trace as { iface: string; fn: string; args: unknown[]; ok?: unknown; err?: unknown }[] | undefined) ?? []) {
			calls.push({ iface: t.iface, fn: t.fn, args: t.args, result: t.ok, error: t.err });
			if (echo && t.iface === "log" && (t.fn === "write" || t.fn === "write-error")) {
				const [level, message] = t.fn === "write" ? t.args : ["error", t.args[0]];
				console.log(`  [plugin log ${level}] ${message}`);
			}
		}
	};

	const answerStub = async (msg: { id: number; iface: string; fn: string; args: unknown[] }) => {
		try {
			const value = await answers[`${msg.iface}.${msg.fn}`]!(...msg.args);
			send({ t: "stub-reply", id: msg.id, ok: value === undefined ? null : value });
		} catch (e) {
			const typed = e as { tag?: unknown; val?: unknown };
			if (typeof typed === "object" && typed !== null && typeof typed.tag === "string") send({ t: "stub-reply", id: msg.id, err: { tag: typed.tag, val: typed.val ?? "" } });
			else send({ t: "stub-reply", id: msg.id, trap: e instanceof Error ? e.message : String(e) });
		}
	};

	const reader = (async () => {
		const decoder = new TextDecoder();
		let buf = "";
		for await (const chunk of proc.stdout) {
			buf += decoder.decode(chunk, { stream: true });
			let nl: number;
			while ((nl = buf.indexOf("\n")) >= 0) {
				const line = buf.slice(0, nl).trim();
				buf = buf.slice(nl + 1);
				if (!line) continue;
				let msg: Record<string, unknown>;
				try {
					msg = JSON.parse(line);
				} catch {
					console.error(`plugin_run said something that is not JSON: ${line}`);
					continue;
				}
				if (msg.t === "stub") void answerStub(msg as never);
				else if (msg.t === "reply") {
					const p = pending.get(msg.id as number);
					if (!p) continue;
					pending.delete(msg.id as number);
					p.clear();
					if (typeof msg.error === "string") p.reject(new PluginRunError(msg.error));
					else p.resolve((msg.ok ?? {}) as Record<string, unknown>);
				}
			}
		}
		closed = new PluginRunError("plugin_run exited before it answered");
		for (const p of pending.values()) {
			p.clear();
			p.reject(closed);
		}
		pending.clear();
	})();

	const request = (cmd: Record<string, unknown>, timeoutMs: number) => {
		if (closed) return Promise.reject(closed);
		const { promise, resolve, reject } = Promise.withResolvers<Record<string, unknown>>();
		const id = nextId++;
		const timer = setTimeout(() => {
			pending.delete(id);
			reject(new PluginRunError(`plugin_run did not answer \`${String(cmd.cmd)}\` within ${timeoutMs} ms`));
		}, timeoutMs);
		pending.set(id, { resolve, reject, clear: () => clearTimeout(timer) });
		send({ id, ...cmd });
		return promise;
	};

	const callTimeout = o.callTimeoutMs ?? 60_000;
	const kill = async () => {
		proc.kill();
		await reader.catch(() => { });
	};

	let info: PluginRunInfo;
	try {
		const opened = await request({ cmd: "open", source: resolve(source), stubs: Object.keys(answers), grantOptional: o.grantOptional ?? false }, o.openTimeoutMs ?? 600_000);
		record(opened.trace);
		info = {
			id: opened.id as string,
			summary: opened.summary as Record<string, unknown>,
			grants: opened.grants as PluginRunInfo["grants"],
			failure: (opened.failure as string | null) ?? null,
			contributions: opened.contributions as Record<string, unknown>[],
		};
		if (info.failure) throw new PluginRunError(`${info.id} did not start: ${info.failure}`, info);
	} catch (e) {
		await request({ cmd: "shutdown" }, 10_000).catch(() => { });
		await kill();
		throw e;
	}

	return {
		id: info.id,
		info,
		calls,
		call: async (iface, fn, args = []) => {
			const r = await request({ cmd: "call", iface, fn, args }, callTimeout);
			record(r.trace);
			const wire = r.result as { ok: boolean; value?: unknown; error?: { kind?: string; message?: string; payload?: { tag?: string; val?: unknown } } };
			if (!wire.ok) {
				// a typed error the plugin returned (`result::err`) arrives as `{ kind: "wit", payload: { tag, val } }`: the payload is what a test checks
				const wit = wire.error?.kind === "wit" ? wire.error.payload : undefined;
				const why = wit ? `${wit.tag ?? "error"}${wit.val !== undefined ? ` (${String(wit.val)})` : ""}` : `${wire.error?.kind ?? "error"}${wire.error?.message ? ` (${wire.error.message})` : ""}`;
				throw new PluginRunError(`${iface}.${fn} failed: ${why}`, wit ?? wire.error);
			}
			const ui = r.ui as { ok?: boolean; error?: string } | undefined;
			if (typeof wire.value === "object" && wire.value !== null) {
				const problem = ui?.error ?? schemaProblem(wire.value);
				if (problem) uiProblems.set(wire.value, problem);
			}
			return wire.value;
		},
		calledWith: (name) => {
			const [iface, fn] = name.split(".");
			return calls.filter((c) => c.iface === iface && c.fn === fn);
		},
		importHost: async (iface, fn, args = [], opt = {}) => {
			const r = await request({ cmd: "import", iface, fn, args, elevate: opt.elevate ?? false }, callTimeout);
			record(r.trace);
			if (r.err !== undefined) throw new PluginRunError(`${iface}.${fn} failed`, r.err);
			return r.ok;
		},
		contributions: async () => (await request({ cmd: "contributions" }, callTimeout)) as unknown as Record<string, unknown>[],
		shutdown: async () => {
			await request({ cmd: "shutdown" }, 30_000).catch(() => { });
			await kill();
		},
	};
}

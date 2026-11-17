// One node:vm context per plugin. The context starts empty (its own JS builtins) and receives only the globals listed here:
// no Bun, process, require, import(), fetch or filesystem beyond IOUtils. Plugin code runs only through run()/loadSubScript.
import { readFileSync } from "node:fs";
import vm from "node:vm";
import {
	BOOTSTRAP_REASON,
	type BootstrapData,
	type BootstrapReason,
	type LifecycleHook,
	type PluginEnv,
	type PluginSandbox,
	type PluginWindow,
} from "../contract";
import { createConsole } from "./console";
import { createIO } from "./io";
import { createChromeUtils, createComponents, createServices, type MozContext } from "./mozilla";
import { unsupported } from "./unsupported";

export interface SandboxHandle {
	sandbox: PluginSandbox;
	/** stop timers, drop chrome registrations and observers (plugin shutdown / unload) */
	dispose(): void;
}

export function createSandbox(env: PluginEnv, pluginId: string): SandboxHandle {
	const { host } = env;
	const context = vm.createContext(Object.create(null), { name: `plugin:${pluginId}`, codeGeneration: { strings: true, wasm: false } });
	const run = (code: string, filename: string): unknown => new vm.Script(code, { filename }).runInContext(context);
	const g = run("globalThis", "zinc:global") as Record<string, unknown>;
	const U8 = run("Uint8Array", "zinc:u8") as new (b: ArrayLike<number>) => Uint8Array;

	const undos: (() => void)[] = [];
	const track = (undo: () => void) => void undos.push(undo);

	// Firefox's loadSubScript(url, target): globals of the script resolve against `target` first, `var x` lands on it. Emulate
	// with a with() scope whose proxy claims every name the sandbox global does not define, so assignments go to the target.
	function loadSubScript(url: string, target?: object): void {
		const path = host.resolveURI(url);
		if (!path) throw new Error(`loadSubScript: cannot resolve ${url}`);
		const code = readFileSync(path, "utf8");
		if (!target) {
			run(code, url);
			return;
		}
		const scope = new Proxy(target as Record<string, unknown>, {
			has: (t, k) => typeof k === "string" && (k in t || !(k in g)),
			get: (t, k) => (typeof k === "symbol" ? undefined : t[k]),
		});
		// Function declarations hoist to the wrapper function, not the target (var assignments do reach it). Copy the top-level ones
		// (declared at column 0) over once the script has run, as Firefox would have defined them on the target.
		const fnNames = [...code.matchAll(/^(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)/gm)].map((m) => m[1]);
		const exportFns = fnNames.map((n) => `if (typeof ${n} === "function") this.${n} = ${n};`).join("");
		// the prefix stays on the script's first line so stack-trace line numbers match the file
		const fn = run(`(function(){ with(this){ ${code}\n;${exportFns}\n}})`, url) as () => void;
		fn.call(scope);
	}

	const mozCtx: MozContext = { host, pluginId, loadSubScript, track, global: g };
	const Services = createServices(mozCtx);
	const ChromeUtils = createChromeUtils(mozCtx, Services);
	const Components = createComponents(mozCtx, Services, ChromeUtils);
	const { IOUtils, PathUtils } = createIO(host, (b) => new U8(b));

	// timers are tracked so a shut-down plugin cannot keep running; ids are numbers like in Firefox
	const timers = new Map<number, ReturnType<typeof setTimeout>>();
	let nextTimer = 1;
	const addTimer =
		(once: boolean) =>
		(fn: (...a: unknown[]) => void, ms?: number, ...args: unknown[]) => {
			const id = nextTimer++;
			const wrapped = () => {
				if (once) timers.delete(id);
				try {
					fn(...args);
				} catch (e) {
					host.log("error", `timer callback threw: ${e instanceof Error ? (e.stack ?? e.message) : e}`, pluginId);
				}
			};
			timers.set(id, (once ? setTimeout : setInterval)(wrapped, ms ?? 0));
			return id;
		};
	const clearTimer = (id: number) => {
		const t = timers.get(id);
		if (t !== undefined) {
			clearTimeout(t);
			clearInterval(t);
			timers.delete(id);
		}
	};
	track(() => [...timers.keys()].forEach(clearTimer));

	const console_ = createConsole((level, msg) => host.log(level, msg, pluginId));

	const globals: Record<string, unknown> = {
		Zotero: env.zotero,
		Services,
		ChromeUtils,
		Components,
		Cc: Components.classes,
		Ci: Components.interfaces,
		Cu: Components.utils,
		Cr: Components.results,
		IOUtils,
		PathUtils,
		console: console_,
		dump: (s: unknown) => host.log("debug", String(s), pluginId),
		setTimeout: addTimer(true),
		setInterval: addTimer(false),
		clearTimeout: clearTimer,
		clearInterval: clearTimer,
		queueMicrotask,
		URL,
		URLSearchParams,
		TextEncoder,
		TextDecoder,
		AbortController,
		AbortSignal,
		atob,
		btoa,
		structuredClone,
		crypto: globalThis.crypto,
		performance: { now: () => performance.now(), timeOrigin: performance.timeOrigin },
		Blob,
		Worker: unsupported("Worker"),
		ChromeWorker: unsupported("ChromeWorker"),
		// bootstrap reason constants live in the bootstrap scope in Firefox
		APP_STARTUP: BOOTSTRAP_REASON.APP_STARTUP,
		APP_SHUTDOWN: BOOTSTRAP_REASON.APP_SHUTDOWN,
		ADDON_ENABLE: BOOTSTRAP_REASON.ADDON_ENABLE,
		ADDON_DISABLE: BOOTSTRAP_REASON.ADDON_DISABLE,
		ADDON_INSTALL: BOOTSTRAP_REASON.ADDON_INSTALL,
		ADDON_UNINSTALL: BOOTSTRAP_REASON.ADDON_UNINSTALL,
		ADDON_UPGRADE: BOOTSTRAP_REASON.ADDON_UPGRADE,
		ADDON_DOWNGRADE: BOOTSTRAP_REASON.ADDON_DOWNGRADE,
	};
	for (const [k, v] of Object.entries(globals))
		Object.defineProperty(g, k, { value: v, writable: true, configurable: true, enumerable: false });

	const sandbox: PluginSandbox = {
		global: g,
		run,
		async call(hook: LifecycleHook, data: BootstrapData | { window: PluginWindow }, reason: BootstrapReason) {
			// typeof works for function declarations and let/const alike
			const fn = run(`typeof ${hook} === "function" ? ${hook} : undefined`, `zinc:hook:${hook}`) as
				((d: unknown, r: number) => unknown) | undefined;
			if (fn) await fn(data, reason);
		},
	};
	return {
		sandbox,
		dispose() {
			for (const u of undos.splice(0).reverse()) {
				try {
					u();
				} catch {
					// best effort: one failing undo must not stop the rest
				}
			}
		},
	};
}

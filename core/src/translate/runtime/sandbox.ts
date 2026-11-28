// Zotero.Translate.SandboxManager on node:vm. translation-server evals translator code in the host scope, where it
// could reach require()/process; here the code runs in a vm context whose only globals are the ones Zotero's
// translate framework imports (Zotero, ZU, request helpers) plus a short list of web-platform names translators
// use (URL, XPathResult, DOMParser, ...). No require, process, Bun, fetch or dynamic import() exist inside.
// This is containment against accidents and casual abuse, not a hardened boundary: host objects handed to the
// translator (documents, Zotero.Utilities results) still have host prototypes, so the process-level limits
// (worker, timeout, request cap) are the real backstop.
//
// Bun's vm does not reliably re-declare functions/vars when scripts run repeatedly in one context, and the
// framework reuses one sandbox for many translators during detection, so each eval gets a fresh context built
// from `this.sandbox` and the translator-defined names are copied back to it.
import vm from "node:vm";
import { baseWindow } from "./dom";

let extra: Record<string, unknown> | null = null;

// The web-platform names are rebuilt inside a separate context: each function/class is a stand-in created there that
// delegates to the host implementation through a closure. So URL.constructor, setTimeout.constructor and
// new URL(x).constructor are that context's Function/prototypes, not the host's (whose Function("return process")
// would reach the real process). Errors the host throws are re-made in-context for the same reason. Values the host
// methods return that are objects (e.g. url.searchParams, parsed documents) are still host objects; see the header.
const BOOTSTRAP = `(function (hostSetTimeout, hostClearTimeout) {
	"use strict";
	const SKIP = ["prototype", "length", "name", "constructor", "caller", "arguments"];
	const clean = (e) => {
		const out = new Error(e && typeof e.message === "string" ? e.message : String(e));
		if (e && typeof e.name === "string") out.name = e.name;
		return out;
	};
	const wrapFn = (fn) => function () {
		try { return fn.apply(this, arguments); } catch (e) { throw clean(e); }
	};
	function copy(from, to) {
		for (const k of Reflect.ownKeys(from)) {
			if (SKIP.indexOf(k) >= 0) continue;
			const d = Object.getOwnPropertyDescriptor(from, k);
			if (typeof d.value === "function") d.value = wrapFn(d.value);
			if (d.get) d.get = wrapFn(d.get);
			if (d.set) d.set = wrapFn(d.set);
			d.configurable = true;
			Object.defineProperty(to, k, d);
		}
	}
	function wrapClass(Host) {
		if (typeof Host !== "function") return Host;
		function W() {
			try {
				return new.target ? Reflect.construct(Host, arguments, new.target) : Host.apply(this, arguments);
			} catch (e) { throw clean(e); }
		}
		copy(Host, W);
		if (Host.prototype) copy(Host.prototype, W.prototype);
		Object.defineProperty(W, Symbol.hasInstance, {
			configurable: true,
			value: function (x) { return Host[Symbol.hasInstance](x) || Function.prototype[Symbol.hasInstance].call(W, x); },
		});
		return W;
	}
	function wrapObject(o) {
		if (typeof o !== "object" || o === null) return o;
		const out = {};
		copy(o, out);
		return out;
	}
	const timers = new Map();
	let n = 0;
	const noop = function () {};
	return {
		wrapClass, wrapObject, wrapFn,
		setTimeout: function (fn, ms) {
			if (typeof fn !== "function") return 0;
			const args = Array.prototype.slice.call(arguments, 2);
			const id = ++n;
			timers.set(id, hostSetTimeout(function () { timers.delete(id); fn.apply(undefined, args); }, ms));
			return id;
		},
		clearTimeout: function (id) {
			const t = timers.get(id);
			if (t !== undefined) { hostClearTimeout(t); timers.delete(id); }
		},
		console: { log: noop, info: noop, warn: noop, error: noop, debug: noop },
	};
})`;

function extraGlobals(): Record<string, unknown> {
	if (extra) return extra;
	const w = baseWindow();
	const boot = vm.runInContext(BOOTSTRAP, vm.createContext({}))(setTimeout, clearTimeout);
	const cls = boot.wrapClass as (c: unknown) => unknown;
	extra = {
		XPathResult: cls((globalThis as any).XPathResult),
		DOMParser: cls((globalThis as any).DOMParser),
		XMLSerializer: cls((globalThis as any).XMLSerializer),
		Node: cls(w.Node),
		NodeFilter: typeof w.NodeFilter === "function" ? cls(w.NodeFilter) : boot.wrapObject(w.NodeFilter),
		Element: cls(w.Element),
		HTMLElement: cls(w.HTMLElement),
		Document: cls(w.Document),
		URL: cls(URL),
		URLSearchParams: cls(URLSearchParams),
		TextEncoder: cls(TextEncoder),
		TextDecoder: cls(TextDecoder),
		atob: boot.wrapFn(atob),
		btoa: boot.wrapFn(btoa),
		setTimeout: boot.setTimeout,
		clearTimeout: boot.clearTimeout,
		console: boot.console,
	};
	return extra;
}

export class SandboxManager {
	sandbox: Record<string, any>;
	private wrap: (fn: (...a: any[]) => any) => (...a: any[]) => any;

	constructor(_location?: unknown) {
		this.sandbox = { Zotero: {} };
		// functions are re-created inside a context so `fn.constructor` is that context's own Function, not the host's
		const ctx = vm.createContext({});
		this.wrap = vm.runInContext("(function (fn) { return function () { return fn.apply(this, arguments); }; })", ctx);
	}

	/** Evaluates code in a fresh context; the names in `functions` (plus any top-level function) land in `this.sandbox`. */
	eval(code: string, functions?: string[], path?: string): void {
		const names = functions ?? [];
		for (const f of names) delete this.sandbox[f];
		const global: Record<string, unknown> = { ...extraGlobals(), ...this.sandbox };
		const ctx = vm.createContext(global, { codeGeneration: { strings: true, wasm: false } });
		vm.runInContext(code, ctx, { filename: path || "translator.js", timeout: 15000 });
		for (const f of names) if (global[f] !== undefined) this.sandbox[f] = global[f];
	}

	/** Imports an object into the sandbox under Zotero (or `attachTo`); methods optionally get `passAsFirstArgument`. */
	importObject(object: any, passAsFirstArgument?: unknown, attachTo?: any): void {
		if (!attachTo) attachTo = this.sandbox.Zotero;
		for (const key in object.__exposedProps__ ? object.__exposedProps__ : object) {
			if ((Function.prototype as any)[key]) continue;
			const value = object[key];
			if (typeof value === "function" || (typeof value === "object" && value !== null)) {
				const fn = value;
				const bound = this.wrap(function (this: unknown, ...args: any[]) {
					return typeof fn === "function"
						? fn.apply(object, passAsFirstArgument ? [passAsFirstArgument, ...args] : args)
						: undefined;
				});
				attachTo[key] = typeof value === "function" ? bound : Object.assign({}, attachTo[key]);
				this.importObject(value, passAsFirstArgument ? passAsFirstArgument : null, attachTo[key]);
			} else {
				attachTo[key] = value;
			}
		}
	}
}

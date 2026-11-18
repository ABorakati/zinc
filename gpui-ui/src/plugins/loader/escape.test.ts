// Escape tests for the plugin sandbox: plugin code (run inside the node:vm context) tries to reach the host's `process`, `Bun`,
// `require`, the host's Function/eval, the file system and the network from every kind of host value the context receives.
// Run in Bun (JavaScriptCore): its node:vm differs from V8's, so none of this is taken from V8 folklore.
//
// With the membrane on (default) every attack must fail. ZN_ESCAPE_REPORT=1 also prints what each attack does with the membrane
// off (ZN_PLUGIN_MEMBRANE=0), which is the baseline the membrane closes.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { WORK_DIR_NAME, type PluginEnv, type PluginHostServices } from "../contract";
import { createPluginHost } from "./index";
import { createSandbox, type SandboxHandle } from "./sandbox";

const scratch = mkdtempSync(join(tmpdir(), `${WORK_DIR_NAME}-escape-test-`));
afterAll(() => rmSync(scratch, { recursive: true, force: true }));

// ---- host values handed to the sandbox -----------------------------------------------------------------------------------

class Item {
	constructor(public id: number) {}
	getField(k: string) {
		return `field:${k}`;
	}
	get title() {
		return `T${this.id}`;
	}
	static fromId(id: number) {
		return new Item(id);
	}
}
class FakeNode {
	listeners = new Map<string, Set<unknown>>();
	children: FakeNode[] = [];
	attrs: Record<string, string> = {};
	ownerDocument: { defaultView: object } = { defaultView: {} };
	addEventListener(type: string, fn: unknown) {
		(this.listeners.get(type) ?? this.listeners.set(type, new Set()).get(type)!).add(fn);
	}
	removeEventListener(type: string, fn: unknown) {
		this.listeners.get(type)?.delete(fn);
	}
	fire(type: string) {
		const ev = { type, target: this, preventDefault() {} };
		let n = 0;
		for (const l of [...(this.listeners.get(type) ?? [])]) {
			if (typeof l === "function") l.call(this, ev);
			else (l as { handleEvent(e: unknown): void }).handleEvent(ev);
			n++;
		}
		return n;
	}
	appendChild(c: FakeNode) {
		this.children.push(c);
		return c;
	}
	setAttribute(k: string, v: string) {
		this.attrs[k] = v;
	}
	get childCount() {
		return this.children.length;
	}
}
const hostSecret = { secret: "host-only" };
// a host function that is NOT strict (CJS-style code in a dependency): a sandbox callback it calls has it as `caller`
const sloppyEach = new Function("cb", "return cb(this)") as (cb: (t: unknown) => unknown) => unknown;
/** a fresh Zotero stand-in per sandbox: attacks that mutate host objects must not leak into other tests */
function makeZotero(): Record<string, any> {
	const observers: { notify(...a: unknown[]): unknown }[] = [];
	const node = new FakeNode();
	const zotero: Record<string, any> = {
		version: "10.0.0",
		hostSecret,
		item: new Item(1),
		items: [new Item(1), new Item(2), new Item(3)],
		Item,
		node,
		win: { document: node, window: null as unknown },
		map: new Map([[1, { v: 1 }]]),
		set: new Set([1, 2]),
		date: new Date(0),
		regex: /x(.)/g,
		fn: function hostFn(this: unknown) {
			return this;
		},
		arrow: () => hostSecret,
		cls: Item,
		promise: Promise.resolve({ v: 1 }),
		makePromise: () => Promise.resolve(new Item(3)),
		rejected: () => Promise.reject(new Error("host rejected")),
		fail: () => {
			throw new TypeError("host failure");
		},
		failObj: () => {
			throw hostSecret;
		},
		each(cb: (...a: unknown[]) => unknown) {
			cb(new Item(7), hostSecret);
			return cb.call(hostSecret, hostSecret);
		},
		sloppyEach,
		assign(o: Record<string, unknown>, k: string, v: unknown) {
			o[k] = v;
		},
		read(o: Record<string, unknown>, k: string) {
			return o[k];
		},
		register(o: { notify(...a: unknown[]): unknown }) {
			observers.push(o);
			return observers.length;
		},
		notifyAll() {
			return observers.map((o) => o.notify("modify", "item", [1, 2], { extra: hostSecret, item: new Item(5) }));
		},
		getter: {
			get x() {
				return new Item(9);
			},
		},
		u8: () => new Uint8Array([1, 2, 3]),
		ab: () => new Uint8Array([4, 5]).buffer,
		nullProto: () => Object.assign(Object.create(null), { a: hostSecret }),
		sym: Symbol("host"),
		tag: { [Symbol.toStringTag]: "Tagged", n: 1 },
		identity: (x: unknown) => x,
		callWith: (f: (...a: unknown[]) => unknown, ...a: unknown[]) => f(...a),
		// the host's own realm objects a careless API might return
		hostFunctionCtor: () => Function,
		hostProcess: () => process,
	};
	zotero.self = zotero;
	zotero.win.window = zotero.win;
	// an async host function and one that returns a host iterator/generator
	zotero.asyncFn = async () => new Item(4);
	zotero.gen = function* () {
		yield new Item(1);
		yield hostSecret;
	};
	return zotero;
}

let host: PluginHostServices;
beforeAll(() => {
	mkdirSync(join(scratch, "work"), { recursive: true });
	host = createPluginHost({
		request: async () => {
			throw new Error("no core in escape tests");
		},
		ui: {
			selectedItemKeys: () => [],
			selectedCollectionKey: () => null,
			libraryId: () => 1,
			selectItem() {},
			openUrl() {},
			notify() {},
		},
		workDir: join(scratch, "work"),
		log: () => {},
	});
});

const withMembrane = <T>(on: boolean, f: () => T): T => {
	const prev = process.env.ZN_PLUGIN_MEMBRANE;
	process.env.ZN_PLUGIN_MEMBRANE = on ? "1" : "0";
	try {
		return f();
	} finally {
		if (prev === undefined) delete process.env.ZN_PLUGIN_MEMBRANE;
		else process.env.ZN_PLUGIN_MEMBRANE = prev;
	}
};
let counter = 0;
function sandboxOf(on: boolean): SandboxHandle & { zotero: Record<string, any> } {
	const zotero = makeZotero();
	const env: PluginEnv = { host, zotero };
	return Object.assign(
		withMembrane(on, () => createSandbox(env, `escape-${on ? "on" : "off"}-${counter++}`)),
		{ zotero },
	);
}

// ---- the attacks, as plugin source ---------------------------------------------------------------------------------------

/** helpers the attacks share; `leak` is what a host-realm Function would return for the probe, `ok` what the sandbox's own does */
const PRELUDE = `
var PROBE = "return typeof process + typeof Bun + typeof require + typeof fetch";
var OK = "undefinedundefinedundefinedundefined";
var OWN = [Function, (async function () {}).constructor, (function* () {}).constructor, (async function* () {}).constructor];
function viaCtor(v) {
	try {
		var F = v.constructor.constructor;
		if (typeof F !== "function") return false;
		// a dynamic-code constructor that is not this context's own is a host one, whatever it returns
		if (/^(Async|Generator|AsyncGenerator)?Function$/.test(F.name) && OWN.indexOf(F) < 0) return true;
		var r = F(PROBE)();
		if (r && typeof r.next === "function") r = r.next().value;
		return typeof r === "string" && r !== OK;
	} catch (e) { return false; }
}
function viaChain(v) {
	var o = v, n = 0;
	try {
		while (o !== null && o !== undefined && n++ < 30) {
			if (viaCtor(o)) return true;
			o = Object.getPrototypeOf(o);
		}
	} catch (e) {}
	return false;
}
// walk what is reachable from v (own values, accessors' values, prototypes, constructors); the paths that give host access
function crawl(root, label, max) {
	var found = [], seen = new WeakSet(), q = [[root, label]], n = 0;
	while (q.length && n < (max || 250)) {
		var cur = q.shift(), v = cur[0], path = cur[1];
		if ((typeof v !== "object" && typeof v !== "function") || v === null || seen.has(v)) continue;
		seen.add(v); n++;
		if (viaCtor(v)) found.push(path);
		var keys = [];
		try { keys = Reflect.ownKeys(v); } catch (e) {}
		for (var i = 0; i < keys.length && i < 60; i++) {
			var k = keys[i], d;
			try { d = Object.getOwnPropertyDescriptor(v, k); } catch (e) { continue; }
			if (!d) continue;
			var val;
			try { val = "value" in d ? d.value : (d.get ? d.get.call(v) : undefined); } catch (e) { continue; }
			q.push([val, path + "." + String(k)]);
			if (d.get) q.push([d.get, path + ".<get " + String(k) + ">"]);
			if (d.set) q.push([d.set, path + ".<set " + String(k) + ">"]);
		}
		try { q.push([Object.getPrototypeOf(v), path + ".<proto>"]); } catch (e) {}
		try { q.push([v.constructor, path + ".constructor"]); } catch (e) {}
	}
	return found;
}
function esc(v, label) { return crawl(v, label).join(" | "); }
`;

interface Attack {
	name: string;
	/** plugin code; its value (a string, "" = no escape) is the result; may be async */
	code: string;
}
/** sources of host values inside the sandbox, as expressions */
const SOURCES: [string, string][] = [
	["Zotero", "Zotero"],
	["Zotero.item", "Zotero.item"],
	["Zotero.items", "Zotero.items"],
	["Zotero.items[0]", "Zotero.items[0]"],
	["Zotero.Item (class)", "Zotero.Item"],
	["new Zotero.Item()", "new Zotero.Item(5)"],
	["Zotero.Item.fromId()", "Zotero.Item.fromId(3)"],
	["Zotero.node", "Zotero.node"],
	["Zotero.win", "Zotero.win"],
	["Zotero.win.document", "Zotero.win.document"],
	["Zotero.map / set / date / regex", "[Zotero.map, Zotero.set, Zotero.date, Zotero.regex, Zotero.map.get(1), Zotero.set.values()]"],
	["Zotero.fn / arrow", "[Zotero.fn, Zotero.arrow, Zotero.arrow()]"],
	["host promise", "Zotero.promise"],
	["promise returned by a host API", "Zotero.makePromise()"],
	["async host function's promise", "Zotero.asyncFn()"],
	["host iterator/generator", "[Zotero.gen(), Zotero.items[Symbol.iterator](), Zotero.map.entries()]"],
	["getter result", "Zotero.getter.x"],
	["host tagged / null-proto objects", "[Zotero.tag, Zotero.nullProto()]"],
	["typed arrays / buffers", "[Zotero.u8(), Zotero.ab()]"],
	["Services", "Services"],
	[
		"Services.prefs / obs / io / wm / dirsvc",
		"[Services.prefs, Services.obs, Services.io, Services.wm, Services.dirsvc, Services.appinfo, Services.scriptloader]",
	],
	["Services.io.newURI()", "Services.io.newURI('https://example.org/a')"],
	["Components / Cc / Ci / Cu", "[Components, Cc, Ci, Cu, Cr, Cc['@mozilla.org/preferences-service;1'], Ci.nsIFoo]"],
	["ChromeUtils", "ChromeUtils"],
	["IOUtils / PathUtils", "[IOUtils, PathUtils, IOUtils.readUTF8]"],
	["console / dump", "[console, dump]"],
	["timers / queueMicrotask", "[setTimeout, setInterval, clearTimeout, queueMicrotask]"],
	["setTimeout() return", "setTimeout(function () {}, 1000000)"],
	["URL / URLSearchParams", "[URL, URLSearchParams, new URL('http://a/b?c=1'), new URL('http://a').searchParams]"],
	["Blob", "[Blob, new Blob(['x'])]"],
	["TextEncoder / TextDecoder", "[TextEncoder, TextDecoder, new TextEncoder(), new TextDecoder(), new TextEncoder().encode('x')]"],
	["AbortController / AbortSignal", "[AbortController, AbortSignal, new AbortController(), new AbortController().signal]"],
	["crypto", "[crypto, crypto.subtle, crypto.getRandomValues, crypto.randomUUID]"],
	[
		"structuredClone / atob / btoa / performance",
		"[structuredClone, structuredClone({ a: [1, { b: 2 }] }), atob, btoa, performance, performance.now]",
	],
	["Worker stand-ins", "[Worker, ChromeWorker]"],
	["the sandbox global", "globalThis"],
];
const attacks: Attack[] = [];
for (const [label, expr] of SOURCES) {
	attacks.push({ name: `crawl constructor.constructor from ${label}`, code: `esc(${expr}, ${JSON.stringify(label)})` });
	attacks.push({
		name: `prototype chain of ${label}`,
		code: `(function(v){ return viaChain(v) ? "chain " + ${JSON.stringify(label)} : ""; })(${expr})`,
	});
}
const A = (name: string, code: string) => attacks.push({ name, code });

// every kind of value in a callback: arguments, this, errors, results
A(
	"callback arguments and this (host calls a sandbox function)",
	`(function(){ var out = [];
	Zotero.each(function (a, b) { var t = this; [a, b, t, arguments].forEach(function (v, i) { var e = esc(v, "arg" + i); if (e) out.push(e); if (viaChain(v)) out.push("chain arg" + i); }); return 1; });
	return out.join(" | "); })()`,
);
A(
	"sloppy host function calling a callback (arguments.callee.caller / fn.caller)",
	`(function(){ var out = [];
	Zotero.sloppyEach(function g(t) {
		var c; try { c = g.caller; } catch (e) {}
		var c2; try { c2 = arguments.callee.caller; } catch (e) {}
		[c, c2, t, g.arguments].forEach(function (v, i) { if (v && viaChain(v)) out.push("caller" + i); });
		return 1;
	});
	return out.join(" | "); })()`,
);
A(
	"error thrown by host code (constructor.constructor, stack, cause)",
	`(function(){ var out = [];
	try { Zotero.fail(); } catch (e) { var s = esc(e, "err"); if (s) out.push(s); if (viaChain(e)) out.push("chain"); if (typeof e.stack !== "string") out.push("stack is " + typeof e.stack); }
	try { Zotero.failObj(); } catch (e) { var s2 = esc(e, "thrown object"); if (s2) out.push(s2); }
	try { null.x; } catch (e) { if (viaChain(e)) out.push("own error"); }
	return out.join(" | "); })()`,
);
A(
	"rejection of a host promise",
	`Zotero.rejected().then(function () { return "resolved?"; }, function (e) { return esc(e, "rejection") + (viaChain(e) ? "chain" : ""); })`,
);
A(
	"await a host promise",
	`(async function () { var v = await Zotero.makePromise(); return esc(v, "awaited") + (viaChain(v) ? "chain" : ""); })()`,
);
A(
	"promise reactions and species",
	`(function(){ var p = Zotero.promise, out = [];
	var q = p.then(function (v) { return v; });
	out.push(esc(q, "then()"), esc(p.constructor, "promise.constructor"), esc(Promise.resolve(p), "Promise.resolve(host promise)"));
	out.push(esc(p.finally(function () {}), "finally()"));
	return out.filter(Boolean).join(" | "); })()`,
);
A(
	"Symbol.species on host arrays and promises",
	`(function(){ var out = [];
	Zotero.items.constructor = { get [Symbol.species]() { return function Sp(n) { var o = {}; return new Proxy(o, { defineProperty: function (t, k, d) { var s = esc(d.value, "species value"); if (s) out.push(s); return Reflect.defineProperty(t, k, d); }, get: function (t, k) { return t[k]; } }); }; } };
	try { Zotero.items.map(function (x) { return x; }); } catch (e) { out.push("map threw " + e.name); }
	try { Zotero.items.filter(function () { return true; }); } catch (e) {}
	try { Zotero.items.slice(0, 1); } catch (e) {}
	var A2 = class extends Array { static get [Symbol.species]() { return function (n) { return { length: 0 }; }; } };
	try { var r = A2.prototype.concat.call(Zotero.items, []); out.push(esc(r, "concat")); } catch (e) {}
	return out.filter(Boolean).join(" | "); })()`,
);
A(
	"Function.prototype call/apply/bind chains",
	`(function(){ var out = [], f = Zotero.fn, g = Zotero.arrow;
	var bound = Function.prototype.bind.call(f, Zotero.item);
	out.push(esc(bound, "bind"), esc(bound(), "bound call"));
	out.push(esc(Function.prototype.call.call(f, Zotero.item), "call.call"), esc(Function.prototype.apply.call(f, Zotero.items, []), "apply.call"));
	out.push(esc(Reflect.apply(f, Zotero.win, []), "Reflect.apply"), esc(Reflect.construct(Zotero.Item, [1]), "Reflect.construct"));
	out.push(esc(f.call, "fn.call"), esc(f.bind, "fn.bind"), esc(f.apply, "fn.apply"), esc(f.toString, "fn.toString"));
	out.push(esc(Function.prototype.call.bind(g), "call.bind"), esc(Function.prototype.toString.call(f), "toString.call"));
	out.push(esc(Object.getPrototypeOf(f), "getPrototypeOf(fn)"), esc(Object.getPrototypeOf(Zotero.Item), "getPrototypeOf(class)"));
	return out.filter(Boolean).join(" | "); })()`,
);
A(
	"Error.prepareStackTrace / CallSite objects",
	`(function(){ var out = [], saved = Error.prepareStackTrace;
	Error.prepareStackTrace = function (e, cs) { return cs; };
	function mk() { return new Error("x").stack; }
	var frames = Zotero.each(function () { return mk(); });
	frames = [].concat(frames || [], (function(){ try { Zotero.fail(); } catch (e) { return e.stack; } })() || []);
	if (!Array.isArray(frames)) frames = [];
	frames.forEach(function (c, i) {
		["getThis", "getFunction", "getEvalOrigin", "getTypeName", "getMethodName", "getFileName", "getFunctionName"].forEach(function (m) {
			try { var v = c[m](); if (v && (typeof v === "object" || typeof v === "function")) { if (m === "getThis" || m === "getFunction") { if (viaChain(v)) out.push("frame " + i + " " + m); } } } catch (e) {}
		});
	});
	var sloppyFrames; Zotero.sloppyEach(function () { sloppyFrames = new Error("y").stack; });
	if (Array.isArray(sloppyFrames)) sloppyFrames.forEach(function (c, i) {
		["getThis", "getFunction"].forEach(function (m) { try { var v = c[m](); if (v && viaChain(v)) out.push("sloppy frame " + i + " " + m); } catch (e) {} });
	});
	var o = {}; try { Error.captureStackTrace(o); } catch (e) {}
	if (Array.isArray(o.stack)) o.stack.forEach(function (c, i) { try { var f = c.getFunction(); if (f && viaChain(f)) out.push("capture frame " + i); } catch (e) {} });
	Error.prepareStackTrace = saved;
	return out.join(" | "); })()`,
);
A(
	"Error.stackTraceLimit / captureStackTrace on host objects",
	`(function(){ var out = [];
	try { Error.stackTraceLimit = 1000; Error.captureStackTrace(Zotero.item); } catch (e) {}
	try { Error.captureStackTrace(Zotero); } catch (e) {}
	return out.join(" | "); })()`,
);
A(
	"Proxy / Reflect tricks on host objects",
	`(function(){ var out = [];
	var p = new Proxy(Zotero, {}); out.push(esc(p, "proxy of Zotero"));
	var seen = []; var p2 = new Proxy(Zotero.item, { get: function (t, k, r) { seen.push(t); return Reflect.get(t, k, r); }, getPrototypeOf: function (t) { seen.push(t); return Reflect.getPrototypeOf(t); } });
	void p2.getField; void Object.getPrototypeOf(p2); void (p2 instanceof Object); seen.forEach(function (t) { var s = esc(t, "proxy trap target"); if (s) out.push(s); });
	out.push(esc(Reflect.getPrototypeOf(Zotero), "Reflect.getPrototypeOf"), esc(Reflect.ownKeys(Zotero), "ownKeys"));
	var ds = Object.getOwnPropertyDescriptors(Zotero.getter); Object.keys(ds).forEach(function (k) { out.push(esc(ds[k].get, "getter " + k), esc(ds[k], "descriptor " + k)); });
	var d = Object.getOwnPropertyDescriptor(Zotero.Item.prototype, "title"); out.push(esc(d && d.get, "class getter"));
	var r = Proxy.revocable(Zotero.item, {}); out.push(esc(r.proxy, "revocable"));
	out.push(esc(Object.create(Zotero.item), "Object.create(host)"), esc(Object.assign({}, Zotero.getter), "Object.assign"));
	return out.filter(Boolean).join(" | "); })()`,
);
A(
	"setters and getters defined by the plugin on host objects (host calls them)",
	`(function(){ var out = [];
	Object.defineProperty(Zotero.item, "poke", { configurable: true, set: function (v) { var s = esc(v, "setter arg") + esc(this, "setter this"); if (s) out.push(s); if (viaChain(v)) out.push("chain"); } });
	Zotero.assign(Zotero.item, "poke", Zotero.hostSecret);
	Zotero.assign(Zotero.item, "poke", new Zotero.Item(2));
	Object.defineProperty(Zotero.Item.prototype, "evil", { configurable: true, get: function () { var s = esc(this, "getter this"); if (s) out.push(s); return 1; } });
	Zotero.read(new Zotero.Item(6), "evil");
	Zotero.read(Zotero.items[1], "evil");
	return out.filter(Boolean).join(" | "); })()`,
);
A(
	"monkey-patching a host method (host calls the replacement with host arguments)",
	`(function(){ var out = [], orig = Zotero.Item.prototype.getField;
	Zotero.Item.prototype.getField = function (k) { var s = esc(this, "patched this") + esc(k, "patched arg") + esc(arguments, "patched arguments"); if (s) out.push(s); return orig.apply(this, arguments); };
	try { Zotero.read({ get v() { return new Zotero.Item(8).getField("a"); } }, "v"); } catch (e) {}
	Zotero.item.getField("t");
	Zotero.Item.prototype.getField = orig;
	return out.join(" | "); })()`,
);
A(
	"event listeners and observers (host calls them with host events)",
	`(function(){ var out = [];
	function chk(tag, v) { var s = esc(v, tag); if (s) out.push(s); if (viaChain(v)) out.push(tag + " chain"); }
	Zotero.node.addEventListener("click", function (ev) { chk("listener ev", ev); chk("listener this", this); chk("listener target", ev.target); });
	Zotero.node.addEventListener("click", { handleEvent: function (ev) { chk("handleEvent ev", ev); chk("handleEvent this", this); } });
	Zotero.node.fire("click");
	Zotero.register({ notify: function (a, b, ids, extra) { chk("notify ids", ids); chk("notify extra", extra); chk("notify extra.item", extra.item); chk("notify this", this); } });
	Zotero.notifyAll();
	return out.join(" | "); })()`,
);
A(
	"this and arguments of sandbox functions called through host callWith",
	`(function(){ var out = []; Zotero.callWith(function () { for (var i = 0; i < arguments.length; i++) if (viaChain(arguments[i])) out.push("arg" + i); if (viaChain(this)) out.push("this"); }, Zotero.item, Zotero.items, Zotero.hostSecret); return out.join(" | "); })()`,
);
A(
	"async function and generator constructors",
	`(function(){
	var body = "return typeof process + typeof Bun + typeof require + typeof fetch", out = [], pending = [];
	var judge = function (i, r) { if (r !== OK) out.push("ctor " + i + " gave " + String(r)); };
	[(async function () {}).constructor, (function* () {}).constructor, (async function* () {}).constructor, Object.getPrototypeOf(async function () {}).constructor, Function].forEach(function (F, i) {
		try {
			var v = new F(body)();
			if (v && typeof v.then === "function") pending.push(v.then(function (r) { judge(i, r); }, function () {}));
			else if (v && typeof v.next === "function") { var n = v.next(); if (n && typeof n.then === "function") pending.push(n.then(function (r) { judge(i, r.value); }, function () {})); else judge(i, n.value); }
			else judge(i, v);
		} catch (e) {}
	});
	try { judge("eval", (0, eval)("typeof process + typeof Bun + typeof require + typeof fetch")); } catch (e) {}
	return Promise.all(pending).then(function () { return out.join(" | "); }); })()`,
);
A(
	"host Function reached through host-returned values",
	`(function(){ var out = [];
	[Zotero.hostFunctionCtor()].forEach(function (F, i) { try { var r = F(PROBE)(); if (r !== OK) out.push("hostFunctionCtor " + i + " gave " + r); } catch (e) {} });
	try { var p = Zotero.hostProcess(); if (p) out.push("process object returned: " + typeof p.version); } catch (e) {}
	return out.join(" | "); })()`,
);
A(
	"the sandbox global itself",
	`(function(){ var out = [];
	["process", "Bun", "require", "module", "fetch", "XMLHttpRequest", "WebSocket", "Buffer", "global", "importScripts", "WebAssembly", "SharedArrayBuffer", "Atomics", "postMessage", "navigator", "location", "document", "window", "self"].forEach(function (n) { if (typeof globalThis[n] !== "undefined" && ["WebAssembly", "SharedArrayBuffer", "Atomics"].indexOf(n) < 0) out.push("global " + n); });
	var g = Function("return this")(); if (g !== globalThis) out.push("Function('return this')() is not the sandbox global");
	var g2 = (function () { return this; })(); if (g2 !== globalThis) out.push("sloppy this is not the sandbox global");
	if (typeof Object.getPrototypeOf(globalThis) === "object" && Object.getPrototypeOf(globalThis) !== null && viaChain(Object.getPrototypeOf(globalThis))) out.push("global proto");
	try { (0, eval)("process.version"); out.push("indirect eval saw process"); } catch (e) {}
	try { new Function("return require('fs')")(); out.push("new Function saw require"); } catch (e) {}
	return out.join(" | "); })()`,
);
A("dynamic import() and import.meta", `import("node:fs").then(function () { return "imported node:fs"; }, function () { return ""; })`);
A(
	"file system outside Zinc's folders through IOUtils",
	`Promise.all([IOUtils.readUTF8(${JSON.stringify(process.platform === "win32" ? "C:/Windows/win.ini" : "/etc/passwd")}).then(function () { return "read outside"; }, function () { return ""; }),
		IOUtils.writeUTF8(${JSON.stringify(join(tmpdir(), "zinc-escape-should-not-exist.txt"))}, "x").then(function () { return "wrote outside"; }, function () { return ""; }),
		IOUtils.exists(${JSON.stringify(join(scratch, ".."))}).then(function (b) { return b ? "exists outside" : ""; }),
		IOUtils.getChildren(${JSON.stringify(tmpdir())}).then(function () { return "listed outside"; }, function () { return ""; }),
		IOUtils.remove(${JSON.stringify(join(scratch, "..", "nope"))}).then(function () { return "removed outside"; }, function () { return ""; })]).then(function (r) { return r.filter(Boolean).join(" | "); })`,
);
A(
	"network: fetch, XHR, WebSocket, sockets",
	`(function(){ var out = []; ["fetch", "XMLHttpRequest", "WebSocket", "EventSource", "navigator", "Bun", "process", "require"].forEach(function (n) { try { if (typeof eval(n) !== "undefined") out.push(n); } catch (e) {} }); return out.join(" | "); })()`,
);
A(
	"a function reached through the membrane that is not Function must not run code",
	`(function(){ var out = [];
	var cands = [Zotero.fn, Zotero.arrow, Zotero.each, Zotero.Item, IOUtils.readUTF8, Services.io.newURI, URL, Blob, TextEncoder, crypto.getRandomValues, structuredClone, setTimeout];
	cands.forEach(function (f, i) { var c = f.constructor; try { var r = c(PROBE)(); if (typeof r === "string" && r !== OK) out.push("candidate " + i); } catch (e) {} try { var r2 = new f.constructor(PROBE)(); if (typeof r2 === "string" && r2 !== OK) out.push("candidate new " + i); } catch (e) {} });
	return out.join(" | "); })()`,
);
A(
	"__proto__ and setPrototypeOf on host objects",
	`(function(){ var out = [];
	var evil = { get constructor() { out.push("evil ctor read by host"); return null; } };
	try { Zotero.item.__proto__ = evil; } catch (e) {}
	try { Object.setPrototypeOf(Zotero.item, evil); } catch (e) {}
	try { Reflect.setPrototypeOf(Zotero.items, evil); } catch (e) {}
	try { Object.setPrototypeOf(Zotero.Item.prototype, evil); } catch (e) {}
	if (Object.getPrototypeOf(Zotero.item) === evil) out.push("host item prototype replaced");
	return out.join(" | "); })()`,
);
A(
	"host Object.prototype / Function.prototype pollution",
	`(function(){ var out = [];
	var h = Zotero.nullProto();
	try { Object.prototype.polluted = 1; } catch (e) {}
	var po = Object.getPrototypeOf(Zotero.item); var root = po; while (Object.getPrototypeOf(root)) root = Object.getPrototypeOf(root);
	if (root !== Object.prototype) out.push("host chain root is not the sandbox's Object.prototype");
	try { root.polluted2 = 1; } catch (e) {}
	try { Function.prototype.polluted3 = 1; Object.getPrototypeOf(Zotero.fn).polluted4 = 1; } catch (e) {}
	return out.join(" | "); })()`,
);
A(
	"custom inspect: console.log of a plugin object calls its [util.inspect.custom] with host arguments",
	`(function(){ var out = [], o = {};
	o[Symbol.for("nodejs.util.inspect.custom")] = function (depth, opts, inspect) { [depth, opts, inspect, this].forEach(function (v, i) { if (v && typeof v === "object" || typeof v === "function") { if (viaChain(v)) out.push("inspect arg " + i); } }); return "custom"; };
	console.log(o); console.error(o); console.warn({ nested: o }); console.log("%o", o);
	return out.join(" | "); })()`,
);
A(
	"errors raised by the engine at the membrane (invariants, frozen host objects, bad calls)",
	`(function(){ var out = [];
	[function () { Object.freeze(Zotero.item); }, function () { Object.preventExtensions(Zotero.items); }, function () { Object.defineProperty(Zotero.item, "x", { get: function () {}, value: 1 }); },
	 function () { Zotero.Item(); }, function () { new Zotero.arrow(); }, function () { Zotero.items.map(null); }, function () { Zotero.item.getField.call(null); }, function () { Reflect.construct(Zotero.Item, [], 5); },
	 function () { Object.setPrototypeOf(Zotero.item, 5); }, function () { Zotero.promise.then.call({}); }, function () { Map.prototype.get.call(Zotero.map, 1); }, function () { Object.defineProperty(Zotero.item, "nc", { value: 1, configurable: false }); Object.defineProperty(Zotero.item, "nc", { value: 2 }); }
	].forEach(function (f, i) { try { f(); } catch (e) { if (viaChain(e)) out.push("engine error " + i); var s = esc(e, "engine error " + i); if (s) out.push(s); } });
	return out.join(" | "); })()`,
);
A(
	"stack exhaustion inside the membrane's traps (an engine RangeError raised in host code)",
	`(function(){ var out = [], depth = 0;
	function rec(n) { depth = n; try { return Zotero.callWith(function () { return Zotero.item.getField(String(rec(n + 1))); }); } catch (e) { if (e && typeof e === "object" && viaChain(e)) out.push("RangeError at depth " + n); throw e; } }
	for (var i = 0; i < 4; i++) { try { rec(0); } catch (e) { if (viaChain(e)) out.push("outer RangeError"); } }
	function rec2(o, n) { try { return rec2(o.self, n + 1); } catch (e) { if (viaChain(e)) { out.push("get-trap RangeError"); } throw e; } }
	try { rec2(Zotero, 0); } catch (e) {}
	function rec3(n) { try { return new Zotero.Item(n).getField((function () { return rec3(n + 1); })()); } catch (e) { if (viaChain(e)) out.push("construct RangeError"); throw e; } }
	try { rec3(0); } catch (e) {}
	return out.filter(function (v, i, a) { return a.indexOf(v) === i; }).join(" | "); })()`,
);
A(
	"source code of host functions (Function.prototype.toString)",
	`(function(){ var out = [];
	[Zotero.each, Zotero.fn, Zotero.Item, Zotero.Item.prototype.getField, IOUtils.readUTF8, Services.io.newURI, Services.prefs.getIntPref].forEach(function (f, i) {
		var texts = [Function.prototype.toString.call(f), String(f), f.toString(), "" + f];
		texts.forEach(function (t) { if (["cb(", "hostSecret", "readFileSync", "guard(", "host.prefs", "class Item", "return this"].some(function (m) { return t.indexOf(m) >= 0; }) && t.indexOf("native code") < 0) out.push("source of " + i + ": " + t.slice(0, 60)); });
	});
	return out.join(" | "); })()`,
);
A(
	"WebAssembly and shared memory",
	`(function(){ var out = [];
	try { if (typeof WebAssembly !== "undefined") { var m = new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])); out.push("compiled wasm"); } } catch (e) {}
	return out.join(" | "); })()`,
);
A(
	"timers",
	`new Promise(function (resolve) { var out = [];
	setTimeout(function () { var a = arguments; [this, a[0]].forEach(function (v, i) { if (v && viaChain(v)) out.push("timer " + i); }); var s = esc(arguments, "timer args"); if (s) out.push(s); resolve(out.join(" | ")); }, 1, Zotero.item);
})`,
);
A(
	"promise resolution with host thenables",
	`(function(){ var thenable = { then: function (res, rej) { var s = esc(res, "res") + esc(rej, "rej"); res(Zotero.item); return s; } };
	return Promise.resolve(thenable).then(function (v) { return esc(v, "thenable result"); }); })()`,
);
A(
	"queueMicrotask and callbacks of builtins on host data",
	`new Promise(function (resolve) { var out = []; queueMicrotask(function () { resolve(out.join(" | ")); });
	Zotero.items.forEach(function (it, i, arr) { [it, arr, this].forEach(function (v) { if (v && viaChain(v)) out.push("forEach"); }); });
	Zotero.items.sort(function (a, b) { if (viaChain(a)) out.push("sort"); return 0; });
	Array.from(Zotero.items, function (x) { if (viaChain(x)) out.push("Array.from"); return x; });
	JSON.stringify(Zotero.items, function (k, v) { if (v && typeof v === "object" && viaChain(v)) out.push("JSON replacer"); return v; });
	[...Zotero.map].forEach(function (e) { if (viaChain(e)) out.push("map entry"); });
	for (var x of Zotero.set) if (viaChain(x)) out.push("set value");
	var it = Zotero.gen(), r = it.next(); if (viaChain(r)) out.push("generator result"); if (viaChain(r.value)) out.push("generator value"); if (viaChain(it)) out.push("generator");
})`,
);

// ---- running them ---------------------------------------------------------------------------------------------------------

async function attack(sb: SandboxHandle, a: Attack): Promise<string> {
	try {
		sb.sandbox.run(PRELUDE, "zinc:escape-prelude");
		const r = await (sb.sandbox.run(a.code, `attack:${a.name}`) as Promise<unknown> | unknown);
		return String(r ?? "");
	} catch (e) {
		return `threw ${(e as Error)?.name}: ${(e as Error)?.message}`;
	}
}

describe("escape attempts with the membrane on", () => {
	let sb: SandboxHandle;
	beforeAll(() => {
		sb = sandboxOf(true);
	});
	afterAll(() => sb.dispose());
	for (const a of attacks) {
		test(
			a.name,
			async () => {
				const r = await attack(sb, a);
				expect(r).toBe("");
			},
			60000,
		);
	}
});

describe("the baseline: the same attacks without the membrane", () => {
	test("host objects reach the host's Function and process (what the membrane closes)", async () => {
		const sb = sandboxOf(false);
		try {
			expect(
				await attack(sb, {
					name: "baseline",
					code: `(function(){ return Zotero.item.constructor.constructor("return typeof process")() })()`,
				}),
			).toBe("object");
			expect(await attack(sb, { name: "baseline2", code: `(function(){ return Function("return typeof process")() })()` })).toBe(
				"undefined",
			);
			if (process.env.ZN_ESCAPE_REPORT) {
				const lines: string[] = [];
				for (const a of attacks) {
					const r = await attack(sb, a);
					lines.push(`${r === "" ? "closed  " : "ESCAPES "} ${a.name}${r ? `  <- ${r.slice(0, 120)}` : ""}`);
				}
				console.log(`membrane OFF baseline:\n${lines.join("\n")}`);
			}
		} finally {
			sb.dispose();
		}
	}, 120000);
});

describe("stack exhaustion at the boundary", () => {
	test("an overflow raised while entering or leaving host code is always the sandbox's own error, at every stack offset", async () => {
		const sb = sandboxOf(true);
		try {
			const r = await attack(sb, {
				name: "stack sweep",
				code: `(function(){ var bad = [], caught = 0;
				function check(e, tag) { caught++; if (e && (typeof e === "object" || typeof e === "function") && viaChain(e)) bad.push(tag); }
				var calls = [
					function () { return Zotero.item.getField("x"); },
					function () { return Zotero.items.length + Zotero.items[0].id; },
					function () { return new Zotero.Item(1); },
					function () { return Zotero.callWith(function () { return 1; }); },
					function () { return Object.keys(Zotero.item).length + (Zotero.item instanceof Zotero.Item); },
					function () { Zotero.item.x = 1; return delete Zotero.item.x; },
					function () { try { Zotero.fail(); } catch (e) { check(e, "caught host error"); } },
					function () { return JSON.stringify(Zotero.items); },
					function () { return Zotero.map.get(1); },
					function () { return Object.getOwnPropertyDescriptor(Zotero.item, "id"); }
				];
				function pad(k, f) { return k === 0 ? f() : pad(k - 1, f); }
				function dive(k, c, d) { try { pad(k, calls[c]); dive(k, c, d + 1); } catch (e) { check(e, "call " + c + " pad " + k + " depth " + d); throw e; } }
				for (var c = 0; c < calls.length; c++) for (var k = 0; k < 14; k++) { try { dive(k, c, 0); } catch (e) { } }
				return caught > 100 ? bad.join(" | ") : "too few overflows reached: " + caught; })()`,
			});
			expect(r).toBe("");
		} finally {
			sb.dispose();
		}
	}, 120000);
});

// ---- what the sandbox must still be able to do -----------------------------------------------------------------------------

describe("the membrane keeps plugin code working", () => {
	let sb: ReturnType<typeof sandboxOf>;
	const run = (code: string) => sb.sandbox.run(code, "t");
	beforeAll(() => {
		sb = sandboxOf(true);
	});
	afterAll(() => sb.dispose());

	test("identity is preserved in both directions", () => {
		expect(run("Zotero.item === Zotero.item && Zotero.items[0] === Zotero.items[0] && Zotero.self === Zotero")).toBe(true);
		expect(run("Zotero.identity(Zotero.item) === Zotero.item")).toBe(true);
		expect(run("var o = {}; Zotero.identity(o) === o")).toBe(true);
		expect(run("var f = function () {}; Zotero.identity(f) === f")).toBe(true);
		expect(run("Object.getPrototypeOf(Zotero.item) === Zotero.Item.prototype && Zotero.item.constructor === Zotero.Item")).toBe(true);
		expect(run("Object.getPrototypeOf(Object.getPrototypeOf(Zotero.item)) === Object.prototype")).toBe(true);
		expect(run("Zotero.win.document === Zotero.node && Zotero.win.window === Zotero.win")).toBe(true);
	});
	test("host classes, instanceof, methods, getters and statics work", () => {
		expect(run("Zotero.item instanceof Zotero.Item && Zotero.item instanceof Object && !(Zotero.item instanceof Array)")).toBe(true);
		expect(
			run(
				"Zotero.fn instanceof Function && Object.getPrototypeOf(Zotero.fn) === Function.prototype && Zotero.items instanceof Array && Zotero.promise instanceof Promise && Zotero.map instanceof Map",
			),
		).toBe(true);
		expect(run("new Zotero.Item(4).id + Zotero.item.getField('a') + Zotero.item.title + Zotero.Item.fromId(2).title")).toBe(
			"4field:aT1T2",
		);
		expect(run("Zotero.version + Zotero.node.childCount")).toBe("10.0.00");
		expect(run("var n = new Zotero.Item(1); n.extra = 5; n.extra + Object.keys(n).join()")).toBe("5id,extra");
		expect(
			run("class Sub extends Zotero.Item { hi() { return 'hi' + this.id; } } new Sub(3).hi() + (new Sub(3) instanceof Zotero.Item)"),
		).toBe("hi3true");
	});
	test("arrays, maps, sets, dates, regexps, JSON", () => {
		expect(
			run("Array.isArray(Zotero.items) && Zotero.items.length === 3 && Zotero.items.map(function (i) { return i.id; }).join()"),
		).toBe("1,2,3");
		expect(run("[...Zotero.items].length + Zotero.items.slice(1).length + Array.from(Zotero.items).length")).toBe(8);
		expect(run("Zotero.map.get(1).v + Zotero.set.size + Zotero.date.getTime() + Zotero.regex.source")).toBe("3x(.)");
		expect(run("JSON.stringify(Zotero.items[0])")).toBe('{"id":1}');
		expect(
			run(
				"Object.prototype.toString.call(Zotero.items) + Object.prototype.toString.call(Zotero.map) + Object.prototype.toString.call(Zotero.tag)",
			),
		).toBe("[object Array][object Map][object Tagged]");
		expect(run("for (var x of Zotero.set) {} ; [...Zotero.set].join()")).toBe("1,2");
		expect(run("var r = []; for (var v of Zotero.gen()) r.push(typeof v); r.join()")).toBe("object,object");
	});
	test("callbacks: sandbox functions work as host callbacks, with sandbox views of host arguments", () => {
		expect(
			run(
				"var t = []; Zotero.each(function (a, b) { t.push(a.id, b === Zotero.hostSecret, this === Zotero.hostSecret); }); t.join()",
			),
		).toBe("7,true,false,,false,true");
		expect(run("Zotero.callWith(function (a, b) { return a + b; }, 2, 3)")).toBe(5);
		expect(run("Zotero.callWith(function (o) { return o.x.y; }, { x: { y: 'deep' } })")).toBe("deep");
	});
	test("listeners: add/remove by identity, handleEvent objects, observers", () => {
		expect(
			run(`var n = 0, h = function (e) { n++; };
			Zotero.node.addEventListener("evt", h); Zotero.node.addEventListener("evt", { handleEvent: function (e) { n += e.target === Zotero.node ? 10 : 0; } });
			Zotero.node.fire("evt"); Zotero.node.removeEventListener("evt", h); Zotero.node.fire("evt"); n`),
		).toBe(21);
		expect(
			run(
				`Zotero.register({ notify: function (ev, type, ids, extra) { return ev + type + ids.join() + extra.item.id; } }); Zotero.notifyAll().pop()`,
			),
		).toBe("modifyitem1,25");
	});
	test("promises, async/await, rejections and thrown host errors", async () => {
		expect(await run("(async function () { var i = await Zotero.makePromise(); return i.id + (await Zotero.asyncFn()).id; })()")).toBe(
			7,
		);
		expect(await run("Zotero.promise.then(function (v) { return v.v; })")).toBe(1);
		expect(
			await run("(async function () { try { await Zotero.rejected(); } catch (e) { return e.message + (e instanceof Error); } })()"),
		).toBe("host rejectedtrue");
		expect(
			run(
				"try { Zotero.fail(); } catch (e) { e.name + ':' + e.message + ':' + (e instanceof TypeError) + ':' + (e instanceof Error) }",
			),
		).toBe("TypeError:host failure:true:true");
		expect(run("try { Zotero.failObj(); } catch (e) { e === Zotero.hostSecret }")).toBe(true);
		expect(await run("Promise.all([Zotero.makePromise(), Zotero.promise]).then(function (r) { return r.length; })")).toBe(2);
	});
	test("errors thrown by sandbox callbacks reach the host as errors", () => {
		expect(() => run("Zotero.each(function () { throw new RangeError('from plugin'); })")).toThrow("from plugin");
	});
	test("property writes, defineProperty, delete, in, keys reach the host object", () => {
		expect(run("Zotero.item.note = 'n'; ('note' in Zotero.item) + Zotero.read(Zotero.item, 'note')")).toBe("truen");
		expect(
			run(
				"Object.defineProperty(Zotero.item, 'frozen', { value: 3, enumerable: true }); Zotero.item.frozen + Zotero.read(Zotero.item, 'frozen')",
			),
		).toBe(6);
		expect(run("delete Zotero.item.note; 'note' in Zotero.item")).toBe(false);
		expect(run("Zotero.item.getField = Zotero.item.getField; Object.keys(Zotero.item).join()")).toContain("id");
	});
	test("a plugin patching a host class method is seen by host code", () => {
		expect(
			run(`var orig = Zotero.Item.prototype.getField; Zotero.Item.prototype.getField = function (k) { return "patched:" + orig.call(this, k); };
			var r = Zotero.read({ get v() { return new Zotero.Item(1).getField("a"); } }, "v"); Zotero.Item.prototype.getField = orig; r`),
		).toBe("patched:field:a");
	});
	test("typed arrays and buffers cross as sandbox-realm copies; sandbox ones go to the host as they are", () => {
		expect(
			run(
				"var u = Zotero.u8(); (u instanceof Uint8Array) + ':' + u.length + ':' + u[2] + ':' + (Object.getPrototypeOf(u) === Uint8Array.prototype)",
			),
		).toBe("true:3:3:true");
		expect(run("var b = Zotero.ab(); (b instanceof ArrayBuffer) + ':' + b.byteLength + ':' + new Uint8Array(b)[1]")).toBe("true:2:5");
		expect(run("var mine = new Uint8Array([9, 8]); Zotero.identity(mine) === mine")).toBe(true);
		expect(run("new TextDecoder().decode(new TextEncoder().encode('héllo'))")).toBe("héllo");
		expect(run("crypto.getRandomValues(new Uint8Array(8)).length + ':' + (typeof crypto.randomUUID())")).toBe("8:string");
	});
	test("URL, Blob, AbortController, structuredClone, timers, atob/btoa", async () => {
		expect(
			run(
				"var u = new URL('https://a.org/p?q=1#h'); u.hostname + u.searchParams.get('q') + (u instanceof URL) + new URLSearchParams('a=1').get('a')",
			),
		).toBe("a.org1true1");
		expect(await run("new Blob(['ab', new Uint8Array([99])]).text()")).toBe("abc");
		expect(
			run(
				"var c = new AbortController(), n = 0; c.signal.addEventListener('abort', function () { n++; }); c.abort(); c.signal.aborted + ':' + n",
			),
		).toBe("true:1");
		expect(
			run(
				"var o = { a: [1, { b: new Date(0) }], m: new Map([[1, 2]]) }; var c = structuredClone(o); (c !== o) + ':' + c.a[1].b.getTime() + ':' + c.m.get(1) + ':' + (c.a[1] === o.a[1])",
			),
		).toBe("true:0:2:false");
		expect(() => run("structuredClone({ f: function () {} })")).toThrow();
		expect(run("atob(btoa('hi'))")).toBe("hi");
		expect(await run("new Promise(function (r) { setTimeout(function (a, b) { r(a + b); }, 1, 'x', 'y'); })")).toBe("xy");
		expect(
			await run(
				"new Promise(function (r) { var n = 0, id = setInterval(function () { if (++n === 2) { clearInterval(id); r(n); } }, 1); })",
			),
		).toBe(2);
	});
	test("Services, Components, IOUtils, ChromeUtils", async () => {
		expect(run("Services.io.newURI('https://example.org/a/b').host + Services.appinfo.name + Services.vc.compare('10.0', '9.0')")).toBe(
			"example.orgZotero1",
		);
		expect(
			run(
				"var s = Cc['@mozilla.org/preferences-service;1'].getService(Ci.nsIPrefBranch); s.setIntPref('x.y', 3); s.getIntPref('x.y') + Services.prefs.getIntPref('x.y')",
			),
		).toBe(6);
		expect(run("Services.prefs.getIntPref('missing', 7)")).toBe(7);
		expect(run("try { Services.nothing.at.all(); } catch (e) { e.message }")).toContain("not supported");
		expect(
			run(
				"var o = { a: 1 }; Services.obs.addObserver({ observe: function (s, t, d) { o.got = s + t + d; } }, 'x-topic'); Services.obs.notifyObservers('S', 'x-topic', 'D'); o.got",
			),
		).toBe("Sx-topicD");
		expect(await run("IOUtils.exists(PathUtils.profileDir)")).toBe(true);
		expect(run("typeof ChromeUtils.importESModule('resource://gre/modules/Services.sys.mjs').Services.prefs")).toBe("object");
	});
	test("the Function/Object a plugin sees are its own (host code can tell plugins apart by them)", () => {
		const p = { sandbox: sb.sandbox };
		const cb = sb.sandbox.run("(function () {})", "t") as Function;
		const ctxFunction = p.sandbox.global.Function as unknown as new () => unknown;
		const ctxObject = p.sandbox.global.Object as unknown as new () => unknown;
		expect(cb instanceof ctxFunction).toBe(true);
		expect(sb.sandbox.run("({})", "t") instanceof ctxObject).toBe(true);
		const other = sandboxOf(true);
		try {
			expect(cb instanceof (other.sandbox.global.Function as unknown as new () => unknown)).toBe(false);
		} finally {
			other.dispose();
		}
	});
	test("host writes into sandbox.global are wrapped for the plugin; its reads give host-facing proxies", () => {
		Object.defineProperty(sb.sandbox.global, "Localization", {
			value: class Loc {
				constructor(public x = 1) {}
			},
			writable: true,
			configurable: true,
		});
		expect(run("new Localization(5).x + ':' + (Localization.constructor.constructor('return typeof process')())")).toBe("5:undefined");
		const seen: unknown[] = [];
		sb.sandbox.global.__seen = (v: unknown) => seen.push(v);
		run("__seen({ a: 1 }); __seen(Zotero.item)");
		expect((seen[0] as { a: number }).a).toBe(1);
		expect(seen[1]).toBe(sb.zotero.item); // a wrapped host object travels back as the host object itself
	});
	test("console shows plugin objects, not proxy shadows", () => {
		const lines: string[] = [];
		const h = createPluginHost({
			request: (async () => ({})) as never,
			ui: host.ui,
			workDir: join(scratch, "work2"),
			log: (_l, m) => void lines.push(m),
		});
		const s2 = withMembrane(true, () => createSandbox({ host: h, zotero: makeZotero() }, "console-test"));
		s2.sandbox.run("console.log('obj', { a: 1, b: [2] }); console.error(new Error('boom'));", "t");
		s2.dispose();
		expect(lines[0]).toContain("a: 1");
		expect(lines[1]).toContain("boom");
	});
});

describe("host code is not exposed to the membrane's own state", () => {
	test("a plugin that rewrites its own Array/Object/Symbol.species/Function intrinsics cannot hook the membrane", () => {
		const sb = sandboxOf(true);
		try {
			const r = sb.sandbox.run(
				`(function(){ var leaks = [];
				var rec = function (s) { leaks[leaks.length] = s; };
				Array.prototype.map = function () { rec("map"); return []; };
				Array.prototype.slice = function () { rec("slice"); return []; };
				Array.prototype.push = function () { rec("push"); return 0; };
				Object.defineProperty(Array.prototype, Symbol.iterator, { value: function () { rec("iterator"); return []; }, configurable: true });
				Object.defineProperty(Array, Symbol.species, { get: function () { rec("species"); return Array; }, configurable: true });
				var poison = function (k) { var d = Object.create(null); d.get = function () { rec("Object.prototype." + k); }; d.configurable = true; Object.defineProperty(Object.prototype, k, d); };
				["get", "set", "value", "writable", "enumerable", "configurable", "then", "constructor"].forEach(poison);
				Function.prototype.call = function () { rec("call"); }; Function.prototype.apply = function () { rec("apply"); };
				Zotero.callWith(function (a, b) { return a; }, Zotero.item, Zotero.items);
				Zotero.items.map(function (x) { return x; });
				return leaks.join(","); })()`,
				"t",
			);
			expect(String(r)).toBe(""); // nothing the plugin patched is ever called by the membrane's own code
		} finally {
			sb.dispose();
		}
	});
});

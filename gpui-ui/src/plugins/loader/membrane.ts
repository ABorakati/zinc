// A two-sided membrane between Zinc's realm (the host) and a plugin's node:vm context (the sandbox).
//
// Why: a node:vm context has its own builtins, but every host object that crosses into it (the Zotero layer, DOM nodes, Services,
// promises and errors from host code) carries the host's prototype chain, so `x.constructor.constructor("return process")()`
// reaches the host's Function. The membrane makes sure plugin code never holds a host-realm object:
//
//   host -> sandbox (wrapIn):  every host object or function becomes a Proxy whose prototype chain, `constructor` and function
//                              behaviour resolve to the sandbox's own intrinsics (Object, Function, Array, ... of the context).
//                              Host values it returns are wrapped in turn; sandbox values passed to it are unwrapped.
//   sandbox -> host (wrapOut): every sandbox object or function handed to host code (callbacks, listeners, option bags) becomes a
//                              Proxy that wraps host-realm arguments and `this` before the sandbox function sees them, so a
//                              callback receives sandbox views, never raw host objects.
//
// Identity is kept with WeakMaps (a === a, DOM node identity, listener add/remove), a wrapped object unwraps to itself when it
// travels back, and typed arrays/ArrayBuffers are copied into the context (host -> sandbox) or passed as they are (sandbox -> host).
//
// Proxies have a *shadow* target made in the sandbox (never the real object), so Proxy invariants (non-configurable properties,
// non-writable data) cannot force a raw value through, and every trap is implemented: none falls through to a host target.
// All membrane code uses pristine host intrinsics captured at load and never calls a method of a sandbox-controlled object
// (no .map/.slice/spread on arguments) so a plugin that patches its own Array.prototype or Symbol.species cannot hook it.
import { types } from "node:util";

export interface Membrane {
	readonly enabled: boolean;
	/** a host value as the sandbox sees it (sandbox values pass through) */
	toCtx<T>(v: T): T;
	/** a sandbox value as host code sees it (host values pass through) */
	toHost<T>(v: T): T;
	/** the underlying object of either kind of proxy (for logging); other values unchanged */
	raw<T>(v: T): T;
}

export const passthroughMembrane: Membrane = { enabled: false, toCtx: (v) => v, toHost: (v) => v, raw: (v) => v };

type Obj = object;
const isObj = (v: unknown): v is Obj => (typeof v === "object" && v !== null) || typeof v === "function";

// pristine host intrinsics (captured before any plugin code can run)
const apply = Reflect.apply;
const construct = Reflect.construct;
const getProto = Reflect.getPrototypeOf;
const gopd = Reflect.getOwnPropertyDescriptor;
const defProp = Reflect.defineProperty;
const ownKeys = Reflect.ownKeys;
const hasOwn = Object.hasOwn;
const isView = ArrayBuffer.isView;
const isArray = Array.isArray;
const isProxy = types.isProxy;
const taTagGetter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag)!.get as () =>
	string | undefined;
const abByteLength = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, "byteLength")!.get as () => number;
const hostObjectProto = Object.prototype;
const fnToString = Function.prototype.toString;
/** host objects no API of Zinc's should hand a plugin; if one does by mistake the plugin gets `undefined` instead (defence in depth) */
const denied = new Set<unknown>([process, globalThis, (globalThis as { Bun?: unknown }).Bun].filter((v) => v !== undefined));
const WeakMapCtor = WeakMap;
const wmGet = WeakMap.prototype.get;
const wmSet = WeakMap.prototype.set;

// small wrappers so membrane code never goes through a (possibly patched) prototype of its own maps
class Weak<K extends object, V> {
	private m = new WeakMapCtor<K, V>();
	get = (k: K): V | undefined => apply(wmGet, this.m, [k]);
	set = (k: K, v: V): void => void apply(wmSet, this.m, [k, v]);
}
/** evaluates source in the context */
type Run = (code: string) => unknown;

/** source evaluated in both realms; its elements pair the intrinsics that are not reachable as globals */
const EXEMPLARS = `(function () {
	return [
		async function () {}, function* () {}, async function* () {},
		(function* () {})(), (async function* () {})(),
		[][Symbol.iterator](), new Map()[Symbol.iterator](), new Set()[Symbol.iterator](), ""[Symbol.iterator](),
		/a/[Symbol.matchAll] ? /a/[Symbol.matchAll]("a") : {},
		Uint8Array, new Uint8Array(0), Promise.resolve(), new Error("x"), new WeakRef({}), Symbol.prototype, Object(1n),
	];
})()`;

/** pair host intrinsics with the context's: constructors, prototype objects and namespaces (not plain methods) */
function pairIntrinsics(ctxGlobal: Obj, ctxExemplars: unknown[]): { h2c: Weak<Obj, Obj>; ctxIntrinsic: Weak<Obj, true> } {
	const map = new Weak<Obj, Obj>();
	const ctxIntrinsic = new Weak<Obj, true>();
	const seen = new Weak<Obj, true>();
	const stack: [Obj, Obj][] = [];
	const hostFnProto = Function.prototype;
	const mappable = (a: Obj) =>
		typeof a === "object" ||
		a === hostFnProto ||
		a === eval ||
		a === fnToString || // a host function's source is not for plugins to read: the sandbox's toString says "[native code]" of a proxy
		(typeof a === "function" && isObj(gopd(a, "prototype")?.value));
	const push = (a: unknown, b: unknown) => {
		if (isObj(a) && isObj(b)) stack[stack.length] = [a, b];
	};
	for (const k of ownKeys(ctxGlobal)) {
		if (k === "globalThis") continue;
		const dh = gopd(globalThis, k);
		const dc = gopd(ctxGlobal, k);
		if (dh && dc && "value" in dh && "value" in dc) push(dh.value, dc.value);
	}
	const hostEx = (0, eval)(EXEMPLARS) as unknown[];
	for (let i = 0; i < hostEx.length; i++) {
		const a = hostEx[i];
		const b = ctxExemplars[i];
		// the exemplar itself is not an intrinsic; its prototype chain is (iterator prototypes, AsyncFunction.prototype, ...)
		if (isObj(a) && isObj(b)) {
			push(getProto(a), getProto(b));
			if (typeof a === "function" && typeof b === "function") push(a, b); // Uint8Array
		}
	}
	while (stack.length) {
		const [a, b] = stack.pop()!;
		if (seen.get(a)) continue;
		seen.set(a, true);
		if (mappable(a) && typeof a === typeof b) {
			map.set(a, b);
			ctxIntrinsic.set(b, true);
		}
		for (const k of ownKeys(a)) {
			const da = gopd(a, k);
			const db = gopd(b, k);
			if (!da || !db) continue;
			push(da.value, db.value);
			push(da.get, db.get);
			push(da.set, db.set);
		}
		push(getProto(a), getProto(b));
	}
	return { h2c: map, ctxIntrinsic };
}

const HOST = 1;
const CTX = 2;
const UNKNOWN = 0;

/**
 * Run in the context: hardening plus the pieces of the membrane that must live there. The proxies' handler is made here, so the
 * code the engine enters when a plugin touches a proxy belongs to the context: a stack overflow on that entry raises the
 * context's RangeError, and one inside the host-side trap code (`H`) is caught by the shell and replaced by the context's own.
 */
const CTX_SETUP = `(function () {
	// Function.prototype.caller / .arguments hand a sloppy callee its caller: a host function that is not strict would escape
	var d = { get: function () { return null; }, set: function () {}, configurable: false };
	Object.defineProperty(Function.prototype, "caller", d);
	Object.defineProperty(Function.prototype, "arguments", d);
	var box = Object.create(null);
	box.t = false;
	box.e = undefined;
	var RE = RangeError, P = Proxy;
	return {
		obj: function () { return {}; },
		arr: function () { return []; },
		fn: function () { return (function () {}).bind(); },
		box: box,
		install: function (H) {
			function out() { var e = box.e; box.e = undefined; box.t = false; throw e; }
			function overflow() { return new RE("Maximum call stack size exceeded"); }
			var handler = {
				getPrototypeOf: function (t) { var r; try { r = H.getPrototypeOf(t); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				setPrototypeOf: function () { return false; },
				isExtensible: function () { return true; },
				preventExtensions: function () { return false; },
				getOwnPropertyDescriptor: function (t, k) { var r; try { r = H.getOwnPropertyDescriptor(t, k); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				defineProperty: function (t, k, d) { var r; try { r = H.defineProperty(t, k, d); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				has: function (t, k) { var r; try { r = H.has(t, k); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				get: function (t, k, rc) { var r; try { r = H.get(t, k, rc); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				set: function (t, k, v, rc) { var r; try { r = H.set(t, k, v, rc); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				deleteProperty: function (t, k) { var r; try { r = H.deleteProperty(t, k); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				ownKeys: function (t) { var r; try { r = H.ownKeys(t); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				apply: function (t, th, args) { var r; try { r = H.apply(t, th, args); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
				construct: function (t, args, nt) { var r; try { r = H.construct(t, args, nt); } catch (e) { throw overflow(); } if (box.t) out(); return r; },
			};
			return function (shadow) { return new P(shadow, handler); };
		},
	};
})()`;

export function createMembrane(run: Run): Membrane {
	const setup = run(CTX_SETUP) as {
		obj(): Obj;
		arr(): Obj;
		fn(): Obj;
		box: { t: boolean; e: unknown };
		install(H: object): (shadow: Obj) => Obj;
	};
	const { box, install } = setup;
	const ctxGlobal = run("globalThis") as Obj;
	const mkObj = setup.obj;
	const mkArr = setup.arr;
	const mkFn = setup.fn;
	const ctxObject = run("Object") as Function;
	const ctxArrayBuffer = run("ArrayBuffer") as new (n: number) => ArrayBuffer;
	// typed array constructors of the context, by their Symbol.toStringTag
	const ctxTyped = new Map<string, new (v: ArrayLike<number>) => unknown>();
	for (const n of [
		"Int8Array",
		"Uint8Array",
		"Uint8ClampedArray",
		"Int16Array",
		"Uint16Array",
		"Int32Array",
		"Uint32Array",
		"Float32Array",
		"Float64Array",
		"BigInt64Array",
		"BigUint64Array",
	])
		ctxTyped.set(n, run(n) as never);
	const { h2c, ctxIntrinsic } = pairIntrinsics(ctxGlobal, run(EXEMPLARS) as unknown[]);

	const inCache = new Weak<Obj, Obj>(); // host object -> its sandbox proxy
	const inOrig = new Weak<Obj, Obj>(); // sandbox proxy -> host object
	const outCache = new Weak<Obj, Obj>(); // sandbox object -> its host-facing proxy
	const outOrig = new Weak<Obj, Obj>(); // host-facing proxy -> sandbox object

	const ctxObjectProto = ctxObject.prototype as Obj;
	// Which realm created `v`? Walk its prototype chain by hand (never through a trap that runs plugin code) up to the first
	// realm's Object.prototype. A chain that runs into one of the membrane's own proxies says what the object inherits from, so:
	// an object inheriting from a host-facing proxy was made by host code (a host constructor called with a plugin's newTarget),
	// one inheriting from a sandbox-facing proxy was made in the sandbox (class Sub extends HostClass).
	const realmOf = (v: Obj): number => {
		let o: Obj | null = v;
		for (let i = 0; i < 100 && o !== null; i++) {
			if (outOrig.get(o)) return i === 0 ? CTX : HOST;
			if (inOrig.get(o)) return i === 0 ? HOST : CTX;
			if (isProxy(o)) return UNKNOWN; // a foreign proxy: its prototype is whatever its trap says
			if (o === ctxObjectProto) return CTX;
			if (o === hostObjectProto) return HOST;
			o = getProto(o);
		}
		return UNKNOWN; // null-prototype objects and foreign realms
	};

	const abLength = (v: Obj): number => {
		try {
			return apply(abByteLength, v, []) as number;
		} catch {
			return -1;
		}
	};
	const isBuffer = (v: Obj): boolean => isView(v) || abLength(v) >= 0;

	/** a host ArrayBuffer/typed array as a copy in the context's realm (DataView and others stay proxied) */
	function copyIn(v: Obj): Obj | undefined {
		if (isView(v)) {
			const name = apply(taTagGetter, v, []);
			const C = name ? ctxTyped.get(name) : undefined;
			return C ? (new C(v as unknown as ArrayLike<number>) as Obj) : undefined;
		}
		const n = abLength(v);
		if (n < 0) return undefined;
		const out = new ctxArrayBuffer(n);
		const dst = new (ctxTyped.get("Uint8Array")!)(out as never as ArrayLike<number>) as unknown as Uint8Array;
		dst.set(new Uint8Array(v as ArrayBuffer));
		return out as unknown as Obj;
	}

	function wrapIn<T>(v: T): T {
		if (!isObj(v)) return v;
		let r = inCache.get(v);
		if (r) return r as T;
		if (inOrig.get(v)) return v; // already a sandbox-facing proxy
		r = outOrig.get(v);
		if (r) return r as T;
		r = h2c.get(v);
		if (r) return r as T;
		if (denied.has(v)) return undefined as T;
		if (realmOf(v) === CTX) return v;
		if (isBuffer(v)) {
			const c = copyIn(v);
			if (c) {
				inCache.set(v, c);
				return c as T;
			}
		}
		return make(v, true) as T;
	}

	function wrapOut<T>(v: T): T {
		if (!isObj(v)) return v;
		let r = outCache.get(v);
		if (r) return r as T;
		if (outOrig.get(v)) return v; // already a host-facing proxy
		r = inOrig.get(v);
		if (r) return r as T;
		const realm = realmOf(v);
		if (realm === HOST) return v; // a host object that reached a sandbox-facing entry point directly
		if (isBuffer(v)) return v; // typed arrays/ArrayBuffers of the context travel as they are
		return make(v, false) as T;
	}

	function convDesc(d: PropertyDescriptor, conv: (x: any) => any): PropertyDescriptor {
		const r: any = { __proto__: null };
		if (hasOwn(d, "enumerable")) r.enumerable = !!d.enumerable;
		if (hasOwn(d, "configurable")) r.configurable = !!d.configurable;
		if (hasOwn(d, "writable")) r.writable = !!d.writable;
		if (hasOwn(d, "value")) r.value = conv(d.value);
		if (hasOwn(d, "get")) r.get = conv(d.get);
		if (hasOwn(d, "set")) r.set = conv(d.set);
		return r;
	}

	const nativeCache = new Weak<Obj, boolean>();
	const isNative = (fn: Function): boolean => {
		let r = nativeCache.get(fn);
		if (r === undefined) {
			try {
				r = apply(fnToString, fn, []).endsWith("{ [native code] }");
			} catch {
				r = false;
			}
			nativeCache.set(fn, r);
		}
		return r;
	};
	/** a sandbox value for a native host function: arrays are copied (elements converted), everything else as usual */
	function backForNative(v: unknown, depth: number): unknown {
		if (!isObj(v) || typeof v === "function" || depth > 3 || inOrig.get(v) || !isArray(v) || realmOf(v) !== CTX) return wrapOut(v);
		const n = (v as ArrayLike<unknown>).length;
		const out = new Array(n);
		for (let i = 0; i < n; i++) out[i] = backForNative((v as ArrayLike<unknown>)[i], depth + 1);
		return out;
	}

	/** the state behind one proxy; the engine hands the trap shells the shadow target, which finds it */
	interface State {
		real: Obj;
		inward: boolean;
		shadow: Obj;
		self: Obj;
		view(x: unknown): any;
		back(x: unknown): any;
		/** native host functions (Blob, URLSearchParams, ...) insist on a real Array, which a proxy is not: they get a copy */
		native: boolean;
	}
	const states = new Weak<Obj, State>();
	const argsBack = (st: State, a: ArrayLike<unknown>): unknown[] => {
		const n = a.length;
		const out = new Array(n);
		for (let i = 0; i < n; i++) out[i] = st.native ? backForNative(a[i], 0) : st.back(a[i]);
		return out;
	};
	/**
	 * Run one trap on behalf of a shell. An error (a host one, or a plugin's) is wrapped for the side it travels to and handed to
	 * the shell through `box`, which throws it from sandbox code. The host-side trap code therefore never lets an exception out
	 * except a stack overflow, which the shell turns into the sandbox's own RangeError: an engine-made error created in host code
	 * would be a host-realm object in the plugin's hands.
	 */
	function trap<R>(t: Obj, f: (st: State) => R): R | undefined {
		const st = states.get(t) as State;
		try {
			return f(st);
		} catch (e) {
			box.t = true;
			box.e = st.view(e);
			return undefined;
		}
	}
	const H = {
		getPrototypeOf: (t: Obj) =>
			trap(t, (st) => {
				const p = getProto(st.real);
				// the sandbox sees its own intrinsics (or a proxy of a host class prototype). The host sees the sandbox's intrinsics as
				// they are (so `value instanceof sandbox.Function` keeps working) and everything else through the membrane, so a walk
				// up the chain of a plugin's class ends in the host classes it extends (`el instanceof NodeImpl`)
				return p === null ? null : st.inward ? wrapIn(p) : ctxIntrinsic.get(p) ? p : wrapOut(p);
			}),
		getOwnPropertyDescriptor: (t: Obj, k: PropertyKey) =>
			trap(t, (st) => {
				const d = gopd(st.real, k);
				const sd = gopd(st.shadow, k);
				if (!d) return sd && !sd.configurable ? sd : undefined;
				const r = convDesc(d, st.view);
				// the shadow lacks most properties, so they must be reported configurable; the ones it has non-configurable stay so
				r.configurable = sd && !sd.configurable ? false : true;
				if (sd && !sd.configurable && "value" in sd && "writable" in sd) r.writable = sd.writable;
				return r;
			}),
		defineProperty: (t: Obj, k: PropertyKey, d: PropertyDescriptor) =>
			trap(t, (st) => {
				if (!defProp(st.real, k, convDesc(d, st.back))) return false;
				if (hasOwn(d, "configurable") && d.configurable === false) {
					// the invariant wants a non-configurable property on the target too: mirror it on the shadow
					const rd = gopd(st.real, k);
					if (rd && !gopd(st.shadow, k)) defProp(st.shadow, k, convDesc(rd, st.view));
				}
				return true;
			}),
		has: (t: Obj, k: PropertyKey) => trap(t, (st) => k in st.real),
		get: (t: Obj, k: PropertyKey, receiver: unknown) =>
			trap(t, (st) => st.view(Reflect.get(st.real, k, receiver === st.self ? st.real : st.back(receiver)))),
		set: (t: Obj, k: PropertyKey, value: unknown, receiver: unknown) =>
			trap(t, (st) => {
				if (k === "__proto__") return false; // no swapping of the prototype of an object on the other side
				return Reflect.set(st.real, k, st.back(value), receiver === st.self ? st.real : st.back(receiver));
			}),
		deleteProperty: (t: Obj, k: PropertyKey) => trap(t, (st) => Reflect.deleteProperty(st.real, k)),
		ownKeys: (t: Obj) => trap(t, (st) => ownKeys(st.real)),
		apply: (t: Obj, thisArg: unknown, args: ArrayLike<unknown>) =>
			trap(t, (st) => st.view(apply(st.real as Function, st.back(thisArg), argsBack(st, args)))),
		construct: (t: Obj, args: ArrayLike<unknown>, newTarget: unknown) =>
			trap(t, (st) =>
				st.view(
					construct(st.real as Function, argsBack(st, args), newTarget === st.self ? (st.real as Function) : st.back(newTarget)),
				),
			),
	};
	const mkProxy = install(H);

	/** build the proxy: `real` lives on one side, `view` turns its values into the other side's, `back` does the reverse */
	function make(real: Obj, inward: boolean): Obj {
		const callable = typeof real === "function";
		const shadow = callable ? mkFn() : isArray(real) ? mkArr() : mkObj();
		const st: State = {
			real,
			inward,
			shadow,
			self: shadow,
			view: inward ? wrapIn : wrapOut,
			back: inward ? wrapOut : wrapIn,
			native: inward && callable && isNative(real as Function),
		};
		// created in the context: engine errors about a proxy (invariants, stack depth) are then the context's own
		const self = mkProxy(shadow);
		st.self = self;
		states.set(shadow, st);
		if (inward) {
			inCache.set(real, self);
			inOrig.set(self, real);
		} else {
			outCache.set(real, self);
			outOrig.set(self, real);
		}
		return self;
	}

	return {
		enabled: true,
		toCtx: wrapIn,
		toHost: wrapOut,
		raw: <T>(v: T): T => (isObj(v) ? ((inOrig.get(v) ?? outOrig.get(v) ?? v) as T) : v),
	};
}

/** source of a structuredClone that runs in the context (the host's would take a proxy and refuse it) */
export const CTX_STRUCTURED_CLONE = `(function () {
	function fail(what) { var e = new Error(what + " could not be cloned."); e.name = "DataCloneError"; e.code = 25; return e; }
	function clone(v, seen) {
		var t = typeof v;
		if (t === "function") throw fail("function");
		if (t === "symbol") throw fail("Symbol");
		if (t !== "object" || v === null) return v;
		if (seen.has(v)) return seen.get(v);
		var o, k;
		if (Array.isArray(v)) {
			o = new Array(v.length); seen.set(v, o);
			for (k in v) if (Object.prototype.hasOwnProperty.call(v, k)) o[k] = clone(v[k], seen);
			return o;
		}
		if (v instanceof Date) { o = new Date(v.getTime()); seen.set(v, o); return o; }
		if (v instanceof RegExp) { o = new RegExp(v.source, v.flags); seen.set(v, o); return o; }
		if (v instanceof Map) { o = new Map(); seen.set(v, o); v.forEach(function (x, key) { o.set(clone(key, seen), clone(x, seen)); }); return o; }
		if (v instanceof Set) { o = new Set(); seen.set(v, o); v.forEach(function (x) { o.add(clone(x, seen)); }); return o; }
		if (ArrayBuffer.isView(v) || v instanceof ArrayBuffer) { o = v.slice(0); seen.set(v, o); return o; }
		if (v instanceof Error) {
			o = new Error(v.message); o.name = v.name; o.stack = v.stack; seen.set(v, o); return o;
		}
		o = {}; seen.set(v, o);
		for (k of Object.keys(v)) o[k] = clone(v[k], seen);
		return o;
	}
	return function structuredClone(value) {
		if (arguments.length === 0) throw new TypeError("structuredClone requires 1 argument");
		return clone(value, new Map());
	};
})()`;

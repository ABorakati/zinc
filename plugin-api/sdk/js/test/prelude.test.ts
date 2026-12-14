// Unit tests of src/prelude.js on a sandbox global (no QuickJS): the logic of each polyfill.
import { describe, expect, test } from "bun:test";
import { installPrelude } from "../src/prelude.js";

const WALL = 1_700_000_000_000n;
const quiet = { timers: { now: () => 0n, monotonicMs: () => 0n }, log: { write() {} } };

function sandbox(over: Record<string, unknown> = {}) {
	const logs: [string, string][] = [];
	const cleared: number[] = [];
	let id = 1;
	// like QuickJS without a clock: the no-argument forms fail
	const RealDate = Date;
	function TrapDate(this: any, ...a: any[]) {
		if (a.length === 0) throw new Error("wasm unreachable");
		return Reflect.construct(RealDate, a, new.target ?? TrapDate);
	}
	Object.setPrototypeOf(TrapDate, RealDate);
	TrapDate.prototype = RealDate.prototype;
	(TrapDate as any).now = () => { throw new Error("wasm unreachable"); };
	const g: any = { Date: TrapDate, performance: { now: () => { throw new Error("wasm unreachable"); } }, ...over };
	const host = {
		timers: { now: () => WALL, monotonicMs: () => 5000n, setTimeout: () => id++, setInterval: () => id++, clear: (t: number) => void cleared.push(t) },
		log: { write: (l: string, m: string) => void logs.push([l, m]) },
	};
	installPrelude(g, host);
	return { g, logs, cleared };
}
const bare = () => {
	const g: any = { Date, performance: {} };
	installPrelude(g, quiet);
	return g;
};

describe("Date", () => {
	test("no-argument forms read timers.now()", () => {
		const { g } = sandbox();
		expect(g.Date.now()).toBe(Number(WALL));
		expect(new g.Date().getTime()).toBe(Number(WALL));
		expect(typeof g.Date()).toBe("string");
	});
	test("other forms, statics, instanceof, subclass", () => {
		const { g } = sandbox();
		expect(new g.Date(5).getTime()).toBe(5);
		expect(new g.Date(2024, 2, 5).getTime()).toBe(new Date(2024, 2, 5).getTime());
		expect(g.Date.parse("2024-03-05T10:00:00Z")).toBe(1709632800000);
		expect(g.Date.UTC(2024, 2, 5)).toBe(1709596800000);
		const d = new g.Date();
		expect(d instanceof g.Date).toBe(true);
		expect(d.constructor).toBe(g.Date);
		class X extends g.Date { y() { return this.getUTCFullYear(); } }
		const x = new X();
		expect([x instanceof X, x instanceof g.Date, x.y()]).toEqual([true, true, 2023]);
		expect(g.Date.name).toBe("TrapDate");
	});
	test("installing twice does not stack proxies", () => {
		const { g } = sandbox();
		const first = g.Date;
		installPrelude(g, { timers: { now: () => 1n, monotonicMs: () => 0n }, log: { write() {} } });
		expect(g.Date).toBe(first);
		expect(g.Date.now()).toBe(Number(WALL));
	});
});

describe("performance", () => {
	test("now() counts from first use, from the monotonic clock", () => {
		let t = 100n;
		const g: any = { Date, performance: {} };
		installPrelude(g, { timers: { now: () => WALL, monotonicMs: () => (t += 5n) }, log: { write() {} } });
		expect(g.performance.now()).toBe(0);
		expect(g.performance.now()).toBe(5);
	});
	test("is created when missing", () => {
		const g: any = { Date };
		installPrelude(g, quiet);
		expect(typeof g.performance.now()).toBe("number");
	});
});

describe("console", () => {
	test("maps to log levels and formats values", () => {
		const { g, logs } = sandbox();
		g.console.log("a", { b: 1 }, 3, null, undefined);
		g.console.warn("w");
		g.console.error(new Error("e"));
		g.console.debug("d");
		g.console.assert(true, "no");
		g.console.assert(false, "yes");
		expect(logs[0]).toEqual(["info", 'a {"b":1} 3 null undefined']);
		expect(logs[1]).toEqual(["warn", "w"]);
		expect(logs[2][0]).toBe("error");
		expect(logs[2][1]).toContain("Error: e");
		expect(logs[3]).toEqual(["debug", "d"]);
		expect(logs[4]).toEqual(["error", "Assertion failed: yes"]);
	});
	test("an existing console is kept", () => {
		const mine = { log() {} };
		const { g } = sandbox({ console: mine });
		expect(g.console).toBe(mine);
	});
	test("a failing log import does not throw", () => {
		const g: any = { Date, performance: {} };
		installPrelude(g, { timers: quiet.timers, log: { write() { throw { tag: "permission-denied" }; } } });
		expect(() => g.console.log("x")).not.toThrow();
	});
});

describe("timers", () => {
	test("setTimeout fires once with arguments; setInterval repeats; clear forwards", () => {
		const { g, cleared } = sandbox();
		const seen: string[] = [];
		const a = g.setTimeout((x: string, y: string) => seen.push(x + y), 10, "p", "q");
		const b = g.setInterval(() => seen.push("i"), 10);
		expect(g.__zincTimerFire(a, "timeout")).toBe(true);
		expect(g.__zincTimerFire(a, "timeout")).toBe(false);
		expect(g.__zincTimerFire(b, "interval")).toBe(true);
		expect(g.__zincTimerFire(b, "interval")).toBe(true);
		expect(g.__zincTimerFire(999, "timeout")).toBe(false);
		expect(seen).toEqual(["pq", "i", "i"]);
		g.clearInterval(b);
		g.clearTimeout(a); // already fired: no host call
		expect(cleared).toEqual([b]);
		expect(g.__zincTimerFire(b, "interval")).toBe(false);
	});
	test("a throwing callback is logged, not propagated", () => {
		const { g, logs } = sandbox();
		const t = g.setTimeout(() => { throw new Error("boom"); }, 0);
		expect(g.__zincTimerFire(t, "timeout")).toBe(true);
		expect(logs.some(([l, m]) => l === "error" && m.includes("boom"))).toBe(true);
	});
});

describe("TextEncoder / TextDecoder", () => {
	const samples = ["", "abc", "héllo", "€", "😀 x", "\u0000\u007f\u0080߿ࠀ￿"];
	test("match the platform implementation", () => {
		const g2 = bare();
		for (const s of samples) {
			const mine = new g2.TextEncoder().encode(s);
			expect([...mine]).toEqual([...new TextEncoder().encode(s)]);
			expect(new g2.TextDecoder().decode(mine)).toBe(s);
		}
		expect([...new g2.TextEncoder().encode("\ud800")]).toEqual([0xef, 0xbf, 0xbd]);
	});
	test("decoder: invalid input, BOM, fatal, views, labels", () => {
		const D = bare().TextDecoder;
		const bytes = [0x61, 0xff, 0x62, 0xe2, 0x82, 0xc0, 0x80, 0xed, 0xa0, 0x80, 0xf4, 0x90, 0x80, 0x80];
		expect(new D().decode(new Uint8Array(bytes))).toBe(new TextDecoder().decode(new Uint8Array(bytes)));
		expect(new D().decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x61]))).toBe("a");
		expect(new D("utf-8", { ignoreBOM: true }).decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x61]))).toBe("﻿a");
		expect(() => new D("utf-8", { fatal: true }).decode(new Uint8Array([0xff]))).toThrow(TypeError);
		expect(new D().decode(new Uint8Array([0, 0x68, 0x69, 0]).subarray(1, 3))).toBe("hi");
		expect(new D().decode(new Uint8Array([0x68, 0x69]).buffer)).toBe("hi");
		expect(new D().decode()).toBe("");
		expect(() => new D("latin1")).toThrow(RangeError);
	});
	test("existing implementations are kept", () => {
		const g: any = { Date, performance: {}, TextEncoder: class A {}, TextDecoder: class B {} };
		installPrelude(g, quiet);
		expect(g.TextEncoder.name).toBe("A");
	});
});

describe("wizer snapshot safety", () => {
	test("installPrelude makes no host clock or log calls at install time", () => {
		const calls: string[] = [];
		const g: any = { Date, performance: {} };
		installPrelude(g, {
			timers: {
				now: () => { calls.push("now"); return WALL; },
				monotonicMs: () => { calls.push("mono"); return 0n; },
				setTimeout: () => { calls.push("setTimeout"); return 1; },
				setInterval: () => { calls.push("setInterval"); return 1; },
				clear: () => { calls.push("clear"); },
			},
			log: { write: () => { calls.push("log"); } },
		});
		expect(calls).toEqual([]);
	});
});

describe("URLSearchParams", () => {
	test("constructs from undefined, string, URLSearchParams, iterable, plain object", () => {
		const USP = bare().URLSearchParams;
		expect(new USP().toString()).toBe("");
		expect(new USP("?a=1&b=hello+world&c=%C3%A9%F0%9F%98%80&empty&eq=1=2&&").entries().toArray()).toEqual([
			["a", "1"],
			["b", "hello world"],
			["c", "é😀"],
			["empty", ""],
			["eq", "1=2"],
		]);
		const orig = new USP("x=1&x=2&y=3");
		const copy = new USP(orig);
		expect(copy.toString()).toBe("x=1&x=2&y=3");
		expect(new USP([["k", "v"], ["k", "v2"]]).getAll("k")).toEqual(["v", "v2"]);
		expect(new USP(new Map([["m", "1"], ["n", "2"]])).toString()).toBe("m=1&n=2");
		expect(new USP({ foo: "bar", num: 42 }).toString()).toBe("foo=bar&num=42");
		expect(new USP(null).toString()).toBe("null=");
		expect(() => new USP([["only-one"]])).toThrow(TypeError);
		expect(() => new USP([["a", "b", "c"]])).toThrow(TypeError);
	});

	test("encoding matches platform URLSearchParams", () => {
		const USP = bare().URLSearchParams;
		const sample = { a: "!'()~* -._", b: "héllo 😀 & = + %20" };
		expect(new USP(sample).toString()).toBe(new URLSearchParams(sample).toString());
		// malformed percent stays literal instead of throwing URIError
		expect(new USP("a=%ZZ&b=%2").get("a")).toBe("%ZZ");
		expect(new USP("a=%ZZ&b=%2").get("b")).toBe("%2");
	});

	test("append, delete(k, v?), get, getAll, has(k, v?), set, sort, size, iterators", () => {
		const USP = bare().URLSearchParams;
		const p = new USP("b=2&a=1&b=3&c=4");
		expect(p.size).toBe(4);
		expect(p.get("b")).toBe("2");
		expect(p.get("missing")).toBeNull();
		expect(p.getAll("b")).toEqual(["2", "3"]);
		expect(p.has("b")).toBe(true);
		expect(p.has("b", "3")).toBe(true);
		expect(p.has("b", "9")).toBe(false);
		expect(p.has("missing")).toBe(false);

		p.append("a", "5");
		expect(p.getAll("a")).toEqual(["1", "5"]);
		expect(p.size).toBe(5);

		// set replaces first occurrence in place and removes duplicates
		p.set("b", "20");
		expect([...p.entries()]).toEqual([["b", "20"], ["a", "1"], ["c", "4"], ["a", "5"]]);
		p.set("z", "9");
		expect(p.get("z")).toBe("9");

		// delete with specific value removes only matching pair
		p.delete("a", "1");
		expect(p.getAll("a")).toEqual(["5"]);
		p.delete("a", "nope");
		expect(p.getAll("a")).toEqual(["5"]);
		// delete without value removes all matching keys
		p.append("a", "6");
		p.delete("a");
		expect(p.has("a")).toBe(false);

		// sort is stable by key
		const s = new USP("c=1&a=2&b=3&a=1");
		s.sort();
		expect([...s]).toEqual([["a", "2"], ["a", "1"], ["b", "3"], ["c", "1"]]);
		expect([...s.keys()]).toEqual(["a", "a", "b", "c"]);
		expect([...s.values()]).toEqual(["2", "1", "3", "1"]);

		const seen: string[] = [];
		const ctx = { tag: "!" };
		s.forEach(function (this: any, v: string, k: string, self: unknown) {
			expect(self).toBe(s);
			seen.push(`${k}=${v}${this.tag}`);
		}, ctx);
		expect(seen).toEqual(["a=2!", "a=1!", "b=3!", "c=1!"]);
	});

	test("existing URLSearchParams is kept", () => {
		const g: any = { Date, performance: {}, URLSearchParams: class CustomUSP {} };
		installPrelude(g, quiet);
		expect(g.URLSearchParams.name).toBe("CustomUSP");
	});
});

describe("URL", () => {
	test("parses special and generic schemes, auth, ports, IPv6, origin", () => {
		const U = bare().URL;
		const u = new U("https://alice:secret@Example.COM:8443/a/b/../c?x=1&y=2#top");
		expect(u.protocol).toBe("https:");
		expect(u.username).toBe("alice");
		expect(u.password).toBe("secret");
		expect(u.hostname).toBe("example.com");
		expect(u.port).toBe("8443");
		expect(u.host).toBe("example.com:8443");
		expect(u.origin).toBe("https://example.com:8443");
		expect(u.pathname).toBe("/a/c");
		expect(u.search).toBe("?x=1&y=2");
		expect(u.hash).toBe("#top");
		expect(u.href).toBe("https://alice:secret@example.com:8443/a/c?x=1&y=2#top");
		expect(u.toString()).toBe(u.href);
		expect(u.toJSON()).toBe(u.href);

		// default ports are stripped
		expect(new U("http://example.com:80/p").port).toBe("");
		expect(new U("https://example.com:443/p").href).toBe("https://example.com/p");
		expect(new U("ws://example.com:80/s").href).toBe("ws://example.com/s");
		expect(new U("wss://example.com:443/s").origin).toBe("wss://example.com");
		expect(new U("ftp://example.com:21/f").href).toBe("ftp://example.com/f");
		expect(new U("http://example.com").pathname).toBe("/");

		// IPv6 host
		const v6 = new U("http://[2001:DB8::1]:8080/test");
		expect(v6.hostname).toBe("[2001:db8::1]");
		expect(v6.port).toBe("8080");
		expect(v6.host).toBe("[2001:db8::1]:8080");
		expect(v6.origin).toBe("http://[2001:db8::1]:8080");

		// file and generic schemes
		const f1 = new U("file:///tmp/doc.pdf");
		expect(f1.protocol).toBe("file:");
		expect(f1.hostname).toBe("");
		expect(f1.pathname).toBe("/tmp/doc.pdf");
		expect(f1.origin).toBe("null");
		expect(f1.href).toBe("file:///tmp/doc.pdf");
		expect(new U("file:/tmp/doc.pdf").href).toBe("file:///tmp/doc.pdf");

		const mail = new U("mailto:user@example.com?subject=hi");
		expect(mail.protocol).toBe("mailto:");
		expect(mail.pathname).toBe("user@example.com");
		expect(mail.searchParams.get("subject")).toBe("hi");
		expect(mail.origin).toBe("null");

		const custom = new U("custom://Host.Test:9000/x/./y/../z?k=v#h");
		expect(custom.protocol).toBe("custom:");
		expect(custom.host).toBe("host.test:9000");
		expect(custom.pathname).toBe("/x/z");
		expect(custom.origin).toBe("null");
	});

	test("relative URL resolution matches platform URL", () => {
		const U = bare().URL;
		const base = "https://example.com/dir/sub/page.html?old=1#frag";
		const cases = [
			"",
			".",
			"..",
			"../..",
			"other.html",
			"./other.html",
			"../sibling/file.txt?a=1#b",
			"/root/path/../clean",
			"//cdn.example.org/lib.js?v=2",
			"?new=2",
			"?new=2#h2",
			"#onlyhash",
			"https://other.test/abs",
		];
		for (const rel of cases) {
			expect(new U(rel, base).href).toBe(new URL(rel, base).href);
		}
		// URL instance as base
		expect(new U("../next", new U(base)).href).toBe("https://example.com/dir/next");
	});

	test("live-synced searchParams and setters", () => {
		const U = bare().URL;
		const u = new U("https://example.com/search?q=rust&page=1");
		const sp = u.searchParams;
		expect(sp.get("q")).toBe("rust");

		sp.append("tag", "wasm");
		expect(u.search).toBe("?q=rust&page=1&tag=wasm");
		expect(u.href).toBe("https://example.com/search?q=rust&page=1&tag=wasm");

		sp.delete("page");
		sp.sort();
		expect(u.search).toBe("?q=rust&tag=wasm");

		u.search = "?a=1&b=2";
		expect(u.searchParams).toBe(sp);
		expect(sp.get("q")).toBeNull();
		expect(sp.get("a")).toBe("1");
		expect(sp.get("b")).toBe("2");

		u.search = "";
		expect(sp.size).toBe(0);
		expect(u.search).toBe("");

		u.pathname = "/v2/items";
		u.port = "8080";
		u.hash = "section";
		expect(u.href).toBe("https://example.com:8080/v2/items#section");

		u.href = "https://other.org/x?k=9";
		expect(u.hostname).toBe("other.org");
		expect(u.searchParams).toBe(sp);
		expect(sp.get("k")).toBe("9");
	});

	test("URL.canParse and TypeError on invalid inputs", () => {
		const U = bare().URL;
		expect(U.canParse("https://example.com")).toBe(true);
		expect(U.canParse("/rel", "https://example.com")).toBe(true);
		expect(U.canParse("/rel")).toBe(false);
		expect(U.canParse("")).toBe(false);
		expect(U.canParse("http://")).toBe(false);
		expect(U.canParse("http://example.com:99999")).toBe(false);
		expect(U.canParse("http://example.com:abc")).toBe(false);
		expect(U.canParse("http://exa mple.com")).toBe(false);
		expect(U.canParse("http://[::1")).toBe(false);
		expect(U.canParse("https://ok.com", "not-a-base")).toBe(false);
		expect(U.canParse("rel", "mailto:a@b.com")).toBe(false);
		expect(U.canParse()).toBe(false);

		expect(() => new U("not a url")).toThrow(TypeError);
		expect(() => new U("http://")).toThrow(TypeError);
		expect(() => new U("http://example.com:70000")).toThrow(TypeError);
		expect(() => new U("file://host:80/a")).toThrow(TypeError);
		expect(() => new U()).toThrow(TypeError);
	});

	test("existing URL is kept", () => {
		const g: any = { Date, performance: {}, URL: class CustomURL {} };
		installPrelude(g, quiet);
		expect(g.URL.name).toBe("CustomURL");
	});
});

describe("structuredClone", () => {
	test("clones primitives, Date, RegExp, Array, plain & null-proto objects", () => {
		const { g } = sandbox();
		const sc = g.structuredClone;
		expect(sc(undefined)).toBeUndefined();
		expect(sc(null)).toBeNull();
		expect(sc(true)).toBe(true);
		expect(sc(42)).toBe(42);
		expect(sc(Number.NaN)).toBeNaN();
		expect(Object.is(sc(-0), -0)).toBe(true);
		expect(sc("hello")).toBe("hello");
		expect(sc(123n)).toBe(123n);

		const d = new g.Date(1_700_000_000_000);
		const dc = sc(d);
		expect(dc).not.toBe(d);
		expect(dc instanceof g.Date).toBe(true);
		expect(dc.getTime()).toBe(1_700_000_000_000);

		const re = /abc\d+/gi;
		re.lastIndex = 5;
		const rec = sc(re);
		expect(rec).not.toBe(re);
		expect(rec instanceof RegExp).toBe(true);
		expect(rec.source).toBe(re.source);
		expect(rec.flags).toBe(re.flags);
		expect(rec.lastIndex).toBe(0);

		const sym = Symbol("ignored-key");
		const orig = { a: 1, nested: [1, { b: "two" }], [sym]: "skip" };
		const copy = sc(orig);
		expect(copy).toEqual({ a: 1, nested: [1, { b: "two" }] });
		expect(copy).not.toBe(orig);
		expect(copy.nested).not.toBe(orig.nested);
		expect(Object.getOwnPropertySymbols(copy)).toEqual([]);

		const nullProto = Object.assign(Object.create(null), { k: "v" });
		const nullCopy = sc(nullProto);
		expect(Object.getPrototypeOf(nullCopy)).toBeNull();
		expect(nullCopy.k).toBe("v");
	});

	test("clones Map, Set, ArrayBuffer, typed arrays, DataView, shared buffers, Error", () => {
		const sc = bare().structuredClone;

		const keyObj = { id: 1 };
		const map = new Map<any, any>([[keyObj, { val: "x" }]]);
		const mapCopy = sc(map);
		expect(mapCopy).not.toBe(map);
		const [[clonedKey, clonedVal]] = [...mapCopy.entries()];
		expect(clonedKey).toEqual(keyObj);
		expect(clonedKey).not.toBe(keyObj);
		expect(clonedVal).toEqual({ val: "x" });

		const set = new Set([{ a: 1 }, 2]);
		const setCopy = sc(set);
		expect(setCopy).not.toBe(set);
		expect([...setCopy]).toEqual([{ a: 1 }, 2]);

		// Shared ArrayBuffer across two views + DataView + Int32Array + Float64Array
		const buf = new ArrayBuffer(16);
		const u8 = new Uint8Array(buf, 2, 6);
		u8.set([10, 20, 30, 40, 50, 60]);
		const i32 = new Int32Array(buf, 0, 4);
		const dv = new DataView(buf, 4, 8);
		const f64 = new Float64Array([1.5, -2.25]);
		const pack = sc({ u8, i32, dv, f64 });
		expect(pack.u8).not.toBe(u8);
		expect([...pack.u8]).toEqual([10, 20, 30, 40, 50, 60]);
		expect(pack.u8.byteOffset).toBe(2);
		expect(pack.u8.buffer).toBe(pack.i32.buffer);
		expect(pack.u8.buffer).toBe(pack.dv.buffer);
		expect(pack.u8.buffer).not.toBe(buf);
		pack.u8[0] = 99;
		expect(u8[0]).toBe(10); // independent backing buffer
		expect([...pack.f64]).toEqual([1.5, -2.25]);
		expect(pack.dv.byteOffset).toBe(4);
		expect(pack.dv.byteLength).toBe(8);

		const err = new TypeError("bad input");
		(err as any).cause = { code: 42 };
		const errCopy = sc(err);
		expect(errCopy).not.toBe(err);
		expect(errCopy instanceof TypeError).toBe(true);
		expect(errCopy.message).toBe("bad input");
		expect(errCopy.cause).toEqual({ code: 42 });
		expect(errCopy.cause).not.toBe((err as any).cause);
	});

	test("handles circular references and shared object identity", () => {
		const sc = bare().structuredClone;
		const a: any = { name: "root" };
		a.self = a;
		const arr: any[] = [a];
		arr.push(arr);
		a.arr = arr;
		const shared = { x: 1 };
		a.left = shared;
		a.right = shared;

		const c = sc(a);
		expect(c).not.toBe(a);
		expect(c.self).toBe(c);
		expect(c.arr[0]).toBe(c);
		expect(c.arr[1]).toBe(c.arr);
		expect(c.left).toBe(c.right);
		expect(c.left).not.toBe(shared);

		const m = new Map<any, any>();
		m.set("self", m);
		const mc = sc(m);
		expect(mc.get("self")).toBe(mc);

		const s = new Set<any>();
		s.add(s);
		const scSet = sc(s);
		expect(scSet.has(scSet)).toBe(true);
	});

	test("throws DataCloneError for functions, symbols, WeakMap/WeakSet/Promise", () => {
		const sc = bare().structuredClone;
		const expectDataCloneError = (fn: () => unknown) => {
			let caught: any;
			try { fn(); } catch (e) { caught = e; }
			expect(caught).toBeInstanceOf(Error);
			expect(caught.name).toBe("DataCloneError");
		};
		expectDataCloneError(() => sc(() => {}));
		expectDataCloneError(() => sc({ fn() {} }));
		expectDataCloneError(() => sc(Symbol("x")));
		expectDataCloneError(() => sc({ val: Symbol("x") }));
		expectDataCloneError(() => sc(new WeakMap()));
		expectDataCloneError(() => sc(new WeakSet()));
		expectDataCloneError(() => sc(Promise.resolve(1)));
	});

	test("existing structuredClone is kept", () => {
		const mine = (x: unknown) => x;
		const g: any = { Date, performance: {}, structuredClone: mine };
		installPrelude(g, quiet);
		expect(g.structuredClone).toBe(mine);
	});
});

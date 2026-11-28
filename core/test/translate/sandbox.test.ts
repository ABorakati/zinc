// The translator sandbox: web-platform names are in-context stand-ins, so their constructors are not the host's Function.
import { describe, expect, test } from "bun:test";
import { SandboxManager } from "../../src/translate/runtime/sandbox";

function run(code: string): Record<string, any> {
	const sm = new SandboxManager();
	sm.eval(code, ["out"]);
	return sm.sandbox;
}

describe("sandbox escapes", () => {
	test("URL / setTimeout / instances do not reach the host Function", () => {
		const sb = run(`
			function out() {
				const t = (f) => { try { return String(f()); } catch (e) { return "threw"; } };
				return [
					t(() => URL.constructor("return typeof process")()),
					t(() => setTimeout.constructor("return typeof process")()),
					t(() => new URL("http://a.test/").constructor.constructor("return typeof process")()),
					t(() => new TextEncoder().constructor.constructor("return typeof process")()),
					t(() => { try { atob("***"); } catch (e) { return e.constructor.constructor("return typeof process")(); } }),
				];
			}`);
		expect(sb.out()).toEqual(["undefined", "undefined", "undefined", "undefined", "undefined"]);
	});

	test("the stand-ins still work", async () => {
		const sb = run(`
			function out() {
				const u = new URL("/p?x=1", "http://a.test/");
				return [u.href, u instanceof URL, new URLSearchParams("a=1").get("a"), new TextDecoder().decode(new TextEncoder().encode("hé")), atob(btoa("hi")), typeof Node.ELEMENT_NODE];
			}`);
		expect(sb.out()).toEqual(["http://a.test/p?x=1", true, "1", "hé", "hi", "number"]);
		const sm = new SandboxManager();
		sm.eval(`var hit = 0; function out() { setTimeout(function (a) { hit = a; }, 1, 7); }`, ["out"]);
		sm.sandbox.out();
	});
});

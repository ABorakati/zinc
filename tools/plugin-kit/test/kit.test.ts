// The kit's own checks: what the plugin skills, the SDK build and the website rely on, with no app, no old core and no plugin host.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describePermissions, embedPackage, extractPackage, matchNetHost, netHostTier, openPluginRun, permissionTier, PluginRunError, readZip, stripPackage, uiProblem, validateManifest, writeZip, type Answers } from "../src/index";
import { badEntryName } from "../src/zip";

const repo = join(import.meta.dir, "..", "..", "..");
const manifestOf = (dir: string) => JSON.parse(readFileSync(join(repo, dir, "manifest.json"), "utf8"));
const enc = new TextEncoder();

describe("manifest validation", () => {
	for (const dir of ["plugin-api/samples/word-count", "plugin-api/samples/quick-tags", "plugin-api/samples/highlight-export", "plugin-api/samples/mcp-tools", "plugin-api/sdk/js/template"]) {
		test(`${dir} is valid`, () => {
			expect(validateManifest(manifestOf(dir))).toEqual([]);
		});
	}

	test("an unknown permission id, and one that is both required and optional, are refused", () => {
		const m = manifestOf("plugin-api/samples/word-count");
		expect(validateManifest({ ...m, permissions: { capabilities: ["library.read", "not.a.permission"] } }).length).toBeGreaterThan(0);
		const both = { ...m, permissions: { capabilities: ["library.read"] }, optional_permissions: { capabilities: ["library.read"] } };
		expect(validateManifest(both).length).toBeGreaterThan(0);
	});

	test("a non-integer default pref is refused", () => {
		const m = manifestOf("plugin-api/samples/word-count");
		expect(validateManifest({ ...m, default_prefs: { ratio: 1.5 } }).length).toBeGreaterThan(0);
	});
});

describe("permission descriptions", () => {
	test("groups run from low to high risk and carry the plugin's reasons", () => {
		const m = {
			...manifestOf("plugin-api/samples/word-count"),
			permissions: { capabilities: ["library.read", "library.write"], net: { hosts: ["api.example.org", "http://localhost:11434"] } },
			permission_reasons: { "library.read": "Read items.", "net.hosts": "Fetch metadata." },
		};
		const groups = describePermissions(m);
		const tiers = groups.map((g) => g.tier);
		expect(tiers).toEqual([...tiers].sort((a, b) => ["low", "medium", "high"].indexOf(a) - ["low", "medium", "high"].indexOf(b)));
		const items = groups.flatMap((g) => g.items);
		expect(items.find((i) => i.id === "library.read")?.reason).toBe("Read items.");
		expect(items.find((i) => i.id === "net.hosts:api.example.org")?.reason).toBe("Fetch metadata.");
		expect(items.find((i) => i.id === "net.hosts:http://localhost:11434")?.tier).toBe("high");
	});

	test("a public host is medium, '*' and private hosts are high", () => {
		expect(netHostTier("api.example.org")).toBe("medium");
		expect(netHostTier("*")).toBe("high");
		expect(netHostTier("http://127.0.0.1:8080")).toBe("high");
		expect(netHostTier("*.internal")).toBe("high");
		expect(permissionTier("net.hosts:not a host")).toBeUndefined();
	});
});

describe("net host matching", () => {
	test("https is the default, a wildcard needs a subdomain, '*' never reaches a private address", () => {
		expect(matchNetHost(["api.example.org"], "https://api.example.org/x")?.entry).toBe("api.example.org");
		expect(matchNetHost(["api.example.org"], "http://api.example.org/x")).toBeUndefined();
		expect(matchNetHost(["*.example.org"], "https://a.example.org/")?.entry).toBe("*.example.org");
		expect(matchNetHost(["*.example.org"], "https://example.org/")).toBeUndefined();
		expect(matchNetHost(["*"], "https://10.0.0.1/")).toBeUndefined();
		expect(matchNetHost(["http://localhost:11434"], "http://localhost:11434/api")?.privateHost).toBe(true);
	});
});

describe("packages", () => {
	const files = [
		{ name: "manifest.json", data: enc.encode(JSON.stringify({ id: "a@b", main: { wasm: "plugin.wasm" } })) },
		{ name: "locale/en-US/plugin.ftl", data: enc.encode("hello = Hello\n") },
	];
	// a minimal wasm module: header + one custom section "x" (payload "hi")
	const tiny = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x01, 0x78, 0x68, 0x69]);

	test("a zip written by writeZip reads back with the same names and bytes", () => {
		const back = readZip(writeZip(files));
		expect(back.map((f) => f.name)).toEqual(files.map((f) => f.name));
		expect(back[1]!.data).toEqual(files[1]!.data);
	});

	test("entry names that leave the package are refused", () => {
		for (const bad of ["../x", "/abs", "a/../../b", "C:/x"]) expect(badEntryName(bad)).toBeDefined();
		expect(badEntryName("locale/en-US/plugin.ftl")).toBeUndefined();
		expect(() => readZip(writeZip([{ name: "../evil.txt", data: enc.encode("x") }]))).toThrow();
	});

	test("a single-file package gives back the files and the binary byte for byte", () => {
		const one = embedPackage(tiny, files);
		const back = extractPackage(one)!;
		expect(back.map((f) => f.name).sort()).toEqual(["locale/en-US/plugin.ftl", "manifest.json", "plugin.wasm"]);
		expect(back.find((f) => f.name === "plugin.wasm")!.data).toEqual(tiny);
		expect(stripPackage(one)).toEqual(tiny);
		expect(extractPackage(tiny)).toBeUndefined();
	});
});

// The client side of the `plugin_run` protocol (src/runner.ts) against test/fake-runner.ts, which speaks the same one-JSON-object-per-line
// protocol as gpui-rs/crates/zn-wasm-runtime/examples/plugin_run.rs. The Rust side is covered by that crate's own tests and the sample tests.
describe("plugin runner client", () => {
	const command = [process.execPath, join(import.meta.dir, "fake-runner.ts")];
	const open = (source: string, answers: Answers = {}) => openPluginRun(source, answers, { command, echoLog: false, openTimeoutMs: 20_000, callTimeoutMs: 20_000 });

	test("open, call, import, contributions and shutdown round-trip; every import is recorded", async () => {
		const p = await open("some/dir");
		try {
			expect(p.id).toBe("fake@test");
			expect(p.info.failure).toBeNull();
			expect(p.info.grants?.capabilities).toEqual(["library.read"]);
			expect(p.calledWith("log.write")[0]?.args).toEqual(["info", "starting"]);
			// bigint arguments are sent as numbers; options left undefined arrive as null
			expect(await p.call("extend-handlers", "on-menu-command", ["m", 7n, undefined])).toEqual({ echoed: ["m", 7, null], fn: "on-menu-command" });
			expect(p.calledWith("extend.register-menu")).toHaveLength(1);
			expect(await p.importHost("library", "count-items", [{}], { elevate: true })).toEqual({ elevate: true, args: [{}] });
			expect(p.calledWith("library.count-items")).toHaveLength(1);
			expect(await p.contributions()).toHaveLength(1);
		} finally {
			await p.shutdown();
		}
	});

	test("stubs answer imports: a value, a typed error, and a thrown Error that traps", async () => {
		const stubbed = await open("some/dir", { "extend.register-menu": () => ({ accepted: true }) });
		expect(stubbed.calledWith("extend.register-menu")[0]?.result).toEqual({ accepted: true });
		await stubbed.shutdown();

		const typed = await open("some/dir", {
			"extend.register-menu": () => {
				throw { tag: "unavailable", val: "no window" };
			},
		});
		expect(typed.calledWith("extend.register-menu")[0]?.error).toEqual({ tag: "unavailable", val: "no window" });
		await typed.shutdown();

		const trapped = await open("some/dir", {
			"extend.register-menu": () => {
				throw new Error("boom");
			},
		});
		expect(trapped.calledWith("extend.register-menu")[0]?.error).toBe("boom");
		await trapped.shutdown();
	});

	test("a plugin error rejects with its typed payload; a trap with its message", async () => {
		const p = await open("some/dir");
		try {
			const wit = await p.call("fails", "x").then(() => undefined, (e) => e);
			expect(wit).toBeInstanceOf(PluginRunError);
			expect(wit.message).toContain("invalid-argument (bad column)");
			expect(wit.payload).toEqual({ tag: "invalid-argument", val: "bad column" });
			const trap = await p.call("traps", "x").then(() => undefined, (e) => e);
			expect(trap.message).toContain("trap (unreachable)");
			const denied = await p.importHost("library", "denied").then(() => undefined, (e) => e);
			expect(denied.payload).toEqual({ tag: "permission-denied", val: "library.read" });
		} finally {
			await p.shutdown();
		}
	});

	test("a UI result the runtime found invalid is reported by uiProblem, a valid one is not", async () => {
		const p = await open("some/dir");
		try {
			expect(uiProblem(await p.call("ui", "mount", []))).toBe("unknown node kind");
			expect(uiProblem(await p.call("events", "on-locale-changed", ["en-US"]))).toBeUndefined();
			// the client adds the prop check of ui-tree.schema.json, which the runtime does not do
			expect(uiProblem(await p.call("ui-good", "mount", []))).toBeUndefined();
			expect(uiProblem(await p.call("ui-props", "mount", []))).toContain("bogusProp");
		} finally {
			await p.shutdown();
		}
	});

	test("a plugin that fails to start, or a package that cannot be read, rejects open", async () => {
		expect(await open("some/broken").then(() => undefined, (e) => e.message)).toContain("did not start: startup trapped");
		expect(await open("some/missing").then(() => undefined, (e) => e.message)).toContain("manifest.json not found");
	});
});

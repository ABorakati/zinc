import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { zipSync } from "fflate";
import { BOOTSTRAP_REASON, WORK_DIR_NAME, type PluginEnv, type PluginHostServices, type PluginWindow } from "../contract";
import {
	allowPluginSource,
	compareVersions,
	createMozXULElement,
	createPluginHost,
	defaultCorpusDir,
	hostInternals,
	incompatibility,
	loadPlugin,
	parsePrefsJs,
	registerModule,
	runLifecycle,
	setMainWindow,
	unloadPlugin,
} from "./index";

const scratch = mkdtempSync(join(tmpdir(), `${WORK_DIR_NAME}-loader-test-`));
const fixtures = join(scratch, "fixtures");
const logs: string[] = [];
let host: PluginHostServices;
let env: PluginEnv;
let calls: string[];

const enc = (s: string) => new TextEncoder().encode(s);
const manifest = (id: string, extra: object = {}) =>
	JSON.stringify({
		manifest_version: 2,
		name: `Test ${id}`,
		version: "1.2.3",
		applications: { zotero: { id, strict_min_version: "7.0", strict_max_version: "10.*" } },
		...extra,
	});

function makeXpi(name: string, files: Record<string, string>): string {
	const path = join(fixtures, `${name}.xpi`);
	writeFileSync(path, zipSync(Object.fromEntries(Object.entries(files).map(([k, v]) => [k, enc(v)]))));
	return path;
}

const BOOTSTRAP = `
var chromeHandle;
function install(d, r) { Zotero.calls.push("install:" + r); }
async function startup({ id, version, rootURI }, reason) {
	Zotero.calls.push("startup:" + reason + ":" + id + ":" + version);
	var aom = Components.classes["@mozilla.org/addons/addon-manager-startup;1"].getService(Components.interfaces.amIAddonManagerStartup);
	chromeHandle = aom.registerChrome(Services.io.newURI(rootURI + "manifest.json"), [["content", "tp", rootURI + "content/"], ["locale", "tp", "en-US", rootURI + "locale/en-US/"]]);
	const ctx = { rootURI }; ctx._globalThis = ctx;
	Services.scriptloader.loadSubScript(rootURI + "/content/main.js", ctx);
	Zotero.calls.push("ctx.answer:" + ctx.answer + ":" + ctx.helper());
	Zotero.calls.push("pref:" + Services.prefs.getIntPref("extensions.tp.n") + ":" + Services.prefs.getStringPref("extensions.tp.s"));
	Zotero.calls.push("resolved:" + (Services.io.newURI("chrome://tp/content/main.js").spec));
	Zotero.calls.push("version:" + Services.appinfo.platformVersion + ":" + Services.vc.compare(Zotero.version, "10.0"));
	Zotero.timerFired = false;
	setInterval(() => { Zotero.timerFired = true; }, 5);
}
function onMainWindowLoad({ window }, reason) { Zotero.calls.push("winload:" + typeof window.document); }
function onMainWindowUnload({ window }, reason) { Zotero.calls.push("winunload"); }
function shutdown(d, reason) { Zotero.calls.push("shutdown:" + reason); chromeHandle.destruct(); }
function uninstall(d, reason) { Zotero.calls.push("uninstall:" + reason); }
`;
const FILES = (id: string) => ({
	"manifest.json": manifest(id),
	"bootstrap.js": BOOTSTRAP,
	"prefs.js": `// defaults\npref("extensions.tp.n", 42);\npref("extensions.tp.s", "a \\"b\\" // not a comment");\npref("extensions.tp.b", true);`,
	"content/main.js": "var answer = 40 + 2;\nfunction helper() { return typeof process + typeof Bun + typeof require + typeof fetch; }",
	"locale/en-US/tp.ftl": "tp-hello = Hello { $name }\n    .label = Label here\n",
	"locale/fr/tp.ftl": "tp-hello = Bonjour { $name }\n",
});

beforeAll(() => {
	mkdirSync(fixtures, { recursive: true });
	allowPluginSource(fixtures);
	host = createPluginHost({
		request: async () => {
			throw new Error("no core in loader tests");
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
		log: (level, msg, id) => void logs.push(`${level}${id ? `[${id}]` : ""}: ${msg}`),
	});
	calls = [];
	const zotero: Record<string, unknown> = { version: "10.0.0", calls };
	env = { host, zotero };
});
afterAll(() => rmSync(scratch, { recursive: true, force: true }));

describe("prefs.js", () => {
	test("parses pref() calls, skipping comments and honouring escapes", () => {
		const p = parsePrefsJs(`/* a */ pref("a.b", 1); // pref("no", 2)\n pref('c', "x\\ty");\nuser_pref("d", false); pref("e", -1.5);`);
		expect(p).toEqual({ "a.b": 1, c: "x\ty", d: false, e: -1.5 });
	});
});

describe("versions", () => {
	test("compare with wildcards", () => {
		expect(compareVersions("10.0.0", "10.*")).toBeLessThan(0);
		expect(compareVersions("10.0.0", "7.1.*")).toBeGreaterThan(0);
		expect(compareVersions("7.0", "7.0.0")).toBe(0);
	});
	test("range check reads applications or browser_specific_settings", () => {
		const m = { manifest_version: 2, name: "x", version: "1", applications: { zotero: { id: "a", strict_max_version: "7.1.*" } } };
		expect(incompatibility(m, "10.0.0")).toContain("<= 7.1.*");
		const b = {
			manifest_version: 2,
			name: "x",
			version: "1",
			browser_specific_settings: { zotero: { id: "a", strict_min_version: "11" } },
		};
		expect(incompatibility(b, "10.0.0")).toContain(">= 11");
		expect(incompatibility({ manifest_version: 2, name: "x", version: "1" }, "10.0.0")).toBeNull();
	});
});

describe("safety", () => {
	test("refuses a source outside the corpus", async () => {
		await expect(loadPlugin(join(tmpdir(), "elsewhere.xpi"), env)).rejects.toThrow(/outside the plugin corpus/);
	});
	test("rejects zip-slip entries", async () => {
		const path = join(fixtures, "slip.xpi");
		writeFileSync(path, zipSync({ "manifest.json": enc(manifest("slip@x")), "../evil.txt": enc("x") }));
		await expect(loadPlugin(path, env)).rejects.toThrow(/unsafe path/);
		expect(existsSync(join(scratch, "work", "evil.txt"))).toBe(false);
	});
	test("manifest without an id is an error", async () => {
		const path = makeXpi("noid", {
			"manifest.json": JSON.stringify({ manifest_version: 2, name: "n", version: "1" }),
			"bootstrap.js": "",
		});
		await expect(loadPlugin(path, env)).rejects.toThrow(/no applications.zotero.id/);
	});
});

describe("fixture plugin lifecycle", () => {
	test("loads, runs hooks with reasons, and cleans up on shutdown", async () => {
		const xpi = makeXpi("tp", FILES("tp@example.com"));
		const plugin = await loadPlugin(xpi, env);
		expect(plugin.state).toBe("loaded");
		expect(plugin.id).toBe("tp@example.com");
		expect(plugin.rootURI.startsWith("file:///")).toBe(true);
		expect(plugin.rootURI.endsWith("/")).toBe(true);
		expect(plugin.prefDefaults).toEqual({
			"extensions.tp.n": 42,
			"extensions.tp.s": 'a "b" // not a comment',
			"extensions.tp.b": true,
		});
		expect(host.prefs.get("extensions.tp.n")).toBe(42);
		expect(plugin.ftlFiles.length).toBe(2);
		expect(host.plugins().map((p) => p.id)).toContain("tp@example.com");

		let sawShutdown = "";
		host.onPluginShutdown((id) => void (sawShutdown = id));
		(env.zotero.calls as string[]).length = 0;
		const log = env.zotero.calls as string[];
		env.zotero.calls = log;

		await runLifecycle(plugin, "install", BOOTSTRAP_REASON.ADDON_INSTALL);
		await runLifecycle(plugin, "startup", BOOTSTRAP_REASON.APP_STARTUP);
		expect(plugin.error).toBeUndefined();
		expect(plugin.state).toBe("started");
		// reason constants, manifest data, loadSubScript target semantics, prefs, chrome:// resolution, Services
		expect(log).toContain("install:5");
		expect(log).toContain("startup:1:tp@example.com:1.2.3");
		expect(log).toContain("ctx.answer:42:undefinedundefinedundefinedundefined");
		expect(log).toContain('pref:42:a "b" // not a comment');
		expect(log).toContain("resolved:chrome://tp/content/main.js");
		expect(log).toContain("version:140.0:0");
		expect(host.resolveURI("chrome://tp/content/main.js")).toBe(join(plugin.rootDir, "content", "main.js"));
		expect(host.resolveURI("chrome://tp/content/../../manifest.json")).toBeNull();
		expect(host.resolveURI("file:///C:/Windows/system.ini")).toBeNull();
		// Fluent: preferred locale wins, attributes are keyed without the dot
		expect(host.l10n.format("tp-hello", { name: "Ada" })).toEqual({ value: "Hello Ada", attributes: { label: "Label here" } });
		expect(host.l10n.format("nope")).toBeNull();

		// a window arrives after startup: onMainWindowLoad runs for the started plugin
		const win = { document: {}, closed: false } as unknown as PluginWindow;
		setMainWindow(host, win);
		await runLifecycle(plugin, "onMainWindowLoad", BOOTSTRAP_REASON.APP_STARTUP);
		expect(log).toContain("winload:object");

		await new Promise((r) => setTimeout(r, 30));
		expect(env.zotero.timerFired).toBe(true);

		await runLifecycle(plugin, "shutdown", BOOTSTRAP_REASON.APP_SHUTDOWN);
		expect(plugin.state).toBe("shutdown");
		expect(log).toContain("winunload"); // Zinc quitting: the window goes away first
		expect(log).toContain("shutdown:2");
		expect(sawShutdown).toBe("tp@example.com");
		expect(host.resolveURI("chrome://tp/content/main.js")).toBeNull(); // chromeHandle.destruct()
		env.zotero.timerFired = false;
		await new Promise((r) => setTimeout(r, 30));
		expect(env.zotero.timerFired).toBe(false); // the interval was stopped

		await runLifecycle(plugin, "uninstall", BOOTSTRAP_REASON.ADDON_UNINSTALL);
		// a shut-down plugin stays "shutdown": uninstall only runs on a loaded/started one in practice
		setMainWindow(host, null);
		await unloadPlugin(plugin);
		expect(host.plugins().map((p) => p.id)).not.toContain("tp@example.com");
	});

	test("startup does not also run onMainWindowLoad for a window that is already open (as in Zotero)", async () => {
		const xpi = makeXpi("tp2", FILES("tp2@example.com"));
		const plugin = await loadPlugin(xpi, env);
		const log = env.zotero.calls as string[];
		log.length = 0;
		setMainWindow(host, { document: {}, closed: false } as unknown as PluginWindow);
		await runLifecycle(plugin, "startup", BOOTSTRAP_REASON.APP_STARTUP);
		expect(plugin.error).toBeUndefined();
		expect(plugin.state).toBe("started");
		expect(log).not.toContain("winload:object"); // the plugin adds itself to open windows from startup
		await unloadPlugin(plugin);
		expect(log).not.toContain("winunload"); // disabling: the plugin's own shutdown removes its UI
		setMainWindow(host, null);
	});

	test("a plugin whose startup threw still has its registrations dropped on shutdown", async () => {
		const xpi = makeXpi("half", {
			"manifest.json": manifest("half@example.com"),
			"bootstrap.js": "function startup() { Zotero.calls.push('half-registered'); throw new Error('half way'); }",
		});
		const dropped: string[] = [];
		const off = host.onPluginShutdown((id) => dropped.push(id));
		const plugin = await loadPlugin(xpi, env);
		await runLifecycle(plugin, "startup", BOOTSTRAP_REASON.APP_STARTUP);
		expect(plugin.state).toBe("failed");
		await runLifecycle(plugin, "shutdown", BOOTSTRAP_REASON.ADDON_DISABLE);
		expect(dropped).toEqual(["half@example.com"]);
		off();
		await unloadPlugin(plugin);
	});

	test("a throwing startup marks the plugin failed and later hooks are skipped", async () => {
		const xpi = makeXpi("bad", {
			"manifest.json": manifest("bad@example.com"),
			"bootstrap.js": "function startup() { throw new Error('boom'); } function shutdown() { Zotero.calls.push('bad-shutdown'); }",
		});
		const plugin = await loadPlugin(xpi, env);
		await runLifecycle(plugin, "startup", 1);
		expect(plugin.state).toBe("failed");
		expect(plugin.error).toContain("boom");
		const before = (env.zotero.calls as string[]).length;
		await runLifecycle(plugin, "shutdown", 2);
		expect((env.zotero.calls as string[]).length).toBe(before);
	});

	test("a bootstrap.js syntax error is reported as failed at load", async () => {
		const xpi = makeXpi("syn", { "manifest.json": manifest("syn@example.com"), "bootstrap.js": "function (" });
		const plugin = await loadPlugin(xpi, env);
		expect(plugin.state).toBe("failed");
		expect(plugin.error).toContain("bootstrap.js");
	});

	test("an out-of-range plugin is incompatible and never runs", async () => {
		const xpi = makeXpi("old", {
			"manifest.json": JSON.stringify({
				manifest_version: 2,
				name: "Old",
				version: "1",
				applications: { zotero: { id: "old@example.com", strict_max_version: "7.1.*" } },
			}),
			"bootstrap.js": "Zotero.calls.push('old-loaded'); function startup() { Zotero.calls.push('old-startup'); }",
		});
		const plugin = await loadPlugin(xpi, env);
		expect(plugin.state).toBe("incompatible");
		expect(plugin.error).toContain("7.1.*");
		await runLifecycle(plugin, "startup", 1);
		expect(env.zotero.calls as string[]).not.toContain("old-startup");
		expect(env.zotero.calls as string[]).not.toContain("old-loaded");
	});
});

describe("sandbox", () => {
	let sb: PluginEnv["zotero"];
	let plugin: Awaited<ReturnType<typeof loadPlugin>>;
	beforeAll(async () => {
		sb = env.zotero;
		const xpi = makeXpi("sbx", { "manifest.json": manifest("sbx@example.com"), "bootstrap.js": "" });
		plugin = await loadPlugin(xpi, env);
	});
	const run = (code: string) => plugin.sandbox.run(code, "test");

	test("only the provided globals exist", () => {
		expect(
			run("[typeof process, typeof Bun, typeof require, typeof fetch, typeof import_meta, typeof Buffer, typeof module].join()"),
		).toBe("undefined,undefined,undefined,undefined,undefined,undefined,undefined");
		expect(
			run(
				"[typeof Zotero, typeof Services, typeof ChromeUtils, typeof Components, typeof Cc, typeof Ci, typeof IOUtils, typeof PathUtils].join()",
			),
		).toBe("object,object,object,object,object,object,object,object");
		expect(sb).toBeDefined();
	});

	test("IOUtils reads inside the work dir, writes only to data/profile/tmp, and refuses anything else", async () => {
		const own = join(plugin.rootDir, "manifest.json");
		expect(await run(`IOUtils.readUTF8(${JSON.stringify(own)})`)).toContain("sbx@example.com");
		const dataFile = join(host.dataDir, "x", "a.txt");
		await run(`IOUtils.writeUTF8(${JSON.stringify(dataFile)}, "hi")`);
		expect(readFileSync(dataFile, "utf8")).toBe("hi");
		expect(await run(`IOUtils.exists(${JSON.stringify(dataFile)})`)).toBe(true);
		// outside reads and writes, and writes into plugin code, are denied
		const outside = join(scratch, "fixtures", "tp.xpi");
		await expect(run(`IOUtils.read(${JSON.stringify(outside)})`)).rejects.toThrow(/not permitted/);
		await expect(run(`IOUtils.writeUTF8(${JSON.stringify(join(plugin.rootDir, "bootstrap.js"))}, "x")`)).rejects.toThrow(
			/not permitted/,
		);
		await expect(run(`IOUtils.writeUTF8(${JSON.stringify(join(scratch, "work", "prefs.json"))}, "{}")`)).rejects.toThrow(
			/not permitted/,
		);
		// bytes come back as the plugin realm's Uint8Array
		await run(`IOUtils.write(${JSON.stringify(join(host.dataDir, "b.bin"))}, new Uint8Array([1,2,3]))`);
		expect(
			await run(`IOUtils.read(${JSON.stringify(join(host.dataDir, "b.bin"))}).then(b => b instanceof Uint8Array && b.length)`),
		).toBe(3);
	});

	test("ChromeUtils: provided module, builtin, and an unsupported stand-in", () => {
		registerModule(host, "chrome://zotero/content/Fake.mjs", { Fake: { ok: 1 } });
		expect(run(`ChromeUtils.importESModule("chrome://zotero/content/Fake.mjs").Fake.ok`)).toBe(1);
		expect(run(`ChromeUtils.importESModule("resource://gre/modules/Services.sys.mjs").Services === Services`)).toBe(true);
		expect(() =>
			run(
				`const { HiddenBrowser } = ChromeUtils.importESModule("chrome://zotero/content/HiddenBrowser.mjs"); HiddenBrowser.create()`,
			),
		).toThrow(/not supported in Zinc/);
		expect(logs.some((l) => l.includes("module not provided by Zinc"))).toBe(true);
		expect(() => run(`Services.cookies.add(1)`)).toThrow(/Services.cookies.add is not supported/);
	});

	test("Services.prefs and the shared store agree, including observers", () => {
		const seen: string[] = [];
		host.prefs.setDefault("extensions.zotero.sbx.x", 1);
		expect(run(`Services.prefs.getIntPref("extensions.zotero.sbx.x")`)).toBe(1);
		plugin.sandbox.global.__seen = (n: string) => seen.push(n);
		run(`Services.prefs.addObserver("extensions.zotero.sbx.", { observe(s, t, d) { __seen(t + ":" + d); } })`);
		run(`Services.prefs.setIntPref("extensions.zotero.sbx.x", 7)`);
		expect(host.prefs.get("extensions.zotero.sbx.x")).toBe(7);
		expect(seen).toEqual(["nsPref:changed:extensions.zotero.sbx.x"]);
		host.prefs.clear("extensions.zotero.sbx.x");
	});

	test("loadSubScript with a target keeps var/assignments on the target and still sees sandbox globals", () => {
		const f = join(plugin.rootDir, "t.js");
		writeFileSync(f, "var a = 1; b = Zotero.version; this.c = typeof Services; (function(){ var local = 5; })();");
		run(`var tgt = {}; Services.scriptloader.loadSubScript(${JSON.stringify(plugin.rootURI + "t.js")}, tgt)`);
		expect(run("JSON.stringify(tgt)")).toBe('{"a":1,"b":"10.0.0","c":"object"}');
		expect(run("typeof a + typeof b + typeof local")).toBe("undefinedundefinedundefined");
	});

	test("MozXULElement.insertFTLIfNeeded registers a plugin's .ftl by file name", () => {
		const f = join(plugin.rootDir, "locale", "en-US");
		mkdirSync(f, { recursive: true });
		writeFileSync(join(f, "late.ftl"), "late-id = Late string\n");
		const moz = createMozXULElement(host);
		plugin.ftlFiles.push(join(f, "late.ftl"));
		moz.insertFTLIfNeeded("late.ftl");
		expect(host.l10n.format("late-id")?.value).toBe("Late string");
	});

	test("host.fetch refuses file URLs and the user's own loopback ports", async () => {
		await expect(host.fetch("file:///C:/Windows/system.ini")).rejects.toThrow(/blocked/);
		await expect(host.fetch("http://127.0.0.1:23119/api")).rejects.toThrow(/blocked port/);
		await expect(host.fetch("http://localhost:23120/")).rejects.toThrow(/blocked port/);
		expect(hostInternals(host).workDir).toBe(join(scratch, "work"));
	});
});

describe("real plugin corpus (skipped when absent)", () => {
	const corpus = defaultCorpusDir();
	const have = existsSync(join(corpus, "make-it-red", "bootstrap.js"));
	const t = have ? test : test.skip;

	t("make-it-red: incompatible by range, runs its full lifecycle when forced", async () => {
		const zlog: string[] = [];
		const fake: Record<string, unknown> = {
			version: "10.0.0",
			debug: (m: string) => void zlog.push(m),
			getMainWindows: () => [],
			Prefs: { get: (k: string) => host.prefs.get(k) },
			PreferencePanes: { register: (o: { pluginID: string }) => void zlog.push(`pane:${o.pluginID}`) },
		};
		const e2: PluginEnv = { host, zotero: fake };
		const strict = await loadPlugin(join(corpus, "make-it-red"), e2);
		expect(strict.state).toBe("incompatible");
		await runLifecycle(strict, "startup", 1);
		expect(zlog).toEqual([]);

		const p = await loadPlugin(join(corpus, "make-it-red"), e2, { ignoreCompat: true });
		expect(p.state).toBe("loaded");
		expect(p.prefDefaults).toEqual({ "extensions.make-it-red.intensity": 100 });
		expect(p.ftlFiles.some((f) => f.endsWith("make-it-red.ftl"))).toBe(true);
		await runLifecycle(p, "startup", BOOTSTRAP_REASON.APP_STARTUP);
		expect(p.error).toBeUndefined();
		expect(p.state).toBe("started");
		expect(zlog).toContain("pane:make-it-red@example.com");
		expect(zlog).toContain("Make It Red: Host is foo.com");
		expect(zlog).toContain("Make It Red: Intensity is 100");
		await runLifecycle(p, "shutdown", BOOTSTRAP_REASON.ADDON_DISABLE);
		expect(p.state).toBe("shutdown");
		await unloadPlugin(p);
		await unloadPlugin(strict);
	});

	t("the five real plugins unpack, read manifest/prefs/Fluent and evaluate bootstrap.js", async () => {
		const expected: Record<string, string> = {
			"actions-tags": "zoterotag@euclpts.com",
			"better-notes": "Knowledge4Zotero@windingwind.com",
			linter: "zotero-format-metadata@northword.cn",
			"pdf-translate": "zoteropdftranslate@euclpts.com",
			reference: "zoteroreference@polygon.org",
		};
		for (const [dir, id] of Object.entries(expected)) {
			const p = await loadPlugin(join(corpus, dir), { host, zotero: { version: "10.0.0" } });
			expect(p.id).toBe(id);
			expect(p.state).toBe("loaded");
			expect(Object.keys(p.prefDefaults).length).toBeGreaterThan(0);
			expect(p.ftlFiles.length).toBeGreaterThan(0);
			expect(existsSync(join(p.rootDir, "bootstrap.js"))).toBe(true);
			expect(typeof p.sandbox.run("typeof startup", "t")).toBe("string");
			expect(p.sandbox.run("typeof startup", "t")).toBe("function");
			await unloadPlugin(p);
		}
	});
});

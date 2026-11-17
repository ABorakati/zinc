import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createIOUtils, createPathUtils, createZoteroGlobal, zoteroInternalsEx } from "./index";
import { makeTestHost, type TestHost } from "./testkit";

// A real core (core/src/api.ts handleApi) on a throwaway database; HTTP goes to a loopback Bun.serve.
let t: TestHost;
let Z: any;
let server: ReturnType<typeof Bun.serve>;
let baseUrl: string;
const seen: { method: string; url: string; body: string; headers: Headers }[] = [];

beforeAll(async () => {
	server = Bun.serve({
		port: 0,
		hostname: "127.0.0.1",
		async fetch(req) {
			const u = new URL(req.url);
			seen.push({ method: req.method, url: req.url, body: await req.text(), headers: req.headers });
			if (u.pathname === "/json") return Response.json({ a: 1 });
			if (u.pathname === "/bin") return new Response(new Uint8Array([1, 2, 3]));
			if (u.pathname === "/404") return new Response("nope", { status: 404 });
			if (u.pathname === "/slow") {
				await Bun.sleep(300);
				return new Response("late");
			}
			return new Response("hello", { headers: { "X-Test": "yes" } });
		},
	});
	baseUrl = `http://127.0.0.1:${server.port}`;
	t = await makeTestHost();
	Z = createZoteroGlobal(t.host);
	await Z.initializationPromise;
});
afterAll(() => {
	server.stop(true);
	t.close();
});

describe("basics", () => {
	test("version, platform, promises", async () => {
		expect(Z.version).toBe("10.0.0");
		expect(Z.Libraries.userLibraryID).toBe(1);
		expect(Z.Libraries.get(1).name).toBeTruthy();
		const d = Z.Promise.defer();
		setTimeout(() => d.resolve(5), 1);
		expect(await d.promise).toBe(5);
		const t0 = Date.now();
		await Z.Promise.delay(20);
		expect(Date.now() - t0).toBeGreaterThanOrEqual(15);
		expect(
			await Z.Promise.coroutine(function* () {
				return (yield Promise.resolve(2)) as number;
			})(),
		).toBe(2);
	});
	test("ui ready promise resolves on markReady", async () => {
		let done = false;
		void Z.uiReadyPromise.then(() => (done = true));
		await Bun.sleep(10);
		expect(done).toBe(false);
		zoteroInternalsEx(Z).markReady("ui");
		await Z.uiReadyPromise;
		expect(done).toBe(true);
	});
	test("schema lookups", () => {
		expect(Z.ItemTypes.getID("book")).toBeGreaterThan(0);
		expect(Z.ItemTypes.getName(Z.ItemTypes.getID("book"))).toBe("book");
		expect(Z.ItemFields.isValidForType("title", "book")).toBe(true);
		expect(Z.CreatorTypes.getID("author")).toBeGreaterThan(0);
	});
});

describe("items", () => {
	let id: number;
	let seenEvents: string[] = [];
	test("create, notify, sync get", async () => {
		Z.Notifier.registerObserver(
			{ notify: (e: string, ty: string, ids: number[]) => void seenEvents.push(`${e}/${ty}/${ids.join(",")}`) },
			["item"],
			"test",
		);
		const it = new Z.Item("journalArticle");
		it.setField("title", "Deep learning for surgery");
		it.setField("date", "2024-03-02");
		it.setCreators([{ firstName: "Ada", lastName: "Lovelace", fieldMode: 0, creatorType: "author" }]);
		it.addTag("ml");
		id = await it.saveTx({ undoAction: "x" });
		expect(typeof id).toBe("number");
		expect(it.key).toMatch(/^[A-Za-z0-9]{8}$/);
		await Bun.sleep(5);
		expect(seenEvents).toContain(`add/item/${id}`);
		const got = Z.Items.get(id);
		expect(got).toBe(it);
		expect(got.getField("title")).toBe("Deep learning for surgery");
		expect(got.getField("year")).toBe("2024");
		expect(got.getField("firstCreator")).toBe("Lovelace");
		expect(got.getTags()).toEqual([{ tag: "ml", type: 0 }]);
		expect(got.isRegularItem()).toBe(true);
		expect(Z.Items.getByLibraryAndKey(1, it.key)).toBe(it);
		expect(Z.Items.get(99999)).toBe(false);
	});
	test("modify via setField/tags/saveTx hits the core", async () => {
		const it = Z.Items.get(id);
		expect(it.saveTx()).resolves.toBe(false); // no changes
		it.setField("title", "Deep learning in surgery");
		it.addTag("surgery");
		it.removeTag("ml");
		seenEvents = [];
		await it.saveTx();
		const detail = await t.api("GET", `/items/${it.key}`);
		expect(detail.data.title).toBe("Deep learning in surgery");
		expect(detail.tags.map((x: any) => x.tag)).toEqual(["surgery"]);
		await Bun.sleep(5);
		expect(seenEvents).toContain(`modify/item/${id}`);
		expect(it.getField("dateModified")).toMatch(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/);
	});
	test("getAsync upgrades list-row items; bad field throws", async () => {
		const rows = await t.api("GET", "/items?sort=dateAdded&dir=asc&limit=10&include=creators,tags");
		const row = zoteroInternalsEx(Z).itemFromRow(rows.items[0]) as any;
		expect(row.key).toBe(Z.Items.get(id).key);
		const full = await Z.Items.getAsync(row.id);
		expect(full.getField("date")).toBe("2024-03-02");
		expect(() => full.setField("notAField", "x")).toThrow();
		expect(full.toJSON().itemType).toBe("journalArticle");
		expect(full.getDisplayTitle()).toBe("Deep learning in surgery");
	});
	test("children: note + attachment via parentID, getNotes/getAttachments after loadAllData", async () => {
		const parent = Z.Items.get(id);
		const note = new Z.Item("note");
		note.parentID = parent.id;
		note.setNote("<p>Hello <b>world</b></p>");
		const nid = await note.saveTx();
		await parent.loadAllData(true);
		expect(parent.getNotes()).toEqual([nid]);
		expect(Z.Items.get(nid).getNoteTitle()).toBe("Hello world");
		expect(Z.Items.get(nid).parentID).toBe(parent.id);
		expect(Z.Items.getTopLevel([Z.Items.get(nid)])).toEqual([parent]);
		const full = await Z.Items.getAsync(nid);
		expect(full.getNote()).toContain("world");
		expect(await parent.getBestAttachment()).toBe(false);
	});
	test("editing a row without tags loaded refuses to clobber", () => {
		const it = new Z.Item("book");
		it._level = "row";
		expect(() => it.addTag("x")).toThrow(/loadAllData/);
	});
	test("eraseTx trashes and fires delete", async () => {
		const it = new Z.Item("book");
		it.setField("title", "Doomed");
		const eid = await it.saveTx();
		const evs: string[] = [];
		Z.Notifier.registerObserver(
			{ notify: (e: string, _t: string, _ids: number[], extra: any) => void evs.push(`${e}:${extra[eid]?.key ?? ""}`) },
			["item"],
			"t2",
		);
		await it.eraseTx();
		await Bun.sleep(5);
		expect(evs).toEqual([`delete:${it.key}`]);
		expect(Z.Items.get(eid)).toBe(false);
		expect((await t.api("GET", `/items/${it.key}`)).data.deleted).toBe(1);
	});
	test("getAll lists top-level items", async () => {
		const all = await Z.Items.getAll(1, true);
		expect(all.length).toBeGreaterThanOrEqual(1);
		expect(all.every((i: any) => i.isTopLevelItem)).toBe(true);
	});
});

describe("collections and search", () => {
	test("create collection, add item, search by collection/tag/text", async () => {
		const col = new Z.Collection();
		col.name = "Reading";
		col.libraryID = 1;
		const cid = await col.saveTx();
		expect(Z.Collections.get(cid)).toBe(col);
		const it = new Z.Item("book");
		it.setField("title", "Searchable Zebra");
		it.addTag("zoo");
		const iid = await it.saveTx();
		col.addItem(iid);
		await col.saveTx();
		expect(it.inCollection(cid)).toBe(true);
		expect(it.getCollections()).toEqual([cid]);
		expect(col.hasItem(it)).toBe(true);
		const kids = await col.getChildItems(true);
		expect(kids).toEqual([iid]);

		const s = new Z.Search();
		s.addCondition("quicksearch-titleCreatorYear", "contains", "zebra");
		expect(await s.search()).toEqual([iid]);
		const s2 = new Z.Search();
		s2.addCondition("collection", "is", col.key);
		s2.addCondition("tag", "is", "zoo");
		expect(await s2.search()).toEqual([iid]);
		const s3 = new Z.Search();
		s3.addCondition("fileTypeID", "is", "1");
		expect(s3.search()).rejects.toThrow(/not supported/);

		it.removeFromCollection(cid);
		await it.saveTx();
		expect(await col.getChildItems(true)).toEqual([]);
		await col.eraseTx();
		expect(Z.Collections.get(cid)).toBe(false);
	});
});

describe("prefs", () => {
	test("global vs zotero branch, observer, clear", () => {
		Z.Prefs.set("extensions.myplugin.x", 5, true);
		expect(t.prefs.get("extensions.myplugin.x")).toBe(5);
		Z.Prefs.set("foo", "bar");
		expect(t.prefs.get("extensions.zotero.foo")).toBe("bar");
		expect(Z.Prefs.get("foo")).toBe("bar");
		const seen: unknown[] = [];
		const oid = Z.Prefs.registerObserver("extensions.myplugin.x", (v: unknown) => seen.push(v), true);
		Z.Prefs.set("extensions.myplugin.x", 6, true);
		Z.Prefs.unregisterObserver(oid);
		Z.Prefs.set("extensions.myplugin.x", 7, true);
		expect(seen).toEqual([6]);
		Z.Prefs.clear("extensions.myplugin.x", true);
		expect(Z.Prefs.get("extensions.myplugin.x", true)).toBeUndefined();
		expect(() => Z.Prefs.set("bad", { a: 1 })).toThrow();
	});
});

describe("notifier", () => {
	test("type filter, priority, unregister, observer errors are logged", async () => {
		const order: string[] = [];
		const a = Z.Notifier.registerObserver({ notify: () => void order.push("late") }, ["collection"], "a", 200);
		Z.Notifier.registerObserver({ notify: () => void order.push("early") }, ["collection"], "b", 10);
		Z.Notifier.registerObserver(
			{
				notify: () => {
					throw new Error("boom");
				},
			},
			["collection"],
			"c",
			50,
		);
		Z.Notifier.registerObserver({ notify: () => void order.push("item!") }, ["item"], "d");
		await Z.Notifier.trigger("modify", "collection", [1]);
		expect(order).toEqual(["early", "late"]);
		expect(t.logs.some((l) => l.level === "error" && l.message.includes("boom"))).toBe(true);
		Z.Notifier.unregisterObserver(a);
		order.length = 0;
		await Z.Notifier.trigger("modify", "collection", [1]);
		expect(order).toEqual(["early"]);
	});
});

describe("HTTP", () => {
	test("text, json, arraybuffer, headers, body", async () => {
		const r = await Z.HTTP.request("GET", baseUrl + "/x");
		expect(r.status).toBe(200);
		expect(r.responseText).toBe("hello");
		expect(r.getResponseHeader("x-test")).toBe("yes");
		const j = await Z.HTTP.request("GET", baseUrl + "/json", { responseType: "json" });
		expect(j.response).toEqual({ a: 1 });
		const b = await Z.HTTP.request("GET", baseUrl + "/bin", { responseType: "arraybuffer" });
		expect(new Uint8Array(b.response)).toEqual(new Uint8Array([1, 2, 3]));
		await Z.HTTP.request("POST", baseUrl + "/p", { body: { q: 1 }, headers: { "X-A": "1" } });
		const last = seen[seen.length - 1];
		expect(last.method).toBe("POST");
		expect(last.body).toBe('{"q":1}');
		expect(last.headers.get("content-type")).toBe("application/json");
		expect(last.headers.get("x-a")).toBe("1");
	});
	test("successCodes and failure exception", async () => {
		const err: any = await Z.HTTP.request("GET", baseUrl + "/404").catch((e: unknown) => e);
		expect(err.status).toBe(404);
		expect(err.message).toContain("failed with status 404");
		expect(err.xmlhttp.responseText).toBe("nope");
		expect((await Z.HTTP.request("GET", baseUrl + "/404", { successCodes: [404] })).status).toBe(404);
		expect((await Z.HTTP.request("GET", baseUrl + "/404", { successCodes: false })).status).toBe(404);
		expect(Z.HTTP.request("GET", baseUrl + "/x", { responseType: "document" })).rejects.toThrow(/not supported/);
	});
	test("timeout", async () => {
		const err: any = await Z.HTTP.request("GET", baseUrl + "/slow", { timeout: 50 }).catch((e: unknown) => e);
		expect(err.name).toContain("TimeoutException");
	});
	test("chrome:// and resource:// read the plugin's own packaged files (Actions & Tags loads its icons this way)", async () => {
		const icon = join(t.host.dataDir, "pkg", "icon.svg");
		mkdirSync(join(t.host.dataDir, "pkg"), { recursive: true });
		writeFileSync(icon, "<svg/>");
		const resolve = t.host.resolveURI;
		t.host.resolveURI = (u: string) => (u === "chrome://myplug/content/icon.svg" ? icon : null);
		try {
			const r = await Z.HTTP.request("GET", "chrome://myplug/content/icon.svg");
			expect(r.status).toBe(200);
			expect(r.responseText).toBe("<svg/>");
			// outside what the plugin registered: a 404, as Zotero gives for a missing chrome file
			const err: any = await Z.HTTP.request("GET", "chrome://other/content/x.js").catch((e: unknown) => e);
			expect(err.status).toBe(404);
			// other schemes still go to host.fetch and fail there (the app's guarded fetch allows http(s) only)
			await expect(Z.HTTP.request("GET", "ftp://example.org/x")).rejects.toThrow();
		} finally {
			t.host.resolveURI = resolve;
		}
	});
});

describe("file access is confined", () => {
	test("Zotero.File inside dataDir, refused outside", async () => {
		const p = join(t.host.dataDir, "sub", "a.txt");
		await Z.File.putContentsAsync(p, "héllo");
		expect(await Z.File.getContentsAsync(p)).toBe("héllo");
		expect(await Z.File.getBinaryContentsAsync(p)).toHaveLength(6);
		expect(Z.File.pathToFile(p).exists()).toBe(true);
		await expect(Z.File.putContentsAsync(join(t.workDir, "outside.txt"), "x")).rejects.toThrow(/outside/);
		await expect(Z.File.getContentsAsync(join(t.workDir, "library.sqlite"))).rejects.toThrow(/outside/);
		await expect(Z.File.putContentsAsync(join(t.host.dataDir, "..", "escape.txt"), "x")).rejects.toThrow(/outside/);
		await expect(Z.File.getContentsAsync("relative/path")).rejects.toThrow(/absolute/);
		expect(existsSync(join(t.workDir, "escape.txt"))).toBe(false);
	});
	test("a symlink cannot lead out", async () => {
		const outside = join(t.workDir, "secret");
		mkdirSync(outside, { recursive: true });
		writeFileSync(join(outside, "s.txt"), "secret");
		try {
			symlinkSync(outside, join(t.host.dataDir, "link"), "junction");
		} catch {
			return; // cannot create links here
		}
		await expect(Z.File.getContentsAsync(join(t.host.dataDir, "link", "s.txt"))).rejects.toThrow(/outside/);
	});
	test("IOUtils / PathUtils polyfills", async () => {
		const io = createIOUtils(t.host);
		const pu = createPathUtils(t.host);
		const f = pu.join(t.host.dataDir, "io", "x.json");
		await io.writeJSON(f, { a: 1 });
		expect(await io.readJSON(f)).toEqual({ a: 1 });
		expect(await io.exists(f)).toBe(true);
		expect((await io.getChildren(pu.parent(f)!)).length).toBe(1);
		expect((await io.stat(f)).type).toBe("regular");
		await io.remove(f);
		expect(await io.exists(f)).toBe(false);
		await expect(io.readUTF8(f)).rejects.toThrow();
		await expect(io.writeUTF8(join(t.workDir, "no.txt"), "x")).rejects.toThrow(/outside/);
		expect(pu.filename("/a/b/c.txt")).toBe("c.txt");
		expect(pu.profileDir).toBe(t.host.profileDir);
	});
});

describe("Utilities and Date", () => {
	test("helpers", () => {
		const U = Z.Utilities;
		expect(U.randomString(12)).toHaveLength(12);
		expect(U.randomString(8)).toMatch(new RegExp(`^[${U.allowedKeyChars}]{8}$`));
		expect(U.cleanDOI("doi:10.1000/xyz123.")).toBe("10.1000/xyz123");
		expect(U.cleanDOI("none")).toBe(false);
		expect(U.capitalizeName("jOHN o'neil")).toBe("John O'Neil");
		expect(U.capitalizeTitle("the cat in the hat", true)).toBe("The Cat in the Hat");
		expect(U.trimInternal("  a \n  b ")).toBe("a b");
		expect(U.htmlSpecialChars("<a&b>")).toBe("&lt;a&amp;b&gt;");
		expect(U.unescapeHTML("&lt;&#65;&amp;")).toBe("<A&");
		expect(U.Internal.md5("abc")).toBe("900150983cd24fb0d6963f7d28e17f72");
		expect(U.Internal.extractExtraFields("Original Date: 1999\nsome text").fields.get("Original Date")).toBe("1999");
		expect(U.arrayDiff([1, 2, 3], [2])).toEqual([1, 3]);
	});
	test("Zotero.Date", () => {
		const D = Z.Date;
		expect(D.strToISO("March 5, 2021")).toBe("2021-03-05");
		expect(D.strToISO("2021-03")).toBe("2021-03");
		expect(D.strToDate("5 Mar 2021")).toMatchObject({ year: 2021, month: 2, day: 5 });
		expect(D.dateToSQL(new Date(Date.UTC(2020, 0, 2, 3, 4, 5)), true)).toBe("2020-01-02 03:04:05");
		expect(D.sqlToDate("2020-01-02 03:04:05", true).toISOString()).toBe("2020-01-02T03:04:05.000Z");
	});
});

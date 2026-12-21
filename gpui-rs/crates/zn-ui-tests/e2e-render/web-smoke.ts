// Headless-browser smoke test for Zinc's browser edition and MV3 extension (`webci-8`).
// Really executes `gpui-rs/crates/zn-gpui-web/bootstrap.js`, `extension-bridge.js`, `offscreen.js`,
// `db-worker.js`, `zn-gpui-web` WASM, `zn-core-wasm`, and `extension/src/options/options.ts` +
// `move_library.ts` in headless Chromium via Playwright.
//
// Usage:
//   bun gpui-rs/crates/zn-ui-tests/e2e-render/web-smoke.ts --web-dir gpui-rs/dist/web
//   bun gpui-rs/crates/zn-ui-tests/e2e-render/web-smoke.ts --extension-dir extension/dist
//   bun gpui-rs/crates/zn-ui-tests/e2e-render/web-smoke.ts --web-dir gpui-rs/dist/web --extension-dir extension/dist
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
	focusZincItemList,
	loadPlaywright,
	queryZincSql,
	readIdbSnapshotSize,
	resolveChromiumExecutable,
	serveStaticDir,
	waitForZincWebReady,
} from "./drive-web.ts";

const PINNED_CHROME_EXTENSION_ID = "pakgagonakcalfbmckaolkpidcojacaf";
const SMOKE_PAPER_TITLE = "Headless Browser Smoke Paper";

function assert(cond: unknown, msg: string): asserts cond {
	if (!cond) throw new Error(`Assertion failed: ${msg}`);
}

function parseArgs(argv: string[]): { webDir?: string; extensionDir?: string } {
	let webDir: string | undefined;
	let extensionDir: string | undefined;
	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i]!;
		if (arg === "--web-dir" && argv[i + 1]) {
			webDir = resolve(argv[++i]!);
		} else if (arg.startsWith("--web-dir=")) {
			webDir = resolve(arg.slice("--web-dir=".length));
		} else if (arg === "--extension-dir" && argv[i + 1]) {
			extensionDir = resolve(argv[++i]!);
		} else if (arg.startsWith("--extension-dir=")) {
			extensionDir = resolve(arg.slice("--extension-dir=".length));
		} else if (arg === "-h" || arg === "--help") {
			console.log(
				"Usage: bun web-smoke.ts [--web-dir <gpui-rs/dist/web>] [--extension-dir <extension/dist>]",
			);
			process.exit(0);
		} else {
			throw new Error(`Unknown argument: ${arg}`);
		}
	}
	if (!webDir && !extensionDir) {
		throw new Error("Pass --web-dir <dir>, --extension-dir <dir>, or both.");
	}
	return { webDir, extensionDir };
}

function attachErrorCollector(page: any, label: string, bucket: string[]): void {
	page.on("pageerror", (err: Error) => bucket.push(`[${label}] pageerror: ${err.message}`));
	page.on("console", (msg: any) => {
		if (msg.type() === "error") bucket.push(`[${label}] console.error: ${msg.text().slice(0, 300)}`);
	});
}

async function listTrashedKeys(page: any): Promise<string[]> {
	const res = await queryZincSql(
		page,
		"SELECT key FROM items WHERE deleted = 1 ORDER BY key",
	);
	return res.rows.map((r) => String(r[0]));
}

/**
 * 1. Standalone browser edition (`bootstrap.js` + `zn-gpui-web` WASM + IndexedDB + Web Locks):
 *    - load built bundle
 *    - edit via real UI shortcut (`Shift+Delete` in item list -> `AppState::set_items_deleted`)
 *    - reload and verify the edit survived in IndexedDB
 *    - open a second tab in the same browser context and verify it is read-only and refuses edits
 *    - close tab 1, reload tab 2, and verify the storage lock transfers cleanly
 */
async function runWebSuite(pw: any, executablePath: string | undefined, webDir: string): Promise<void> {
	console.log(`[web-smoke] Running standalone web suite against ${webDir}`);
	const srv = serveStaticDir(webDir);
	const launchOpts: Record<string, unknown> = {
		args: ["--no-sandbox"],
	};
	if (executablePath) launchOpts.executablePath = executablePath;

	const browser = await pw.chromium.launch(launchOpts);
	const errors: string[] = [];
	try {
		const ctx = await browser.newContext({
			viewport: { width: 1400, height: 900 },
			deviceScaleFactor: 1,
		});

		// --- Tab 1: first writer tab ---
		const tab1 = await ctx.newPage();
		attachErrorCollector(tab1, "web-tab1", errors);
		tab1.on("dialog", (d: any) => void d.accept());

		await tab1.goto(`${srv.url}/?reset=1`);
		await waitForZincWebReady(tab1);

		const ownedElsewhere1 = await tab1.evaluate(() => Boolean((globalThis as any).js_library_owned_elsewhere?.()));
		assert(!ownedElsewhere1, "Tab 1 should own the IndexedDB Web Lock");

		const initialItems = await queryZincSql(tab1, "SELECT count(*) FROM items WHERE deleted = 0");
		const initialItemCount = Number(initialItems.rows[0]?.[0] ?? 0);
		assert(initialItemCount > 0, `Expected seeded demo items in standalone web build, got ${initialItemCount}`);

		const trashedBefore = await listTrashedKeys(tab1);

		// Real UI edit through GPUI key dispatch -> ItemsPaneView::delete_selected(shift=true)
		// -> AppState::set_items_deleted -> guard_writable() -> JsSqlBackend -> bootstrap.js -> IndexedDB.
		await focusZincItemList(tab1);
		await tab1.keyboard.press("Shift+Delete");

		let trashedKey: string | null = null;
		const deadline = Date.now() + 10_000;
		while (Date.now() < deadline) {
			const trashedNow = await listTrashedKeys(tab1);
			const added = trashedNow.filter((k) => !trashedBefore.includes(k));
			if (added.length > 0) {
				trashedKey = added[0]!;
				break;
			}
			await tab1.waitForTimeout(200);
		}
		assert(trashedKey !== null, "Shift+Delete in writable Tab 1 did not trash an item in SQLite");

		// Wait for bootstrap.js persistence debounce and flush explicitly so IndexedDB holds the snapshot.
		await tab1.waitForTimeout(600);
		await tab1.evaluate(async () => {
			await (window as any).__zincDb?.flushPersistence?.();
		});
		const idbBytes = await readIdbSnapshotSize(tab1);
		assert(idbBytes > 4096, `Expected non-empty SQLite snapshot in IndexedDB, got ${idbBytes} bytes`);

		// --- Reload Tab 1 (no ?reset=1): edit must survive ---
		await tab1.goto(`${srv.url}/`);
		await waitForZincWebReady(tab1);

		const restored1 = await tab1.evaluate(() => Boolean((window as any).__zincDb?.restoredFromIdb));
		assert(restored1, "Tab 1 did not restore from IndexedDB on reload");
		const ownedAfterReload = await tab1.evaluate(() => Boolean((globalThis as any).js_library_owned_elsewhere?.()));
		assert(!ownedAfterReload, "Tab 1 should still own the IndexedDB Web Lock after reload");

		const trashedAfterReload = await listTrashedKeys(tab1);
		assert(
			trashedAfterReload.includes(trashedKey),
			`Trashed item ${trashedKey} did not survive reload (found: ${JSON.stringify(trashedAfterReload)})`,
		);

		// --- Tab 2 (opened while Tab 1 is alive): must open read-only and refuse edits ---
		const tab2 = await ctx.newPage();
		attachErrorCollector(tab2, "web-tab2", errors);
		await tab2.goto(`${srv.url}/`);
		await waitForZincWebReady(tab2);

		const ownedElsewhere2 = await tab2.evaluate(() => Boolean((globalThis as any).js_library_owned_elsewhere?.()));
		assert(ownedElsewhere2, "Second tab did not detect that Tab 1 owns the storage Web Lock");

		const tab2Restored = await tab2.evaluate(() => Boolean((window as any).__zincDb?.restoredFromIdb));
		assert(tab2Restored, "Second tab should still read the saved IndexedDB snapshot");

		const tab2TrashedBefore = await listTrashedKeys(tab2);
		assert(
			tab2TrashedBefore.includes(trashedKey),
			`Second tab should see item ${trashedKey} trashed by Tab 1`,
		);

		// Attempt the exact same UI edit in Tab 2: Rust guard_writable() must refuse it.
		await focusZincItemList(tab2);
		await tab2.keyboard.press("Shift+Delete");
		await tab2.waitForTimeout(1500);

		const tab2TrashedAfter = await listTrashedKeys(tab2);
		assert(
			tab2TrashedAfter.length === tab2TrashedBefore.length,
			`Second tab accepted an edit while read-only (before=${tab2TrashedBefore.length}, after=${tab2TrashedAfter.length})`,
		);

		const tab2FlushResult = await tab2.evaluate(async () => {
			return Boolean(await (window as any).__zincDb?.flushPersistence?.());
		});
		assert(!tab2FlushResult, "Second tab must not flush persistence to IndexedDB");

		// --- Close Tab 1, reload Tab 2: lock must release cleanly ---
		await tab1.close();
		await tab2.waitForTimeout(300);
		await tab2.goto(`${srv.url}/`);
		await waitForZincWebReady(tab2);

		const ownedAfterTransfer = await tab2.evaluate(() =>
			Boolean((globalThis as any).js_library_owned_elsewhere?.()),
		);
		assert(!ownedAfterTransfer, "Tab 2 should acquire the Web Lock after Tab 1 closes and Tab 2 reloads");
		const trashedAfterTransfer = await listTrashedKeys(tab2);
		assert(
			trashedAfterTransfer.includes(trashedKey),
			`Trashed item ${trashedKey} missing after lock transfer`,
		);

		assert(errors.length === 0, `Standalone web suite hit browser errors:\n${errors.join("\n")}`);
		console.log(
			`[web-smoke] PASS standalone web: trashed item ${trashedKey}, survived reload (${idbBytes} B in IDB), second tab read-only refused edits, lock transfer OK`,
		);
	} finally {
		await browser.close();
		srv.stop();
	}
}

/**
 * 2. Extension edition (`extension/dist` loaded into headless Chromium):
 *    - really runs `offscreen.js` + `db-worker.js` + `@sqlite.org/sqlite-wasm` OPFS SAHPool + `zn-core-wasm`
 *    - saves an item through `zinc-db` framed port
 *    - opens `library/library.html?mode=browser` (`bootstrap.js` + `extension-bridge.js` + `zn-gpui-web`),
 *      verifies it hydrates the saved item and REFUSES edits
 *    - opens `options/options.html` and exercises "Move your browser library into Zinc" +
 *      "Delete the browser copy" (`options.ts` + `move_library.ts` + real `db-worker.js` export & empty)
 */
async function runExtensionSuite(
	pw: any,
	executablePath: string | undefined,
	extensionDir: string,
): Promise<void> {
	console.log(`[web-smoke] Running extension suite against ${extensionDir}`);
	const manifestPath = join(extensionDir, "manifest.json");
	assert(existsSync(manifestPath), `Extension dist missing manifest.json at ${manifestPath}`);
	assert(
		existsSync(join(extensionDir, "library/library.html")),
		`Extension dist missing library/library.html (build with --library gpui-rs/dist/extension)`,
	);
	assert(
		existsSync(join(extensionDir, "library/db-worker.js")),
		`Extension dist missing library/db-worker.js`,
	);
	assert(
		existsSync(join(extensionDir, "library/core-wasm/zn_core_wasm.js")),
		`Extension dist missing library/core-wasm/zn_core_wasm.js`,
	);

	const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
	const userDataDir = mkdtempSync(join(tmpdir(), "zinc-ext-smoke-"));
	const errors: string[] = [];

	const launchOpts: Record<string, unknown> = {
		headless: false,
		viewport: { width: 1400, height: 900 },
		deviceScaleFactor: 1,
		args: [
			"--headless=new",
			"--no-sandbox",
			`--disable-extensions-except=${extensionDir}`,
			`--load-extension=${extensionDir}`,
		],
	};
	if (executablePath) launchOpts.executablePath = executablePath;

	const ctx = await pw.chromium.launchPersistentContext(userDataDir, launchOpts);
	try {
		// Wait for the MV3 service worker to start and yield the extension origin.
		let sw = ctx.serviceWorkers()[0];
		if (!sw) {
			sw = await ctx.waitForEvent("serviceworker", { timeout: 20_000 });
		}
		const swUrl = new URL(sw.url());
		assert(swUrl.protocol === "chrome-extension:", `Unexpected service worker URL: ${sw.url()}`);
		const extId = swUrl.host;
		if (manifest.key) {
			assert(
				extId === PINNED_CHROME_EXTENSION_ID,
				`Expected pinned extension ID ${PINNED_CHROME_EXTENSION_ID}, got ${extId}`,
			);
		}
		const extOrigin = `chrome-extension://${extId}`;

		// Helper evaluated inside an extension page to send one framed request over the REAL `zinc-db` port
		// (`offscreen.js` -> `db-worker.js` -> OPFS SAHPool + `zn-core-wasm`).
		const callDbWorker = async (
			page: any,
			req: { kind: "hello" } | { kind: "req"; method: string; http: string; path: string; json?: unknown },
		) => {
			return await page.evaluate(async (payload: any) => {
				const ensured = await chrome.runtime.sendMessage({ zincEnsureDb: true });
				if (!ensured?.ok) throw new Error(`zincEnsureDb failed: ${JSON.stringify(ensured)}`);
				return await new Promise<any>((resolve, reject) => {
					const port = chrome.runtime.connect({ name: "zinc-db" });
					const chunks: Uint8Array[] = [];
					let head: { status: number; headers: Record<string, string>; n: number } | null = null;
					let got = 0;
					const timer = setTimeout(() => {
						port.disconnect();
						reject(new Error("zinc-db port timed out"));
					}, 30_000);
					const done = (val: any) => {
						clearTimeout(timer);
						port.disconnect();
						resolve(val);
					};
					const fail = (err: Error) => {
						clearTimeout(timer);
						port.disconnect();
						reject(err);
					};
					port.onDisconnect.addListener(() => {
						const msg = chrome.runtime.lastError?.message || "disconnected";
						fail(new Error(`zinc-db disconnected: ${msg}`));
					});
					port.onMessage.addListener((m: any) => {
						if (m?.t === "hello") {
							done(m);
							return;
						}
						if (m?.t === "res") {
							head = { status: m.status, headers: m.headers ?? {}, n: m.n ?? 0 };
							if (!head.n) done({ status: head.status, headers: head.headers, text: "" });
							return;
						}
						if (m?.t === "rc" && head) {
							chunks[m.seq] = Uint8Array.from(atob(m.data), (c) => c.charCodeAt(0));
							if (++got === head.n) {
								const total = chunks.reduce((a, b) => a + b.length, 0);
								const out = new Uint8Array(total);
								let off = 0;
								for (const c of chunks) {
									out.set(c, off);
									off += c.length;
								}
								done({
									status: head.status,
									headers: head.headers,
									text: new TextDecoder().decode(out),
								});
							}
						}
					});
					if (payload.kind === "hello") {
						port.postMessage({ t: "hello", id: 1 });
					} else {
						const body =
							payload.json !== undefined
								? { kind: "text", text: JSON.stringify(payload.json) }
								: undefined;
						port.postMessage({
							t: "req",
							id: 1,
							method: payload.method,
							http: payload.http,
							path: payload.path,
							headers: payload.json !== undefined ? { "Content-Type": "application/json" } : {},
							body,
						});
					}
				});
			}, req);
		};

		// --- Step A: Exercise real offscreen.js + db-worker.js + zn-core-wasm ---
		const probePage = await ctx.newPage();
		attachErrorCollector(probePage, "ext-probe", errors);
		await probePage.goto(`${extOrigin}/options/options.html`);

		const hello = await callDbWorker(probePage, { kind: "hello" });
		assert(hello.proto === 2, `Expected db-worker proto=2, got ${JSON.stringify(hello)}`);
		assert(
			hello.db === "/opfs/zinc/library.sqlite",
			`Expected db-worker OPFS path, got ${JSON.stringify(hello)}`,
		);

		const createdRes = await callDbWorker(probePage, {
			kind: "req",
			method: "api",
			http: "POST",
			path: "/api/items",
			json: { data: { itemType: "journalArticle", title: SMOKE_PAPER_TITLE } },
		});
		assert(
			createdRes.status >= 200 && createdRes.status < 300,
			`db-worker POST /api/items failed: HTTP ${createdRes.status} ${createdRes.text}`,
		);

		const stateBeforeRes = await callDbWorker(probePage, {
			kind: "req",
			method: "api",
			http: "GET",
			path: "/api/browser/state",
		});
		assert(stateBeforeRes.status === 200, `GET /api/browser/state failed: ${stateBeforeRes.status}`);
		const stateBefore = JSON.parse(stateBeforeRes.text);
		assert(
			stateBefore.items >= 1 && stateBefore.topLevelItems >= 1,
			`Expected saved item in db-worker state, got ${stateBeforeRes.text}`,
		);

		// --- Step B: Extension's library tab hydrates from db-worker.js and refuses edits ---
		const libPage = await ctx.newPage();
		attachErrorCollector(libPage, "ext-library", errors);
		await libPage.goto(`${extOrigin}/library/library.html?mode=browser`);
		await waitForZincWebReady(libPage);

		// Wait for hydration from real db-worker.js via extension-bridge.js (poll via evaluate to respect MV3 CSP)
		const hydrateDeadline = Date.now() + 20_000;
		while (true) {
			const source = await libPage.evaluate(() => (window as any).__zincDb?.source ?? null);
			if (source === "bridge-browser") break;
			if (Date.now() >= hydrateDeadline) {
				throw new Error(`Timed out waiting for bridge-browser hydration (last source=${source})`);
			}
			await libPage.waitForTimeout(150);
		}

		const hydratedItems = await queryZincSql(
			libPage,
			"SELECT key, item_type, data FROM items WHERE deleted = 0",
		);
		const foundSaved = hydratedItems.rows.some((r) => String(r[2] ?? "").includes(SMOKE_PAPER_TITLE));
		assert(
			foundSaved,
			`Extension library tab did not hydrate "${SMOKE_PAPER_TITLE}" from db-worker.js (rows=${JSON.stringify(hydratedItems.rows)})`,
		);

		const libTrashedBefore = await listTrashedKeys(libPage);

		// Attempt real UI edit (Shift+Delete): extension library tab MUST refuse it.
		await focusZincItemList(libPage);
		await libPage.keyboard.press("Shift+Delete");
		await libPage.waitForTimeout(1500);

		const libTrashedAfter = await listTrashedKeys(libPage);
		assert(
			libTrashedAfter.length === libTrashedBefore.length,
			`Extension library tab accepted an edit (trashed before=${libTrashedBefore.length}, after=${libTrashedAfter.length})`,
		);

		const stateAfterEditRes = await callDbWorker(probePage, {
			kind: "req",
			method: "api",
			http: "GET",
			path: "/api/browser/state",
		});
		const stateAfterEdit = JSON.parse(stateAfterEditRes.text);
		assert(
			stateAfterEdit.items === stateBefore.items &&
				stateAfterEdit.dataVersion === stateBefore.dataVersion,
			`db-worker state mutated after refused library-tab edit (before=${JSON.stringify(stateBefore)}, after=${JSON.stringify(stateAfterEdit)})`,
		);
		await libPage.close();

		// --- Step C: "Move your browser library into Zinc" on options.html ---
		// Intercept ONLY chrome.runtime.connectNative to stand in for the OS native host binary;
		// chrome.runtime.connect({ name: "zinc-db" }) and sendMessage({ zincEnsureDb: true })
		// remain 100% real (talking to background.js -> offscreen.js -> db-worker.js -> OPFS).
		const optPage = await ctx.newPage();
		attachErrorCollector(optPage, "ext-options-move", errors);
		await optPage.addInitScript(() => {
			const captured = { hostName: "", zipBytes: [] as number[], calls: [] as string[] };
			(window as any).__zincMoveCapture = captured;
			const origConnectNative = chrome.runtime.connectNative.bind(chrome.runtime);
			chrome.runtime.connectNative = ((hostName: string) => {
				captured.hostName = hostName;
				const msgListeners = new Set<(m: any, p: any) => void>();
				const discListeners = new Set<(p: any) => void>();
				const uploads = new Map<string, Uint8Array[]>();
				let closed = false;
				const port: any = {
					name: hostName,
					onMessage: {
						addListener: (fn: any) => msgListeners.add(fn),
						removeListener: (fn: any) => msgListeners.delete(fn),
					},
					onDisconnect: {
						addListener: (fn: any) => discListeners.add(fn),
						removeListener: (fn: any) => discListeners.delete(fn),
					},
					disconnect: () => {
						if (closed) return;
						closed = true;
						for (const fn of discListeners) fn(port);
					},
					postMessage: (m: any) => {
						const emit = (frame: any) =>
							queueMicrotask(() => {
								if (!closed) for (const fn of msgListeners) fn(frame, port);
							});
						const toB64 = (bytes: Uint8Array) => {
							let s = "";
							for (let i = 0; i < bytes.length; i += 0x8000) {
								s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
							}
							return btoa(s);
						};
						const fromB64 = (text: string) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
						if (m?.t === "hello") {
							captured.calls.push("hello");
							emit({ t: "hello", id: m.id, version: "test-native-host", db: "/tmp/app.sqlite", pid: 1, proto: 2 });
							return;
						}
						if (m?.t === "up") {
							const list = uploads.get(String(m.uid)) ?? [];
							list[Number(m.seq)] = fromB64(String(m.data));
							uploads.set(String(m.uid), list);
							return;
						}
						if (m?.t === "req" && m.method === "importBrowserLibrary") {
							captured.calls.push("importBrowserLibrary");
							let bytes = new Uint8Array(0);
							if (m.body?.kind === "b64") {
								bytes = fromB64(String(m.body.data));
							} else if (m.body?.kind === "upload") {
								const parts = uploads.get(String(m.body.uid)) ?? [];
								const total = parts.reduce((n, p) => n + p.byteLength, 0);
								bytes = new Uint8Array(total);
								let at = 0;
								for (const p of parts) {
									bytes.set(p, at);
									at += p.byteLength;
								}
							}
							captured.zipBytes = Array.from(bytes);
							const reply = new TextEncoder().encode(
								JSON.stringify({
									topLevelItems: 1,
									attachments: 0,
									files: 0,
									skippedItems: 0,
									missingFiles: 0,
									warnings: [],
								}),
							);
							emit({ t: "res", id: m.id, status: 200, headers: { "Content-Type": "application/json" }, n: 1 });
							emit({ t: "rc", id: m.id, seq: 0, data: toB64(reply) });
							return;
						}
						// Fallback for any unexpected call.
						emit({ t: "res", id: m.id, status: 404, headers: {}, n: 0 });
					},
				};
				void origConnectNative;
				return port;
			}) as any;
		});

		await optPage.goto(`${extOrigin}/options/options.html`);
		await optPage.locator("#move-library-btn").waitFor({ state: "visible", timeout: 10_000 });
		await optPage.locator("#move-library-btn").click();

		await optPage.locator("#empty-library-btn").waitFor({ state: "visible", timeout: 20_000 });
		const movedStatus = (await optPage.locator("#move-library-status").textContent()) ?? "";
		assert(
			movedStatus.includes("Moved into Zinc. Items: 1. Files: 0."),
			`Unexpected move status text: ${JSON.stringify(movedStatus)}`,
		);

		const capture = await optPage.evaluate(() => (window as any).__zincMoveCapture);
		assert(
			capture.calls.includes("hello") && capture.calls.includes("importBrowserLibrary"),
			`Expected native-host hello + importBrowserLibrary, got ${JSON.stringify(capture.calls)}`,
		);
		const zipBytes = Uint8Array.from(capture.zipBytes);
		assert(
			zipBytes.length > 64 &&
				zipBytes[0] === 0x50 &&
				zipBytes[1] === 0x4b &&
				zipBytes[2] === 0x03 &&
				zipBytes[3] === 0x04,
			`Exported browser library payload is not a valid ZIP (len=${zipBytes.length})`,
		);
		const zipLatin1 = new TextDecoder("latin1").decode(zipBytes);
		assert(zipLatin1.includes("library.sqlite"), "Exported browser library ZIP does not contain library.sqlite");

		// Browser library must stay intact until the user clicks "Delete the browser copy".
		const stateBeforeEmpty = JSON.parse(
			(await callDbWorker(probePage, { kind: "req", method: "api", http: "GET", path: "/api/browser/state" })).text,
		);
		assert(
			stateBeforeEmpty.items >= 1,
			`Browser library was emptied prematurely before clicking delete: ${JSON.stringify(stateBeforeEmpty)}`,
		);

		await optPage.locator("#empty-library-btn").click();
		await optPage.locator("#empty-library-btn").waitFor({ state: "hidden", timeout: 15_000 });
		const emptyStatus = (await optPage.locator("#move-library-status").textContent()) ?? "";
		assert(
			emptyStatus.includes("The browser copy is deleted."),
			`Unexpected post-empty status text: ${JSON.stringify(emptyStatus)}`,
		);

		const stateAfterEmpty = JSON.parse(
			(await callDbWorker(probePage, { kind: "req", method: "api", http: "GET", path: "/api/browser/state" })).text,
		);
		assert(
			stateAfterEmpty.items === 0,
			`Expected browser library to be empty after delete, got ${JSON.stringify(stateAfterEmpty)}`,
		);

		assert(errors.length === 0, `Extension suite hit browser errors:\n${errors.join("\n")}`);
		console.log(
			`[web-smoke] PASS extension: id=${extId}, db-worker OPFS OK, library tab hydrated & refused edits, move-library exported ${zipBytes.length} B ZIP & emptied cleanly`,
		);
	} finally {
		await ctx.close();
		rmSync(userDataDir, { recursive: true, force: true });
	}
}

async function main() {
	const { webDir, extensionDir } = parseArgs(process.argv.slice(2));
	const pw = loadPlaywright();
	const executablePath = resolveChromiumExecutable(pw);
	if (webDir) await runWebSuite(pw, executablePath, webDir);
	if (extensionDir) await runExtensionSuite(pw, executablePath, extensionDir);
}

await main();

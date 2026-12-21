// Drives the browser edition of Zinc (wasm, canvas-drawn by GPUI) with Playwright and
// screenshots the native note editor. Also exports shared headless-browser helpers reused
// by `web-smoke.ts`. Run with Bun; see README.md.
//   bun drive-web.ts [baseUrl] [outDir]
import { existsSync, mkdirSync, readFileSync, readdirSync } from "node:fs";
import { extname, join, resolve } from "node:path";

const STATIC_MIME: Record<string, string> = {
	".html": "text/html; charset=utf-8",
	".js": "text/javascript; charset=utf-8",
	".mjs": "text/javascript; charset=utf-8",
	".css": "text/css; charset=utf-8",
	".json": "application/json; charset=utf-8",
	".wasm": "application/wasm",
	".svg": "image/svg+xml",
	".png": "image/png",
	".pdf": "application/pdf",
};

/** Resolve the installed `playwright` (or `playwright-core`) module from local, env, or global paths. */
export function loadPlaywright(): any {
	const candidates: string[] = [];
	if (process.env.PLAYWRIGHT_MODULE) candidates.push(process.env.PLAYWRIGHT_MODULE);
	candidates.push("playwright", "playwright-core");
	if (process.env.APPDATA) {
		candidates.push(
			join(process.env.APPDATA, "npm/node_modules/@playwright/cli/node_modules/playwright"),
			join(process.env.APPDATA, "npm/node_modules/playwright"),
		);
	}
	if (process.env.HOME) {
		candidates.push(
			join(process.env.HOME, ".bun/install/global/node_modules/playwright"),
			join(process.env.HOME, ".npm-global/lib/node_modules/playwright"),
		);
	}
	for (const id of candidates) {
		try {
			return require(id);
		} catch {
			// Try next candidate.
		}
	}
	throw new Error(
		"Could not load 'playwright'. Install playwright or set PLAYWRIGHT_MODULE to its path.",
	);
}

/**
 * Find a Chromium executable when the installed browser cache revision differs from the
 * Playwright package's pinned default, or when CHROMIUM_EXECUTABLE_PATH is set.
 * Returns `undefined` when Playwright's default bundled executable already exists.
 */
export function resolveChromiumExecutable(pw: any): string | undefined {
	if (process.env.CHROMIUM_EXECUTABLE_PATH) return process.env.CHROMIUM_EXECUTABLE_PATH;
	try {
		const def: string = pw.chromium.executablePath();
		if (def && existsSync(def)) return undefined;
	} catch {
		// Fall through to cache scan.
	}
	const cacheRoots = [
		process.env.PLAYWRIGHT_BROWSERS_PATH,
		process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, "ms-playwright") : undefined,
		process.env.HOME ? join(process.env.HOME, ".cache/ms-playwright") : undefined,
	].filter((p): p is string => Boolean(p && existsSync(p)));

	for (const root of cacheRoots) {
		const dirs = readdirSync(root)
			.filter((d) => /^chromium-\d+$/.test(d))
			.sort((a, b) => Number(b.split("-")[1]) - Number(a.split("-")[1]));
		for (const dir of dirs) {
			for (const rel of [
				"chrome-win64/chrome.exe",
				"chrome-win/chrome.exe",
				"chrome-linux64/chrome",
				"chrome-linux/chrome",
				"chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium",
				"chrome-mac/Chromium.app/Contents/MacOS/Chromium",
			]) {
				const full = join(root, dir, rel);
				if (existsSync(full)) return full;
			}
		}
	}
	return undefined;
}

/** Serve a built web bundle directory over loopback HTTP on an ephemeral port. */
export function serveStaticDir(dir: string): { url: string; stop: () => void } {
	const root = resolve(dir);
	if (!existsSync(join(root, "index.html"))) {
		throw new Error(`Built web bundle missing index.html in ${root}`);
	}
	const server = Bun.serve({
		hostname: "127.0.0.1",
		port: 0,
		fetch(req) {
			const parsed = new URL(req.url);
			if (parsed.pathname === "/favicon.ico") {
				return new Response(null, { status: 204 });
			}
			let rel = decodeURIComponent(parsed.pathname).replace(/^\/+/, "");
			if (!rel || rel.endsWith("/")) rel += "index.html";
			const full = resolve(root, rel);
			if (!full.startsWith(root) || !existsSync(full)) {
				return new Response("Not found", { status: 404 });
			}
			const ext = extname(full).toLowerCase();
			return new Response(readFileSync(full), {
				headers: {
					"Content-Type": STATIC_MIME[ext] ?? "application/octet-stream",
					"Cache-Control": "no-store",
				},
			});
		},
	});
	return {
		url: `http://127.0.0.1:${server.port}`,
		stop: () => server.stop(true),
	};
}

/** Wait until bootstrap.js + zn-gpui-web WASM have booted, migrated SQLite, and mounted GPUI's canvas. */
export async function waitForZincWebReady(page: any, timeoutMs = 45_000): Promise<void> {
	// Poll via page.evaluate (CDP Runtime.callFunctionOn) instead of page.waitForFunction:
	// Playwright's waitForFunction uses eval() inside the page, which MV3 extension CSP blocks.
	const deadline = Date.now() + timeoutMs;
	while (true) {
		const status: { ready: boolean; error?: string } = await page.evaluate(() => {
			const errEl = document.getElementById("loading-error");
			if (errEl && errEl.textContent && errEl.textContent.trim().length > 0) {
				return { ready: false, error: `Zinc startup error: ${errEl.textContent.trim()}` };
			}
			const loading = document.getElementById("loading");
			const loadingDone = !loading || loading.classList.contains("hidden");
			const canvas = document.querySelector("canvas");
			const hasCanvas = Boolean(canvas && canvas.width > 0 && canvas.height > 0);
			if (
				!loadingDone ||
				!hasCanvas ||
				typeof (globalThis as any).js_sql_query !== "function" ||
				!(window as any).__zincDb
			) {
				return { ready: false };
			}
			try {
				const raw = (globalThis as any).js_sql_query(
					1,
					"SELECT 1 FROM sqlite_master WHERE type='table' AND name='items'",
					"[]",
				);
				const parsed = JSON.parse(raw);
				const rowCount = Array.isArray(parsed)
					? parsed.length
					: Array.isArray(parsed?.rows)
						? parsed.rows.length
						: 0;
				return { ready: rowCount === 1 };
			} catch {
				return { ready: false };
			}
		});
		if (status.error) {
			throw new Error(status.error);
		}
		if (status.ready) {
			break;
		}
		if (Date.now() >= deadline) {
			throw new Error(`Timed out after ${timeoutMs}ms waiting for Zinc web app readiness`);
		}
		await page.waitForTimeout(150);
	}
	// Let the first GPUI frame and initial library load settle.
	await page.waitForTimeout(800);
}

/** Execute a read-only SQL query through bootstrap.js's real `js_sql_query` bridge. */
export async function queryZincSql(
	page: any,
	sql: string,
	params: unknown[] = [],
): Promise<{ cols: string[]; rows: unknown[][] }> {
	return await page.evaluate(
		({ q, p }: { q: string; p: unknown[] }) => {
			const raw = (globalThis as any).js_sql_query(1, q, JSON.stringify(p));
			const parsed = JSON.parse(raw);
			if (Array.isArray(parsed)) {
				const cols = parsed[0]?.cols?.map((c: [string, unknown]) => c[0]) ?? [];
				const rows = parsed.map((r: { cols: [string, unknown][] }) => r.cols.map((c) => c[1]));
				return { cols, rows };
			}
			return parsed;
		},
		{ q: sql, p: params },
	);
}

/**
 * Move pointer into the center item list pane of the GPUI canvas and click so `ItemsPaneView`
 * has keyboard focus, then press `ArrowDown` to ensure a visible item is selected.
 */
export async function focusZincItemList(page: any): Promise<void> {
	const box = await page.locator("canvas").boundingBox();
	if (!box || box.width <= 0 || box.height <= 0) {
		throw new Error("Zinc GPUI canvas has zero bounding box");
	}
	const x = Math.round(box.x + box.width * 0.5);
	const y = Math.round(box.y + Math.min(box.height * 0.34, 300));
	await page.mouse.move(x, y);
	await page.waitForTimeout(150);
	await page.mouse.click(x, y);
	await page.waitForTimeout(250);
	await page.keyboard.press("ArrowDown");
	await page.waitForTimeout(150);
}

/** Read the stored IndexedDB snapshot size (bytes) under `zinc-web-storage/databases/main`. */
export async function readIdbSnapshotSize(page: any): Promise<number> {
	return await page.evaluate(
		() =>
			new Promise<number>((resolve) => {
				const req = indexedDB.open("zinc-web-storage", 1);
				req.onerror = () => resolve(0);
				req.onupgradeneeded = () => {
					const db = req.result;
					if (!db.objectStoreNames.contains("databases")) db.createObjectStore("databases");
				};
				req.onsuccess = () => {
					const db = req.result;
					try {
						const tx = db.transaction("databases", "readonly");
						const get = tx.objectStore("databases").get("main");
						get.onsuccess = () => {
							const v = get.result;
							db.close();
							if (v instanceof Uint8Array) resolve(v.byteLength);
							else if (v instanceof ArrayBuffer) resolve(v.byteLength);
							else if (ArrayBuffer.isView(v)) resolve(v.byteLength);
							else resolve(0);
						};
						get.onerror = () => {
							db.close();
							resolve(0);
						};
					} catch {
						db.close();
						resolve(0);
					}
				};
			}),
	);
}

async function runScreenshotWalkthrough() {
	const { chromium } = loadPlaywright();
	const executablePath = resolveChromiumExecutable({ chromium });
	const base = process.argv[2] ?? "http://localhost:8765";
	const out = process.argv[3] ?? "/tmp/zinc-ui-shots";
	mkdirSync(out, { recursive: true });

	// DPR 2 does not work: the canvas layout shrinks to half size and mouse clicks stop landing, so DPR 1 at 1600x1100 is used.
	// default flags: WebGPU is unavailable headless, GPUI falls back to WebGL2
	const b = await chromium.launch(executablePath ? { executablePath } : {});
	const ctx = await b.newContext({ viewport: { width: 1600, height: 1100 }, deviceScaleFactor: 1 });
	const p = await ctx.newPage();
	const errors: string[] = [];
	p.on("console", (m: any) => {
		if (m.type() === "error") errors.push(m.text().slice(0, 300));
	});
	p.on("pageerror", (e: any) => errors.push("pageerror: " + e.message));

	const Z = 1; // logical -> viewport px
	const wait = (ms: number) => p.waitForTimeout(ms);
	const click = async (x: number, y: number) => {
		await p.mouse.move(x * Z, y * Z);
		await wait(150);
		await p.mouse.click(x * Z, y * Z);
		await wait(250);
	};
	const press = async (k: string) => {
		await p.keyboard.press(k);
		await wait(120);
	};
	const type = async (t: string) => {
		await p.keyboard.type(t);
		await wait(250);
	};
	const insert = async (t: string) => {
		await p.keyboard.insertText(t);
		await wait(250);
	};
	const shot = async (name: string) => {
		await p.screenshot({ path: `${out}/${name}.png`, scale: "css" });
	};
	// Editor area of the item pane (right column), used for close-up shots.
	const clip = { x: 1198 * Z, y: 380 * Z, width: 392 * Z, height: 560 * Z };
	const shotEd = async (name: string) => {
		await p.screenshot({ path: `${out}/${name}.png`, clip, scale: "css" });
	};
	// Select the k-th word (1-based) of the first paragraph with the keyboard.
	const selWord = async (k: number) => {
		await press("Control+Home");
		for (let i = 0; i < k; i++) await press("Control+ArrowRight");
		await press("Control+ArrowLeft");
		await press("Control+Shift+ArrowRight");
	};
	// Toolbar buttons (CSS px, first two rows of the toolbar; stable while a panel is open below).
	const T = {
		undo: [1239, 537],
		heading: [1328, 537],
		bold: [1393, 537],
		italic: [1419, 537],
		underline: [1445, 537],
		strike: [1471, 537],
		code: [1497, 537],
		sub: [1523, 537],
		sup: [1239, 563],
		textColor: [1273, 563],
		highlight: [1300, 563],
		link: [1326, 563],
		ul: [1361, 563],
		ol: [1387, 563],
		quote: [1413, 563],
		clear: [1448, 563],
	};
	const tb = (k: keyof typeof T) => click(T[k][0], T[k][1]);
	const swatch = (i: number) => click(1294 + 24 * i, 593); // palette strip: red, orange, yellow, green, purple, magenta, blue, gray

	await p.goto(`${base}/?reset=1`);
	await wait(14000);
	await shot("00-library-start");

	// 1. Settings > Experimental > Edit notes natively
	await click(1573, 18);
	await wait(600);
	await click(80, 564);
	await wait(600);
	await shot("01-settings-experimental-off");
	await click(1266, 249);
	await wait(500);
	await shot("02-settings-experimental-on");

	// 2. Library: select the item with a child note, open Notes tab, Add Note
	await click(90, 19);
	await wait(800);
	await click(780, 380);
	await click(782, 426);
	await wait(800);
	await click(1356, 378);
	await wait(800);
	await shot("03-item-notes-tab");
	await click(1525, 996);
	await wait(1200);
	await p.mouse.wheel(0, 600 * Z);
	await wait(600);
	await shot("04-add-note-native-editor-empty");

	// 3. Type
	await click(1290, 610); // caret goes in by clicking on the first line (blank area below it does not focus)
	await type("The quick brown fox jumps over the lazy dog");
	await shotEd("05-typed-sentence");

	// 4. Marks on single words
	await selWord(2);
	await tb("bold");
	await shotEd("06-bold-selected");
	await selWord(3);
	await tb("italic");
	await selWord(4);
	await tb("underline");
	await selWord(5);
	await tb("sub");
	await selWord(6);
	await tb("sup");
	await selWord(7);
	await tb("textColor");
	await shotEd("07-text-color-panel");
	await swatch(0);
	await selWord(8);
	await tb("highlight");
	await shotEd("08-highlight-panel");
	await swatch(2);
	await press("End");
	await press("ArrowRight");
	await shotEd("09-marks-applied");

	// 5. Heading + bullet list
	await press("Control+End");
	await press("Enter");
	await type("A heading");
	await tb("heading");
	await shotEd("10-text-style-panel");
	await click(1415, 593);
	await press("Enter");
	await type("First bullet");
	await tb("ul");
	await press("Enter");
	await type("Second bullet");
	await shotEd("11-heading-and-bullets");

	// 6. Undo once
	await tb("undo");
	await shotEd("12-after-undo");

	// 7. RTL paragraphs
	await press("Control+End");
	await press("Enter");
	await press("Enter");
	await press("Enter");
	await insert("مرحبا بالعالم، هذه فقرة عربية للاختبار");
	await press("Enter");
	await insert("שלום עולם, זו פסקה בעברית לבדיקה");
	await shotEd("13-arabic-hebrew");
	await shot("14-full-light-with-editor");

	// 8. Save, close, reopen
	await click(1475, 504);
	await wait(1000);
	await shotEd("15-saved-view");
	await shot("16-after-save-full");

	// 9. Dark theme
	await click(1573, 18);
	await wait(600);
	await click(80, 96);
	await wait(500);
	await click(1194, 204);
	await wait(800);
	await shot("17-settings-dark");
	await click(90, 19);
	await wait(1000);
	await shot("18-library-dark");
	// 10. Close the editor and reopen the note (dark theme): the edits must have persisted
	await click(1530, 504);
	await wait(800);
	await shot("19-note-closed-dark");
	await click(1522, 468);
	await wait(1200);
	await shot("20-note-reopened-dark-full");
	await shotEd("21-note-reopened-dark-editor");
	// 11. Reload the page without ?reset=1 to see whether the note survives a restart
	await p.goto(`${base}/`);
	await wait(14000);
	await shot("22-after-page-reload");
	console.log("console errors:", JSON.stringify(errors, null, 1));
	await b.close();
}

if (import.meta.main) {
	await runScreenshotWalkthrough();
}

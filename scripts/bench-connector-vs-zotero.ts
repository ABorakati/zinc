// Zinc against an installed Zotero: saving from a browser, and formatting references. Both apps get the same HTTP requests.
//
//   bun scripts/bench-connector-vs-zotero.ts --zinc-exe <unpacked release>/current/zinc-gpui.exe [--runs 3] [--json out.json]
//
// Each run starts both programs, one after the other, on a new empty library in a temporary folder: Zotero with a new profile
// (-profile, -no-remote), Zinc with its own settings folder. Neither real library, profile or port (23119, 23120) is touched. Sync,
// updates and downloads are off. Windows only.
//
// save one      POST /connector/saveItems with one paper, as the browser button sends it, until the paper is in the library: the
//               request has answered and the local API lists it. The page itself and its PDF are not part of this.
// save 25       the same with 25 papers in one request (a page of search results)
// cite <style>  GET /api/users/0/items?include=bib for 50 papers. Every request asks for other papers, so no answer comes from a cache.
//               The references of both apps are compared: a style counts only when they match.
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const argv = process.argv.slice(2);
const opt = (name: string, fallback: string) => {
	const i = argv.indexOf(`--${name}`);
	return i >= 0 && argv[i + 1] ? argv[i + 1]! : fallback;
};
const zoteroExe = opt("zotero-exe", "C:/Program Files/Zotero/zotero.exe");
const zincExe = opt("zinc-exe", "");
const runs = Number(opt("runs", "3"));
const styles = opt("styles", "apa,vancouver,ieee,nature").split(",");
const PAPERS = 200;
const PAGE = 50;
for (const exe of [zoteroExe, zincExe]) if (!existsSync(exe)) throw new Error(`not found: ${exe || "--zinc-exe"}`);

type App = { name: "zotero" | "zinc"; base: string; stop: () => Promise<void> };
const HEADERS = { "Content-Type": "application/json", "X-Zotero-Connector-API-Version": "3", "Zotero-Allowed-Request": "1" };

function paper(n: number, tag: string) {
	const last = ["Smith", "Jones", "Patel", "Garcia", "Chen", "Muller", "Rossi", "Kim", "Silva", "Novak"];
	return {
		id: `${tag}-${n}`,
		itemType: "journalArticle",
		title: `Outcomes of treatment ${tag} ${n} in a multicentre cohort`,
		creators: [0, 1, 2].map((i) => ({ creatorType: "author", firstName: "Anna", lastName: `${last[(n + i * 3) % 10]}${n % 7}` })),
		date: String(2000 + (n % 26)),
		publicationTitle: "Journal of Clinical Research",
		volume: String(10 + (n % 40)),
		issue: String(1 + (n % 12)),
		pages: `${100 + n}-${109 + n}`,
		DOI: `10.1000/${tag}.${n}`,
		url: `https://example.org/${tag}/${n}`,
		attachments: [],
		notes: [],
		tags: [],
	};
}

const total = async (app: App) => {
	const res = await fetch(`${app.base}/api/users/0/items/top?limit=1`, { headers: HEADERS });
	if (!res.ok) throw new Error(`${app.name}: HTTP ${res.status} ${(await res.text()).slice(0, 200)}`);
	await res.text();
	return Number(res.headers.get("Total-Results"));
};

/** Milliseconds from sending the papers until the library lists all of them. */
async function save(app: App, papers: object[], session: string): Promise<number> {
	const before = await total(app);
	const start = performance.now();
	const res = await fetch(`${app.base}/connector/saveItems`, {
		method: "POST",
		headers: HEADERS,
		body: JSON.stringify({ sessionID: session, uri: `https://example.org/${session}`, items: papers }),
	});
	const text = await res.text();
	if (res.status !== 201) throw new Error(`${app.name}: saveItems HTTP ${res.status} ${text.slice(0, 200)}`);
	while ((await total(app)) < before + papers.length) {
		if (performance.now() - start > 120_000) throw new Error(`${app.name}: the papers did not appear`);
		await Bun.sleep(2);
	}
	return performance.now() - start;
}

const plain = (html: string) => html.replace(/<[^>]+>/g, "").replace(/&(amp|#38);/g, "&").replace(/\s+/g, " ").trim();

async function cite(app: App, style: string, start: number) {
	const url = `${app.base}/api/users/0/items/top?format=json&include=bib&style=${style}&limit=${PAGE}&start=${start}&sort=title&direction=asc`;
	const began = performance.now();
	const res = await fetch(url, { headers: HEADERS });
	const body = await res.text();
	const ms = performance.now() - began;
	if (!res.ok) throw new Error(`${app.name}: ${style} HTTP ${res.status} ${body.slice(0, 200)}`);
	const bibs = (JSON.parse(body) as { bib?: string }[]).map((i) => plain(i.bib ?? "")).sort();
	if (bibs.length !== PAGE || bibs.some((b) => b.length < 20)) throw new Error(`${app.name}: ${style} gave no references: ${JSON.stringify(bibs[0])}`);
	return { ms, bibs };
}

async function until(what: string, ok: () => Promise<boolean>, limit = 120_000) {
	const start = performance.now();
	while (!(await ok().catch(() => false))) {
		if (performance.now() - start > limit) throw new Error(`timed out: ${what}`);
		await Bun.sleep(100);
	}
}

/** Starts a program minimised. The returned function stops the processes that have `dir` on their command line: Zotero starts itself
 *  again under a new process id, and `dir` is this run's temporary folder, so no other copy can match. */
function launch(dir: string, exe: string, args: string[], env: Record<string, string>): () => Promise<void> {
	const quoted = args.map((a) => `'"${a}"'`).join(",");
	const r = Bun.spawnSync(
		["powershell.exe", "-NoProfile", "-Command", `(Start-Process -FilePath '${exe}' -ArgumentList ${quoted} -WindowStyle Minimized -PassThru).Id`],
		{ env: { ...process.env, ...env } },
	);
	if (r.exitCode !== 0) throw new Error(`could not start ${exe}: ${r.stderr}`);
	const match = dir.replaceAll("/", "\\");
	return async () => {
		const list = `Get-CimInstance Win32_Process -Filter "name='zotero.exe' or name='zinc-gpui.exe'" | Where-Object { $_.CommandLine -and $_.CommandLine.Contains('${match}') } | ForEach-Object { $_.ProcessId }`;
		const pids = Bun.spawnSync(["powershell.exe", "-NoProfile", "-Command", list]).stdout.toString().split(/\s+/).filter(Boolean);
		for (const pid of pids) Bun.spawnSync(["taskkill.exe", "/PID", pid, "/T", "/F"]);
		await Bun.sleep(2000);
	};
}

async function startZotero(dir: string, port: number): Promise<App> {
	const profile = join(dir, "profile");
	const data = join(dir, "data");
	mkdirSync(profile, { recursive: true });
	mkdirSync(data, { recursive: true });
	const prefs = {
		"extensions.zotero.dataDir": data.replaceAll("/", "\\"),
		"extensions.zotero.useDataDir": true,
		"extensions.zotero.httpServer.enabled": true,
		"extensions.zotero.httpServer.port": port,
		"extensions.zotero.httpServer.localAPI.enabled": true,
		"extensions.zotero.sync.autoSync": false,
		"extensions.zotero.sync.reminder.autoSync.enabled": false,
		"extensions.zotero.firstRun2": false,
		"extensions.zotero.firstRunGuidance": false,
		"extensions.zotero.automaticScraperUpdates": false,
		"extensions.zotero.automaticSnapshots": false,
		"extensions.zotero.downloadAssociatedFiles": false,
		"extensions.zotero.backup.numBackups": 0,
		"app.update.enabled": false,
		"app.update.auto": false,
		"extensions.update.enabled": false,
		"datareporting.policy.dataSubmissionEnabled": false,
		"datareporting.healthreport.uploadEnabled": false,
		"toolkit.telemetry.enabled": false,
		"browser.shell.checkDefaultBrowser": false,
	};
	writeFileSync(join(profile, "user.js"), Object.entries(prefs).map(([k, v]) => `user_pref(${JSON.stringify(k)}, ${JSON.stringify(v)});\n`).join(""));
	const app: App = { name: "zotero", base: `http://127.0.0.1:${port}`, stop: launch(dir, zoteroExe, ["-profile", profile.replaceAll("/", "\\"), "-no-remote"], {}) };
	// Zotero's API can stop answering when it is asked before its start-up has finished.
	await Bun.sleep(12_000);
	await until("Zotero's local API", async () => Number.isFinite(await total(app)));
	return app;
}

async function startZinc(dir: string, port: number): Promise<App> {
	const env = { ZN_AUTOMATION: "1", ZN_CONFIG_DIR: join(dir, "config"), ZN_DATA_DIR: join(dir, "data"), ZN_PORT: String(port), ZN_SYNC: "0" };
	mkdirSync(env.ZN_CONFIG_DIR, { recursive: true });
	mkdirSync(env.ZN_DATA_DIR, { recursive: true });
	const off = { zoteroPortEnabled: false, wordProcessorPortEnabled: false, zoteroLocalApiEnabled: true, backgroundMode: "off", engineOnDemand: false, promptMissingConnectors: false };
	writeFileSync(join(env.ZN_CONFIG_DIR, "zotero-compat.json"), JSON.stringify(off));
	const app: App = { name: "zinc", base: `http://127.0.0.1:${port}`, stop: launch(dir, zincExe, ["--db", join(dir, "bench.sqlite")], env) };
	await until("Zinc's local API", async () => Number.isFinite(await total(app)));
	await Bun.sleep(4000);
	return app;
}

type Samples = Record<string, number[]>;
const results: Record<string, Samples> = { zotero: {}, zinc: {} };
const references: Record<string, Record<string, string[]>> = { zotero: {}, zinc: {} };
const work = mkdtempSync(join(tmpdir(), "zinc-connector-bench-"));

async function measure(app: App, run: number) {
	const add = (what: string, ms: number) => (results[app.name]![what] ??= []).push(ms);
	await save(app, [paper(9000, "warm")], `warm-${run}`); // the first request of a new library sets things up
	for (let i = 0; i < 10; i++) add("save one", await save(app, [paper(i, "one")], `one-${run}-${i}`));
	for (let i = 0; i < 3; i++) add("save 25", await save(app, Array.from({ length: 25 }, (_, n) => paper(i * 25 + n, "many")), `many-${run}-${i}`));
	await save(app, Array.from({ length: PAPERS }, (_, n) => paper(n, "cite")), `cite-${run}`);
	for (const style of styles) {
		for (let start = 0; start < PAPERS; start += PAGE) {
			const r = await cite(app, style, start);
			add(`cite ${style}`, r.ms);
			(references[app.name]![`${style} ${start}`] ??= r.bibs);
		}
	}
}

try {
	for (let run = 0; run < runs; run++) {
		// the order changes from run to run, so that neither app always goes first
		const order = run % 2 ? [startZinc, startZotero] : [startZotero, startZinc];
		for (const start of order) {
			const zotero = start === startZotero;
			const app = await start(join(work, `${zotero ? "zotero" : "zinc"}-${run}`), zotero ? 23141 : 23142);
			try {
				await measure(app, run);
			} finally {
				await app.stop();
			}
		}
		console.log(`run ${run + 1} of ${runs} done`);
	}
	const mid = (a: number[]) => {
		const s = [...a].sort((x, y) => x - y);
		return s.length % 2 ? s[(s.length - 1) / 2]! : (s[s.length / 2 - 1]! + s[s.length / 2]!) / 2;
	};
	const f = (ms: number) => (ms < 100 ? ms.toFixed(1) : Math.round(ms).toString());
	const show = (a: number[]) => `${f(mid(a))} ms (${f(Math.min(...a))} to ${f(Math.max(...a))})`;
	for (const what of Object.keys(results.zotero!)) {
		const [z, n] = [results.zotero![what]!, results.zinc![what]!];
		let note = "";
		if (what.startsWith("cite ")) {
			const pairs = Object.keys(references.zotero!).filter((k) => k.startsWith(`${what.slice(5)} `));
			const all = pairs.flatMap((k) => references.zotero![k]!.map((b, i) => [b, references.zinc![k]![i]!] as const));
			const same = all.filter(([a, b]) => a === b).length;
			note = ` | same references ${same} of ${all.length}`;
			const other = all.find(([a, b]) => a !== b);
			if (other) note += `\n    Zotero: ${other[0]}\n    Zinc:   ${other[1]}`;
		}
		console.log(`${what} | Zotero ${show(z)} | Zinc ${show(n)} | ${(mid(z) / mid(n)).toFixed(1)}x${note}`);
	}
	const out = opt("json", "");
	if (out) writeFileSync(out, JSON.stringify(results, null, 1));
} catch (e) {
	console.error(e);
	process.exitCode = 1;
} finally {
	rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 500 });
}

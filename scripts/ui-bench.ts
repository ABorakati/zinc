// How long does using Zinc take? Starts the real app on a throwaway copy of a library, sends it mouse and key
// messages, and measures the wait and the processor time. Windows only.
//
//   bun scripts/ui-bench.ts --make big.sqlite --items 12000            a made-up library (needs zinc-test-library)
//   bun scripts/ui-bench.ts --db big.sqlite zinc-gpui.exe              measure one version
//   bun scripts/ui-bench.ts --db big.sqlite old\zinc-gpui.exe new\zinc-gpui.exe --runs 5      compare two
//   options: --only scroll,type   --json out.json   --shots <folder>
//
// Use release builds, on mains power, with nothing else running. Every run is a fresh start; two versions take turns.
// Each version first starts once without being measured, which also upgrades an older library.
// The window moves outside the screen as soon as it opens and gets messages, so the mouse and keyboard stay free.
//   freeze   the longest time the window did not answer (what a user feels as a stutter)
//   window   processor time of the window's thread, per step
//   all      processor time of all threads, per step
//   done     time from the last step until Zinc stopped working on it
import { dlopen, FFIType as T, ptr } from "bun:ffi";
import { Database } from "bun:sqlite";
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { deflateSync } from "node:zlib";

const { values: opt, positionals: exes } = parseArgs({
	allowPositionals: true,
	options: {
		db: { type: "string" },
		runs: { type: "string", default: "3" },
		only: { type: "string" },
		json: { type: "string" },
		shots: { type: "string" },
		make: { type: "string" },
		items: { type: "string", default: "12000" },
	},
});

if (opt.make) {
	makeLibrary(resolve(opt.make), Number(opt.items));
	process.exit(0);
}
if (process.platform !== "win32" || !opt.db || exes.length < 1 || exes.length > 2) {
	console.error("usage: bun scripts/ui-bench.ts --db <library.sqlite> <zinc-gpui.exe> [<other zinc-gpui.exe>]  (Windows)");
	process.exit(2);
}

const { symbols: user } = dlopen("user32.dll", {
	SetProcessDpiAwarenessContext: { args: [T.i64], returns: T.i32 },
	FindWindowExW: { args: [T.u64, T.u64, T.ptr, T.ptr], returns: T.u64 },
	GetWindowThreadProcessId: { args: [T.u64, T.ptr], returns: T.u32 },
	IsWindowVisible: { args: [T.u64], returns: T.i32 },
	SetWindowPos: { args: [T.u64, T.u64, T.i32, T.i32, T.i32, T.i32, T.u32], returns: T.i32 },
	GetDpiForWindow: { args: [T.u64], returns: T.u32 },
	GetWindowRect: { args: [T.u64, T.ptr], returns: T.i32 },
	ClientToScreen: { args: [T.u64, T.ptr], returns: T.i32 },
	PostMessageW: { args: [T.u64, T.u32, T.u64, T.i64], returns: T.i32 },
	SendMessageTimeoutW: { args: [T.u64, T.u32, T.u64, T.i64, T.u32, T.u32, T.ptr], returns: T.i64 },
	GetDC: { args: [T.u64], returns: T.u64 },
	ReleaseDC: { args: [T.u64, T.u64], returns: T.i32 },
	PrintWindow: { args: [T.u64, T.u64, T.u32], returns: T.i32 },
});
const { symbols: gdi } = dlopen("gdi32.dll", {
	CreateCompatibleDC: { args: [T.u64], returns: T.u64 },
	CreateCompatibleBitmap: { args: [T.u64, T.i32, T.i32], returns: T.u64 },
	SelectObject: { args: [T.u64, T.u64], returns: T.u64 },
	GetDIBits: { args: [T.u64, T.u64, T.u32, T.u32, T.ptr, T.ptr, T.u32], returns: T.i32 },
	DeleteObject: { args: [T.u64], returns: T.i32 },
	DeleteDC: { args: [T.u64], returns: T.i32 },
});
const { symbols: kernel } = dlopen("kernel32.dll", {
	OpenProcess: { args: [T.u32, T.i32, T.u32], returns: T.u64 },
	OpenThread: { args: [T.u32, T.i32, T.u32], returns: T.u64 },
	CloseHandle: { args: [T.u64], returns: T.i32 },
	QueryProcessCycleTime: { args: [T.u64, T.ptr], returns: T.i32 },
	QueryThreadCycleTime: { args: [T.u64, T.ptr], returns: T.i32 },
	GetCurrentThread: { args: [], returns: T.u64 },
	GetSystemPowerStatus: { args: [T.ptr], returns: T.i32 },
});
dlopen("winmm.dll", { timeBeginPeriod: { args: [T.u32], returns: T.u32 } }).symbols.timeBeginPeriod(1);
user.SetProcessDpiAwarenessContext(-4); // real pixels

const now = () => performance.now();
const cell = new BigUint64Array(1);
const threadCycles = (h: bigint) => (kernel.QueryThreadCycleTime(h, ptr(cell)), Number(cell[0]));
const processCycles = (h: bigint) => (kernel.QueryProcessCycleTime(h, ptr(cell)), Number(cell[0]));
// The cycle counters run at one fixed speed; find it with work of our own.
const cyclesPerMs = (() => {
	const self = BigInt(kernel.GetCurrentThread());
	const c = threadCycles(self);
	const t = now();
	while (now() - t < 200);
	return (threadCycles(self) - c) / (now() - t);
})();

const CLASS = Buffer.from("Zed::Window\0", "utf16le");
const W = 1400;
const H = 900; // window size in Zinc's own units, at any display scaling

/** One running Zinc on its own copy of the library. */
class Zinc {
	windowMs = 0;
	private hwnd = 0n; // the newest window
	private seen = new Set<bigint>();
	private scale = 1;
	private thread = 0n;
	private process = 0n;
	private freeze = 0;
	private constructor(
		private child: Bun.Subprocess,
		private dir: string,
	) {}

	/** `from` is a library, or a folder that `warmUp` saved. */
	static async start(exe: string, from: string): Promise<Zinc> {
		const dir = mkdtempSync(join(tmpdir(), "zinc-ui-bench-"));
		if (from.endsWith(".sqlite")) copyFileSync(from, join(dir, "copy.sqlite"));
		else cpSync(from, dir, { recursive: true });
		const t = now();
		const child = Bun.spawn([exe, "--light", "--view", "table", "--db", join(dir, "copy.sqlite")], {
			env: { ...process.env, ZN_AUTOMATION: "1", ZN_CONFIG_DIR: join(dir, "config"), ZN_DATA_DIR: join(dir, "data") },
			stdout: "ignore",
			stderr: "ignore",
		});
		const zinc = new Zinc(child, dir);
		while (!zinc.catchWindow()) {
			if (now() - t > 60_000 || child.exitCode !== null) {
				await zinc.stop();
				throw new Error(`${exe} opened no window`);
			}
			Bun.sleepSync(1);
		}
		zinc.windowMs = now() - t;
		zinc.process = BigInt(kernel.OpenProcess(0x1000, 0, child.pid));
		return zinc;
	}

	/** Takes over a window Zinc has opened since the last call, and moves it outside the screen. */
	private catchWindow(): boolean {
		const pid = new Uint32Array(1);
		for (let h = 0n; (h = BigInt(user.FindWindowExW(0, h, ptr(CLASS), null))) !== 0n;) {
			const thread = user.GetWindowThreadProcessId(h, ptr(pid));
			if (this.seen.has(h) || pid[0] !== this.child.pid || !user.IsWindowVisible(h)) continue;
			this.seen.add(h);
			this.hwnd = h;
			if (!this.thread) this.thread = BigInt(kernel.OpenThread(0x0800, 0, thread));
			this.scale = user.GetDpiForWindow(h) / 96;
			const px = (v: number) => Math.round(v * this.scale);
			user.SetWindowPos(h, 0, 20_000, 100, px(W), px(H), 0x0014); // no focus, no change of order
			return true;
		}
		return false;
	}

	/** Lets Zinc finish what it does once for a library, and saves library and settings to the folder `to`. */
	async warmUp(to: string) {
		const limit = now() + 60_000;
		for (let quiet = now(); now() - quiet < 2000 && now() < limit;) {
			if (this.catchWindow()) quiet = now();
			const asked = now();
			const last = this.settle();
			if (last - asked > 20) quiet = last; // it worked in the meantime
		}
		await this.stop(to);
	}

	async stop(saveTo?: string) {
		if (this.thread) kernel.CloseHandle(this.thread);
		if (this.process) kernel.CloseHandle(this.process);
		this.child.kill();
		await this.child.exited;
		if (saveTo) {
			const db = new Database(join(this.dir, "copy.sqlite"));
			db.run("PRAGMA wal_checkpoint(TRUNCATE)");
			db.close();
			cpSync(this.dir, saveTo, { recursive: true });
		}
		remove(this.dir);
	}

	/** Processor time so far in ms: the window's thread, all threads. */
	cpu(): [number, number] {
		return [threadCycles(this.thread) / cyclesPerMs, processCycles(this.process) / cyclesPerMs];
	}

	/** Waits, and asks the window again and again whether it answers. */
	wait(until: number) {
		do {
			const t = now();
			user.SendMessageTimeoutW(this.hwnd, 0, 0, 0, 0, 30_000, ptr(cell));
			this.freeze = Math.max(this.freeze, now() - t);
			Bun.sleepSync(Math.max(1, Math.min(8, until - now())));
		} while (now() < until);
	}
	takeFreeze() {
		const f = this.freeze;
		this.freeze = 0;
		return f;
	}

	/**
	 * Waits until all threads have been quiet for 300 ms; returns when they last worked. An open Zinc wakes up
	 * for a few ms now and then, so only 15 ms of work within 100 ms counts.
	 */
	settle(limit = 60_000): number {
		const start = now();
		let last = start;
		const seen = [{ at: start, cpu: this.cpu()[1] }];
		while (now() - last < 300 && now() - start < limit) {
			this.wait(now() + 20);
			seen.push({ at: now(), cpu: this.cpu()[1] });
			if (seen.length > 6) seen.shift();
			if (seen.at(-1)!.cpu - seen[0]!.cpu < 15) continue;
			const busy = seen.findLast((x, i) => i > 0 && x.cpu - seen[i - 1]!.cpu > 3);
			if (busy) last = Math.max(last, busy.at);
		}
		return last;
	}

	private at(x: number, y: number) {
		return BigInt((Math.round(y * this.scale) << 16) | Math.round(x * this.scale));
	}
	move(x: number, y: number) {
		user.PostMessageW(this.hwnd, 0x0200, 0, this.at(x, y));
	}
	click(x: number, y: number) {
		this.move(x, y);
		user.PostMessageW(this.hwnd, 0x0201, 1, this.at(x, y));
		user.PostMessageW(this.hwnd, 0x0202, 0, this.at(x, y));
	}
	wheel(x: number, y: number, notches: number) {
		const p = new Int32Array([Math.round(x * this.scale), Math.round(y * this.scale)]);
		user.ClientToScreen(this.hwnd, ptr(p)); // this message alone uses positions on the screen
		const where = BigInt(((p[1]! & 0xffff) << 16) | (p[0]! & 0xffff));
		user.PostMessageW(this.hwnd, 0x020a, BigInt((notches * 120) & 0xffff) << 16n, where);
	}
	key(vk: number) {
		user.PostMessageW(this.hwnd, 0x0100, vk, 1);
		user.PostMessageW(this.hwnd, 0x0101, vk, 0xc0000001);
	}
	letter(c: string) {
		user.PostMessageW(this.hwnd, 0x0102, c.charCodeAt(0), 1);
	}

	/** The window's picture: 4 bytes (blue, green, red, unused) for each pixel. */
	picture() {
		const r = new Int32Array(4);
		user.GetWindowRect(this.hwnd, ptr(r));
		const [w, h] = [r[2]! - r[0]!, r[3]! - r[1]!];
		const screen = user.GetDC(0);
		const dc = gdi.CreateCompatibleDC(screen);
		const bmp = gdi.CreateCompatibleBitmap(screen, w, h);
		const old = gdi.SelectObject(dc, bmp);
		user.PrintWindow(this.hwnd, dc, 2);
		gdi.SelectObject(dc, old);
		const head = new Int32Array([40, w, -h, 1 | (32 << 16), 0, 0, 0, 0, 0, 0]);
		const data = new Uint8Array(w * h * 4);
		gdi.GetDIBits(dc, bmp, 0, h, ptr(data), ptr(head), 0);
		gdi.DeleteObject(bmp);
		gdi.DeleteDC(dc);
		user.ReleaseDC(0, screen);
		return { w, h, data };
	}
}

type Result = Record<string, number>;
const LIST = 620; // a place in the item list
const ROWS = [330, 450] as const;
const SEARCH = [560, 84] as const;

/** Sends `count` steps at `rate` a second, then waits until Zinc is done with them. */
function measure(z: Zinc, count: number, rate: number, step: (i: number) => void): Result {
	z.settle();
	const before = Bun.hash(z.picture().data);
	z.settle();
	z.takeFreeze();
	const [window0, all0] = z.cpu();
	const start = now();
	for (let i = 0; i < count; i++) {
		step(i);
		if (i < count - 1) z.wait(start + ((i + 1) * 1000) / rate);
	}
	const last = now();
	const done = z.settle() - last;
	const [window1, all1] = z.cpu();
	const freeze = z.takeFreeze();
	if (Bun.hash(z.picture().data) === before) console.warn("    nothing changed on screen: did this step do anything?");
	return { freeze, window: (window1 - window0) / count, all: (all1 - all0) / count, done };
}

/** Types into the empty search box. */
function search(z: Zinc, word: string): Result {
	z.click(...SEARCH);
	for (let i = 0; i < 12; i++) z.key(0x08);
	return measure(z, word.length, 8, (i) => z.letter(word[i]!));
}
const DOWN = 0x28;
const ACTIONS: Record<string, (z: Zinc) => Result> = {
	scroll: (z) => measure(z, 90, 30, () => z.wheel(LIST, 400, -1)),
	hover: (z) => measure(z, 120, 60, (i) => z.move(LIST + (i % 50), 200 + ((i * 7) % 500))),
	click: (z) => measure(z, 12, 2, (i) => z.click(LIST, ROWS[i % 2]!)),
	press: (z) => (z.click(LIST, ROWS[0]), measure(z, 16, 4, () => z.key(DOWN))),
	held: (z) => (z.click(LIST, ROWS[0]), measure(z, 90, 30, () => z.key(DOWN))),
	"type d": (z) => search(z, "d"),
	"type dopamine": (z) => search(z, "dopamine"),
};

async function run(exe: string, db: string, shots?: string): Promise<Record<string, Result>> {
	const z = await Zinc.start(exe, db);
	const shot = (name: string) => shots && savePng(join(shots, `${name}.png`), z.picture());
	try {
		const born = now() - z.windowMs;
		const done = z.settle() - born;
		const out: Record<string, Result> = { start: { freeze: z.takeFreeze(), window: z.windowMs, all: z.cpu()[1], done } };
		shot("start");
		for (const [name, act] of Object.entries(ACTIONS)) {
			if (opt.only && !opt.only.split(",").some((o) => name.startsWith(o))) continue;
			out[name] = act(z);
			shot(name);
		}
		return out;
	} finally {
		await z.stop();
	}
}

const power = new Uint8Array(12);
kernel.GetSystemPowerStatus(ptr(power));
if (power[0] === 0) console.warn("On battery: the numbers will be slower and vary more.");

const warm = mkdtempSync(join(tmpdir(), "zinc-ui-bench-"));
process.on("exit", () => remove(warm));
for (const [i, exe] of exes.entries()) {
	await (await Zinc.start(resolve(exe), resolve(opt.db))).warmUp(join(warm, String(i)));
}

const runs = exes.map(() => [] as Record<string, Result>[]);
for (let n = 0; n < Number(opt.runs); n++) {
	for (const [i, exe] of exes.entries()) {
		console.error(`run ${n + 1}, ${exes.length > 1 ? ["before", "after"][i] : basename(exe)}`);
		const shots = n === 0 && opt.shots ? join(opt.shots, String(i)) : undefined;
		runs[i]!.push(await run(resolve(exe), join(warm, String(i)), shots));
	}
}
const middle = (list: number[]) => list.toSorted((a, b) => a - b)[list.length >> 1]!;
const show = (v: number) => (v < 10 ? v.toFixed(1) : v.toFixed(0));
const range = (v: number[]) => `${show(middle(v))} (${show(Math.min(...v))} to ${show(Math.max(...v))})`;
const rows = Object.keys(runs[0]![0]!).flatMap((action) =>
	runs.map((list, i) => {
		const of = (what: string) => list.map((r) => r[action]![what]!);
		const done = of("done");
		return {
			"ms, middle run": action === "start" ? "start (window = appears)" : action,
			...(runs.length > 1 && { version: i ? "after" : "before" }),
			freeze: range(of("freeze")),
			window: range(of("window")),
			all: range(of("all")),
			done: middle(done) >= 1 ? range(done) : "at once",
		};
	}),
);
console.table(rows);
if (opt.json) writeFileSync(opt.json, JSON.stringify({ exes, runs }, null, 1));
process.exit(0);

function remove(dir: string) {
	for (let i = 0; existsSync(dir) && i < 20; i++) {
		try {
			rmSync(dir, { recursive: true, force: true });
		} catch {
			// Windows lets go of the files a moment later
		}
		if (existsSync(dir)) Bun.sleepSync(100);
	}
}

/** A library of made-up papers, written with the app's own code by `zinc-test-library`. */
function makeLibrary(out: string, count: number) {
	const dirs = [process.env.CARGO_TARGET_DIR, join(import.meta.dir, "..", "gpui-rs", "target")].filter((d) => !!d);
	const tool = dirs.flatMap((d) => ["release", "debug"].map((p) => join(d!, p, "zinc-test-library.exe"))).find((p) => existsSync(p));
	if (!tool) throw new Error("build it first: cargo build --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-test-library");
	const about = ["dopamine", "transplantation", "memory", "sleep", "vision", "diabetes", "sepsis", "ageing", "pain", "stroke"];
	const kind = ["A randomised trial of", "Long-term outcomes of", "Models of", "A review of", "Methods for the study of"];
	const names = ["Smith", "Garcia", "Chen", "Novak", "Okafor", "Haddad", "Larsen", "Rossi", "Tanaka", "Dubois"];
	const pick = (list: string[], n: number) => list[n % list.length]!;
	const items = Array.from({ length: count }, (_, i) => {
		const n = (i * 7919) % count; // a mixed order, the same every time
		return {
			key: `B${[...Array(7)].map((_, k) => "ABCDEFGHJK"[Math.floor(i / 10 ** k) % 10]).join("")}`,
			itemType: "journalArticle",
			title: `${pick(kind, n)} ${pick(about, n >> 2)} and ${pick(about, (n >> 4) + 3)}, part ${i + 1}`,
			creators: [0, 1, 2].map((k) => ({ creatorType: "author", firstName: "A.", lastName: pick(names, n + k * 3) })),
			date: String(1990 + (n % 36)),
			publicationTitle: `Journal of ${pick(about, n >> 3)} research`,
			volume: String(n % 60),
			abstractNote: `We studied ${pick(about, n >> 2)} in ${n} people. `.repeat(6),
		};
	});
	const made = Bun.spawnSync([tool, out], { stdin: Buffer.from(JSON.stringify({ items })), stdout: "ignore", stderr: "inherit" });
	if (made.exitCode !== 0) process.exit(made.exitCode ?? 1);
	console.log(`${count} papers in ${out}`);
}

function savePng(path: string, { w, h, data }: { w: number; h: number; data: Uint8Array }) {
	mkdirSync(dirname(path), { recursive: true });
	const raw = Buffer.alloc((w * 3 + 1) * h);
	for (let y = 0, i = 0, o = 0; y < h; y++) {
		o++;
		for (let x = 0; x < w; x++, i += 4, o += 3) {
			raw[o] = data[i + 2]!;
			raw[o + 1] = data[i + 1]!;
			raw[o + 2] = data[i]!;
		}
	}
	const part = (name: string, body: Uint8Array) => {
		const b = Buffer.concat([Buffer.alloc(4), Buffer.from(name), body, Buffer.alloc(4)]);
		b.writeUInt32BE(body.length, 0);
		b.writeUInt32BE(Bun.hash.crc32(b.subarray(4, -4)), b.length - 4);
		return b;
	};
	const head = Buffer.from([0, 0, 0, 0, 0, 0, 0, 0, 8, 2, 0, 0, 0]);
	head.writeUInt32BE(w, 0);
	head.writeUInt32BE(h, 4);
	const sign = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
	writeFileSync(
		path,
		Buffer.concat([sign, part("IHDR", head), part("IDAT", deflateSync(raw, { level: 1 })), part("IEND", Buffer.alloc(0))]),
	);
}

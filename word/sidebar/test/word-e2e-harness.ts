// Multi-instance harness host for real-Word E2E tests: atomic ephemeral ports (--port 0 --port-file),
// isolated per-worker scratch files, tracked WINWORD.EXE PIDs, and guaranteed PID-scoped cleanup on
// normal exit, test failure, or Ctrl+C / SIGTERM (never touches any other running Word).
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Host } from "../src/host";
import { HARNESS_EXE, SIDEBAR_DIR, WORD_DIST } from "./harness-host";

export { HARNESS_EXE, SIDEBAR_DIR, WORD_DIST };

type Sock = { write(data: string): number; end(): void };
type PendingRequest = { resolve: (value: unknown) => void; reject: (err: Error) => void };
type EventHandler = (data: unknown) => void;

const activeHosts = new Set<WordHarnessHost>();
let signalsInstalled = false;

/** Force-kill one specific WINWORD.EXE by PID, verified by image name so no other process or user Word is ever touched. */
export function killWordPid(pid: number | null | undefined): void {
	if (!pid || !Number.isInteger(pid) || pid <= 0) return;
	try {
		Bun.spawnSync(["taskkill", "/F", "/FI", "IMAGENAME eq WINWORD.EXE", "/FI", `PID eq ${pid}`], {
			stdout: "ignore",
			stderr: "ignore",
		});
	} catch { }
}

function installSignalCleanup(): void {
	if (signalsInstalled) return;
	signalsInstalled = true;
	const cleanupAll = () => {
		for (const h of [...activeHosts]) h.forceCleanupSync();
	};
	process.on("exit", cleanupAll);
	for (const sig of ["SIGINT", "SIGTERM", "SIGHUP"] as const) {
		process.on(sig, () => {
			cleanupAll();
			process.exit(sig === "SIGINT" ? 130 : 143);
		});
	}
}

export interface WordHarnessStartArgs {
	db: string;
	settings: string;
	cache: string;
	workDir: string;
	allowOtherWord?: boolean;
}

export class WordHarnessHost implements Host {
	private proc!: Bun.Subprocess<"ignore", "inherit", "inherit">;
	private sock: Sock | null = null;
	private seq = 0;
	private buf = "";
	private pending = new Map<number, PendingRequest>();
	private handlers = new Map<string, EventHandler[]>();
	private stopping: Promise<void> | null = null;
	private exited = false;
	wordPid: number | null = null;

	static async start(args: WordHarnessStartArgs): Promise<WordHarnessHost> {
		installSignalCleanup();
		mkdirSync(args.workDir, { recursive: true });
		const h = new WordHarnessHost();
		// Per-worker dummy launcher so parallel workers never race on a shared temp file.
		const noLauncher = join(args.workDir, "zn-tests-never-start-zinc.txt");
		writeFileSync(noLauncher, "Word add-in tests must not start Zinc.\n");
		const portFile = join(args.workDir, "harness-port.txt");
		const env: Record<string, string | undefined> = {
			...process.env,
			ZN_SIDEBAR_DIR: SIDEBAR_DIR,
			// Citations are formatted by Zinc. A test must never reach the user's own Zinc (their library) or start it:
			// formatting goes to the test app named by ZN_CITE_API, else to a closed port so the test fails clearly.
			ZN_API: process.env.ZN_CITE_API || "http://127.0.0.1:9",
			ZN_LAUNCHER: noLauncher,
		};
		if (args.allowOtherWord) env.ZN_HARNESS_ALLOW_OTHER_WORD = "1";

		h.proc = Bun.spawn(
			[
				HARNESS_EXE,
				"--db",
				args.db,
				"--settings",
				args.settings,
				"--cache",
				args.cache,
				"--port",
				"0",
				"--port-file",
				portFile,
			],
			{
				env,
				stdin: "ignore",
				stdout: "inherit",
				stderr: "inherit",
			},
		);
		h.proc.exited.then(() => {
			h.exited = true;
		});
		activeHosts.add(h);

		let port = 0;
		for (let i = 0; i < 150; i++) {
			if (existsSync(portFile)) {
				const raw = readFileSync(portFile, "utf8").trim();
				const parsed = Number.parseInt(raw, 10);
				if (parsed > 0) {
					port = parsed;
					break;
				}
			}
			if (h.exited) {
				activeHosts.delete(h);
				throw new Error("harness exited before reporting its port (rebuild with: pwsh word/build.ps1 -Harness)");
			}
			await Bun.sleep(100);
		}
		if (!port) {
			h.forceCleanupSync();
			throw new Error("timed out waiting for harness to report its port (rebuild with: pwsh word/build.ps1 -Harness)");
		}

		let lastErr: unknown;
		for (let i = 0; i < 100; i++) {
			if (h.exited) {
				activeHosts.delete(h);
				throw new Error("harness exited before accepting a connection");
			}
			try {
				// Bun.connect returns a Socket whose write/end subset matches Sock.
				const connected = (await Bun.connect({
					hostname: "127.0.0.1",
					port,
					socket: {
						data: (_s, data) => h.onData(Buffer.from(data).toString("utf8")),
						close: () => h.failAll("harness connection closed"),
						error: (_s, e) => h.failAll(String(e)),
					},
				})) as unknown as Sock;
				h.sock = connected;
				return h;
			} catch (e) {
				lastErr = e;
				await Bun.sleep(100);
			}
		}
		h.forceCleanupSync();
		throw new Error("could not connect to the harness: " + String(lastErr));
	}

	/** Start this harness's private invisible Word and record its PID for guaranteed cleanup. */
	async startWord(opts?: { allowOtherWord?: boolean }): Promise<{ pid: number; version: string }> {
		const res = await this.call<{ pid: number; version: string }>(
			"h.start",
			opts?.allowOtherWord ? { allowOtherWord: true } : {},
		);
		this.wordPid = res.pid;
		return res;
	}

	private onData(chunk: string): void {
		this.buf += chunk;
		let nl: number;
		while ((nl = this.buf.indexOf("\n")) >= 0) {
			const line = this.buf.slice(0, nl).trim();
			this.buf = this.buf.slice(nl + 1);
			if (!line) continue;
			let parsed: unknown;
			try {
				parsed = JSON.parse(line);
			} catch {
				continue;
			}
			if (!parsed || typeof parsed !== "object" || !("id" in parsed) || typeof parsed.id !== "number") continue;
			const p = this.pending.get(parsed.id);
			if (!p) continue;
			this.pending.delete(parsed.id);
			if ("error" in parsed && parsed.error && typeof parsed.error === "object" && "message" in parsed.error) {
				p.reject(new Error(String(parsed.error.message)));
			} else {
				p.resolve("result" in parsed ? parsed.result : undefined);
			}
		}
	}

	private failAll(msg: string): void {
		for (const p of this.pending.values()) p.reject(new Error(msg));
		this.pending.clear();
	}

	call<T = unknown>(method: string, params: Record<string, unknown> = {}): Promise<T> {
		if (!this.sock) return Promise.reject(new Error("harness socket is not connected"));
		const id = ++this.seq;
		const { promise, resolve, reject } = Promise.withResolvers<T>();
		// Narrow unknown JSON-RPC reply to the caller-declared response shape T.
		this.pending.set(id, { resolve: (v) => resolve(v as T), reject });
		this.sock.write(JSON.stringify({ id, method, params }) + "\n");
		return promise;
	}

	on(event: string, cb: EventHandler): void {
		const l = this.handlers.get(event) ?? [];
		l.push(cb);
		this.handlers.set(event, l);
	}

	/** Ask Word to quit cleanly, then guarantee both the harness process and its Word PID are gone. */
	stop(): Promise<void> {
		if (this.stopping) return this.stopping;
		this.stopping = (async () => {
			try {
				if (this.sock) {
					await Promise.race([this.call("h.quit"), Bun.sleep(15_000)]);
				}
			} catch { }
			try {
				this.sock?.end();
			} catch { }
			this.sock = null;
			try {
				const code = await Promise.race([this.proc.exited, Bun.sleep(6_000).then(() => -1)]);
				if (code === -1 && !this.exited) this.proc.kill();
			} catch { }
			const pid = this.wordPid;
			this.wordPid = null;
			killWordPid(pid);
			activeHosts.delete(this);
		})();
		return this.stopping;
	}

	/** Synchronous last-resort teardown for signal/exit handlers: kills only this harness and its own Word PID. */
	forceCleanupSync(): void {
		activeHosts.delete(this);
		const pid = this.wordPid;
		this.wordPid = null;
		try {
			this.sock?.end();
		} catch { }
		this.sock = null;
		if (!this.exited) {
			try {
				this.proc.kill();
			} catch { }
		}
		killWordPid(pid);
	}
}

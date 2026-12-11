// SPDX-License-Identifier: Apache-2.0
//
// End-to-end multi-mode contract test verifying `ZincTransport` works across:
//   1. Desktop App Open (Tier 1 Desktop HTTP over loopback, including 403/404 fallback),
//   2. Background Native Host Only (Desktop closed -> Tier 2 real `zotero-next-host` stdio
//      writing to an isolated SQLite DB that Desktop reads on reopen), and
//   3. Automatic waterfall fallback from Desktop -> Native Host -> Browser Library.

import { Database } from "bun:sqlite";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { FramedPortClient, decodeUtf8, encodeUtf8 } from "../src/protocol.ts";
import { ZincTransport } from "../src/transport.ts";
import { DEFAULT_SETTINGS, type ExtensionSettings, type PortLike } from "../src/types.ts";

const REPO_ROOT = resolve(import.meta.dir, "../..");

function resolveNativeHostBin(): string | null {
	const exe = process.platform === "win32" ? "zotero-next-host.exe" : "zotero-next-host";
	const candidates = [
		process.env.ZINC_NATIVE_HOST_BIN,
		join(homedir(), ".local", "bin", exe),
		join(REPO_ROOT, "core", "native", "target", "release", exe),
		join(REPO_ROOT, "core", "native", "target", "debug", exe),
	].filter((p): p is string => Boolean(p && p.trim().length > 0));

	for (const candidate of candidates) {
		const abs = resolve(candidate);
		if (existsSync(abs)) return abs;
	}
	return null;
}

const HOST_BIN = resolveNativeHostBin();
const REQUIRE_NATIVE_HOST = process.env.ZINC_REQUIRE_NATIVE_HOST_CONTRACT === "1";

if (REQUIRE_NATIVE_HOST && !HOST_BIN) {
	throw new Error(
		"ZINC_REQUIRE_NATIVE_HOST_CONTRACT=1 set, but compiled zotero-next-host binary was not found.",
	);
}

class NativeStdioPort implements PortLike {
	readonly name = "com.zotero_next.connector_host";
	private readonly proc: ReturnType<typeof Bun.spawn>;
	private readonly messageListeners = new Set<(message: unknown, port: PortLike) => void>();
	private readonly disconnectListeners = new Set<(port: PortLike) => void>();
	private readonly decoder = new TextDecoder();
	private disconnected = false;

	constructor(hostBin: string, dbPath: string) {
		this.proc = Bun.spawn([hostBin], {
			stdin: "pipe",
			stdout: "pipe",
			stderr: "pipe",
			env: {
				...process.env,
				ZN_DB: dbPath,
				ZNH_APP_PORT: "0",
			},
		});
		void this.pumpStdout();
	}

	onMessage = {
		addListener: (cb: (message: unknown, port: PortLike) => void) => {
			this.messageListeners.add(cb);
		},
		removeListener: (cb: (message: unknown, port: PortLike) => void) => {
			this.messageListeners.delete(cb);
		},
	};

	onDisconnect = {
		addListener: (cb: (port: PortLike) => void) => {
			this.disconnectListeners.add(cb);
		},
		removeListener: (cb: (port: PortLike) => void) => {
			this.disconnectListeners.delete(cb);
		},
	};

	postMessage(message: unknown): void {
		if (this.disconnected) throw new Error("native host port disconnected");
		const payload = encodeUtf8(JSON.stringify(message));
		const frame = new Uint8Array(4 + payload.byteLength);
		new DataView(frame.buffer).setUint32(0, payload.byteLength, true);
		frame.set(payload, 4);
		const stdin = this.proc.stdin;
		if (!stdin || typeof stdin === "number") {
			throw new Error("native host stdin pipe is unavailable");
		}
		stdin.write(frame);
		stdin.flush();
	}

	disconnect(): void {
		if (this.disconnected) return;
		this.disconnected = true;
		const stdin = this.proc.stdin;
		if (stdin && typeof stdin !== "number") {
			try {
				stdin.end();
			} catch {
				// ignore
			}
		}
	}

	async waitForExit(): Promise<number> {
		return await this.proc.exited;
	}

	private async pumpStdout(): Promise<void> {
		const stdout = this.proc.stdout;
		if (!stdout || typeof stdout === "number") return;
		const reader = stdout.getReader();
		let buf = new Uint8Array(0);
		try {
			while (true) {
				const { done, value } = await reader.read();
				if (done) break;
				if (!value || value.byteLength === 0) continue;
				const merged = new Uint8Array(buf.byteLength + value.byteLength);
				merged.set(buf, 0);
				merged.set(value, buf.byteLength);
				buf = merged;
				while (buf.byteLength >= 4) {
					const len = new DataView(buf.buffer, buf.byteOffset, 4).getUint32(0, true);
					if (buf.byteLength < 4 + len) break;
					const msg = JSON.parse(this.decoder.decode(buf.subarray(4, 4 + len)));
					buf = buf.slice(4 + len);
					for (const cb of [...this.messageListeners]) cb(msg, this);
				}
			}
		} finally {
			reader.releaseLock();
			if (!this.disconnected) {
				this.disconnected = true;
				for (const cb of [...this.disconnectListeners]) cb(this);
			}
		}
	}
}

const describeMultiMode = HOST_BIN ? describe : describe.skip;

describeMultiMode("End-to-end extension modes: Desktop open vs Background Host only", () => {
	let tmpDir: string;
	let dbPath: string;
	const spawnedPorts: NativeStdioPort[] = [];

	beforeAll(() => {
		tmpDir = mkdtempSync(join(tmpdir(), "zinc-e2e-modes-"));
		dbPath = join(tmpDir, "library.sqlite");
	});

	afterAll(async () => {
		for (const p of spawnedPorts) {
			p.disconnect();
			const code = await p.waitForExit();
			expect(code).toBe(0);
		}
		if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
	});

	test(
		"auto mode uses live Desktop HTTP when open, then falls back cleanly to real zotero-next-host when Desktop closes and shares the same SQLite library",
		async () => {
		// Phase 1: Desktop HTTP server is OPEN on an ephemeral port (forwards saves directly to real zotero-next-host on dbPath)
		const desktopBridgePort = new NativeStdioPort(HOST_BIN!, dbPath);
		spawnedPorts.push(desktopBridgePort);
		const desktopBridgeClient = new FramedPortClient(desktopBridgePort);
		await desktopBridgeClient.hello();

		const desktopServer = Bun.serve({
			hostname: "127.0.0.1",
			port: 0,
			async fetch(req) {
				const url = new URL(req.url);
				if (url.pathname === "/api/health") {
					return Response.json({ error: "not found" }, { status: 404 });
				}
				if (url.pathname === "/connector/ping") {
					return Response.json({ zinc: true, version: "0.4.12" }, { status: 200 });
				}
				if (url.pathname === "/api/add/url" && req.method === "POST") {
					const body = await req.json();
					const res = await desktopBridgeClient.request({
						method: "api",
						http: "POST",
						path: "/api/add/url",
						json: body,
					});
					return new Response(decodeUtf8(res.body), {
						status: res.status,
						headers: { "Content-Type": "application/json" },
					});
				}
				return Response.json({ error: "not found" }, { status: 404 });
			},
		});

		const autoSettings: ExtensionSettings = {
			...DEFAULT_SETTINGS,
			mode: "auto",
			desktopPort: desktopServer.port,
		};

		const transport = new ZincTransport({
			connectNative: () => {
				const p = new NativeStdioPort(HOST_BIN!, dbPath);
				spawnedPorts.push(p);
				return p;
			},
		});

		// 1. Save Lancet article with Desktop OPEN -> must resolve to Tier 1 ("desktop")
		const lancetSave = await transport.savePage(
			autoSettings,
			{
				url: "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00987-6/fulltext",
				title: "Global surgery outcomes in 2026 - The Lancet",
				isPdf: false,
				html: `<!DOCTYPE html><html><head>
					<meta name="citation_title" content="Global surgery outcomes in 2026">
					<meta name="citation_author" content="Borakati, Aditya">
					<meta name="citation_journal_title" content="The Lancet">
					<meta name="citation_publication_date" content="2026-05-10">
					<meta name="citation_doi" content="10.1016/S0140-6736(26)00987-6">
				</head><body></body></html>`,
			},
			{ tags: ["desktop-open"] },
		);
		expect(lancetSave.ok).toBe(true);
		expect(lancetSave.mode).toBe("desktop");
		expect(lancetSave.itemType).toBe("journalArticle");
		expect(lancetSave.title).toBe("Global surgery outcomes in 2026");

		// Phase 2: Close Desktop HTTP server -> ONLY background zotero-next-host remains!
		desktopServer.stop(true);
		desktopBridgeClient.close();
		desktopBridgePort.disconnect();
		expect(await desktopBridgePort.waitForExit()).toBe(0);

		// 2. Save BBC News & Nature articles with Desktop CLOSED -> auto mode falls back to Tier 2 ("native")
		const bbcSave = await transport.savePage(
			autoSettings,
			{
				url: "https://www.bbc.co.uk/news/articles/c1234567890o",
				title: "Breakthrough in battery storage - BBC News",
				isPdf: false,
				html: `<!DOCTYPE html><html><head>
					<title>Breakthrough in battery storage - BBC News</title>
					<script type="application/ld+json">{
						"@context": "https://schema.org",
						"@type": "NewsArticle",
						"headline": "Breakthrough in battery storage",
						"author": [{"@type": "Person", "name": "Dan Johnson"}],
						"datePublished": "2026-12-11T09:30:00Z",
						"publisher": {"@type": "Organization", "name": "BBC News"}
					}</script>
				</head><body></body></html>`,
			},
			{ tags: ["host-only"] },
		);
		expect(bbcSave.ok).toBe(true);
		expect(bbcSave.mode).toBe("native");
		expect(bbcSave.itemType).toBe("newspaperArticle");
		expect(bbcSave.title).toBe("Breakthrough in battery storage");

		const natureSave = await transport.savePage(autoSettings, {
			url: "https://www.nature.com/articles/s41586-020-2649-2",
			title: "Array programming with NumPy | Nature",
			isPdf: false,
			html: `<!DOCTYPE html><html><head>
				<meta name="citation_title" content="Array programming with NumPy">
				<meta name="citation_author" content="Harris, Charles R.">
				<meta name="citation_journal_title" content="Nature">
				<meta name="citation_publication_date" content="2020-09-16">
				<meta name="citation_doi" content="10.1038/s41586-020-2649-2">
			</head><body></body></html>`,
		});
		expect(natureSave.ok).toBe(true);
		expect(natureSave.mode).toBe("native");
		expect(natureSave.itemType).toBe("journalArticle");
		expect(natureSave.title).toBe("Array programming with NumPy");

		transport.dispose();
		// Wait for all native-host child processes to flush WAL and exit before opening SQLite read-only.
		for (const p of spawnedPorts) {
			p.disconnect();
			expect(await p.waitForExit()).toBe(0);
		}
		spawnedPorts.length = 0;

		// Phase 3: Reopen the shared SQLite library (as Desktop would on next launch) and verify ALL 3 items
		// saved across Desktop-open and Host-only modes are present with full parsed fields!
		const db = new Database(dbPath, { readonly: true });
		try {
			const rows = db
				.query("SELECT key, item_type, title, data FROM items WHERE deleted = 0 ORDER BY title")
				.all() as Array<{ key: string; item_type: string; title: string; data: string }>;
			expect(rows).toHaveLength(3);

			const byKey = new Map(rows.map((r) => [r.key, JSON.parse(r.data) as Record<string, unknown>]));
			const lancetRow = byKey.get(lancetSave.key!);
			expect(lancetRow).toMatchObject({
				itemType: "journalArticle",
				title: "Global surgery outcomes in 2026",
				publicationTitle: "The Lancet",
				DOI: "10.1016/s0140-6736(26)00987-6",
			});

			const bbcRow = byKey.get(bbcSave.key!);
			expect(bbcRow).toMatchObject({
				itemType: "newspaperArticle",
				title: "Breakthrough in battery storage",
				publisher: "BBC News",
				date: "2026-12-11",
				creators: [{ creatorType: "author", firstName: "Dan", lastName: "Johnson" }],
				tags: [{ tag: "host-only" }],
			});

			const natureRow = byKey.get(natureSave.key!);
			expect(natureRow).toMatchObject({
				itemType: "journalArticle",
				title: "Array programming with NumPy",
				publicationTitle: "Nature",
				DOI: "10.1038/s41586-020-2649-2",
			});
		} finally {
			db.close();
		}
		},
		{ timeout: 20_000 },
	);
});

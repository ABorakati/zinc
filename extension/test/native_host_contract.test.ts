// SPDX-License-Identifier: Apache-2.0
//
// Cross-layer Native-Messaging contract test: runs the real `ZincTransport` (extension/src/transport.ts)
// and `FramedPortClient` (extension/src/protocol.ts) over Chrome's 4-byte LE length-prefixed stdio
// protocol directly against the compiled Rust `zinc-host` binary backed by an isolated
// temporary SQLite database (`ZN_DB`).
//
// Unlike unit tests using `SimulatedHostPort`, there are NO mocked frames or replies here:
// `hello`, `GET /api/collections`, `POST /api/collections`, `saveItems`/`sessionItems`, and
// `savePage` execute end-to-end across real stdio framing, `zn-connector-host`, and SQLite.

import { Database } from "bun:sqlite";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

import { writeZip } from "../build.ts";
import { moveBrowserLibrary, type MovePort } from "../src/move_library.ts";
import { FramedPortClient, decodeUtf8, encodeUtf8 } from "../src/protocol.ts";
import { ZincTransport } from "../src/transport.ts";
import { DEFAULT_SETTINGS, type ExtensionSettings, type PortLike } from "../src/types.ts";

const REPO_ROOT = resolve(import.meta.dir, "../..");

function resolveNativeHostBin(): string | null {
	const exe = process.platform === "win32" ? "zinc-host.exe" : "zinc-host";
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
		"ZINC_REQUIRE_NATIVE_HOST_CONTRACT=1 was set, but compiled zinc-host binary was not found. " +
			"Set ZINC_NATIVE_HOST_BIN or build core/native/crates/zn-connector-host.",
	);
}

/**
 * Bridges `PortLike` directly to a spawned `zinc-host` child process using
 * Chrome Native Messaging 4-byte little-endian length-prefixed JSON frames.
 */
class NativeStdioPort implements PortLike {
	readonly name = "org.zinc.connector_host";
	private readonly proc: ReturnType<typeof Bun.spawn>;
	private readonly messageListeners = new Set<(message: unknown, port: PortLike) => void>();
	private readonly disconnectListeners = new Set<(port: PortLike) => void>();
	private readonly decoder = new TextDecoder();
	private disconnected = false;
	private stderrChunks: string[] = [];

	constructor(hostBin: string, dbPath: string) {
		this.proc = Bun.spawn([hostBin], {
			stdin: "pipe",
			stdout: "pipe",
			stderr: "pipe",
			env: {
				...process.env,
				ZN_DB: dbPath,
				// The test's own one-file translator folder. Without it the host reads every vendored translator in the
				// repository to answer a status request, which takes longer than the request timeout on a cold disk.
				ZN_TRANSLATORS_DIR: join(dirname(dbPath), "translators"),
				// Never forward to a running desktop app during isolated contract tests.
				ZNH_APP_PORT: "0",
			},
		});
		void this.pumpStdout();
		void this.pumpStderr();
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
				// pipe may already be closed
			}
		}
	}

	async waitForExit(): Promise<number> {
		return await this.proc.exited;
	}

	stderrText(): string {
		return this.stderrChunks.join("");
	}

	private notifyDisconnect(): void {
		if (this.disconnected) return;
		this.disconnected = true;
		for (const cb of [...this.disconnectListeners]) cb(this);
	}

	private async pumpStderr(): Promise<void> {
		const stderr = this.proc.stderr;
		if (!stderr || typeof stderr === "number") return;
		const reader = stderr.getReader();
		try {
			while (true) {
				const { done, value } = await reader.read();
				if (done) break;
				if (value) this.stderrChunks.push(this.decoder.decode(value, { stream: true }));
			}
		} catch {
			// ignore stream close on shutdown
		} finally {
			reader.releaseLock();
		}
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
					const bodyBytes = buf.subarray(4, 4 + len);
					const msg = JSON.parse(this.decoder.decode(bodyBytes));
					buf = buf.slice(4 + len);
					for (const cb of [...this.messageListeners]) cb(msg, this);
				}
			}
		} finally {
			reader.releaseLock();
			this.notifyDisconnect();
		}
	}
}

const describeContract = HOST_BIN ? describe : describe.skip;

describeContract("Native-Host contract: ZincTransport <-> real zinc-host (framed stdio)", () => {
	let tmpDir: string;
	let dbPath: string;
	const spawnedPorts: NativeStdioPort[] = [];
	let transport: ZincTransport;
	const nativeSettings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "native" };

	beforeAll(() => {
		tmpDir = mkdtempSync(join(tmpdir(), "zinc-native-host-contract-"));
		dbPath = join(tmpDir, "library.sqlite");
		mkdirSync(join(tmpDir, "translators"));
		writeFileSync(
			join(tmpDir, "translators", "contract.js"),
			'{\n\t"translatorID": "00000000-0000-4000-8000-000000000000",\n\t"label": "Contract test",\n\t"translatorType": 4\n}\n',
		);
		transport = new ZincTransport({
			fetch: (async () => {
				throw new TypeError("fetch disabled in native host contract test");
			}) as unknown as typeof fetch,
			connectNative: () => {
				const port = new NativeStdioPort(HOST_BIN!, dbPath);
				spawnedPorts.push(port);
				return port;
			},
		});
	});

	afterAll(async () => {
		transport?.dispose();
		for (const port of spawnedPorts) {
			port.disconnect();
			const code = await port.waitForExit();
			expect(code).toBe(0);
		}
		if (tmpDir) {
			rmSync(tmpDir, { recursive: true, force: true });
		}
	});

	test("completes real hello handshake, lists collections, and persists items over framed stdio into isolated SQLite DB", async () => {
		// 1. Real framed stdio `hello` handshake via ZincTransport
		const probe = await transport.probe(nativeSettings);
		expect(probe.mode).toBe("native");
		expect(probe.error).toBeUndefined();
		expect(probe.desktopVersion).toBeTruthy();

		// 2. Real `GET /api/collections` on empty isolated library
		const initialCols = await transport.listCollections(nativeSettings);
		expect(initialCols.mode).toBe("native");
		expect(initialCols.error).toBeUndefined();
		expect(initialCols.collections).toEqual([]);

		// 3. Create a collection and save an item via real framed `POST /api/collections` + `saveItems`
		const directPort = new NativeStdioPort(HOST_BIN!, dbPath);
		spawnedPorts.push(directPort);
		const client = new FramedPortClient(directPort);
		try {
			const hello = await client.hello();
			expect(hello.proto).toBe(2);
			expect(hello.db).toBe(dbPath);

			const colRes = await client.request({
				method: "api",
				http: "POST",
				path: "/api/collections",
				json: { name: "Cardiology" },
			});
			expect(colRes.status).toBe(201);
			const createdCol = JSON.parse(decodeUtf8(colRes.body)) as { key: string; name: string };
			expect(createdCol.name).toBe("Cardiology");

			const saveRes = await client.request({
				method: "saveItems",
				http: "POST",
				json: {
					sessionID: "native-contract-sess-1",
					uri: "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
					items: [
						{
							itemType: "journalArticle",
							title: "Global health outcomes in 2026",
							publicationTitle: "The Lancet",
							DOI: "10.1016/S0140-6736(26)00123-4",
							url: "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
							tags: [{ tag: "medicine" }],
						},
					],
				},
			});
			expect(saveRes.status).toBe(201);

			const sessRes = await client.request({
				method: "sessionItems",
				http: "POST",
				json: { sessionID: "native-contract-sess-1" },
			});
			expect(sessRes.status).toBe(200);
			const sessBody = JSON.parse(decodeUtf8(sessRes.body)) as {
				items: Array<{ key: string; itemType: string; title: string }>;
			};
			expect(sessBody.items).toHaveLength(1);
			const savedKey = sessBody.items[0]!.key;
			expect(sessBody.items[0]!.title).toBe("Global health outcomes in 2026");

			// Verify ZincTransport.listCollections now reads back the created collection from SQLite
			const afterCols = await transport.listCollections(nativeSettings);
			expect(afterCols.mode).toBe("native");
			expect(afterCols.collections.map((c) => c.name)).toEqual(["Cardiology"]);

			// Verify direct SQLite persistence in the isolated temp DB
			const db = new Database(dbPath, { readonly: true });
			try {
				const row = db
					.query("SELECT item_type, title FROM items WHERE key = ?")
					.get(savedKey) as { item_type: string; title: string } | null;
				expect(row).toEqual({
					item_type: "journalArticle",
					title: "Global health outcomes in 2026",
				});
				const tags = db
					.query("SELECT tag FROM item_tags WHERE item_key = ? ORDER BY tag")
					.all(savedKey) as Array<{ tag: string }>;
				expect(tags.map((t) => t.tag)).toEqual(["medicine"]);
			} finally {
				db.close();
			}
		} finally {
			client.close();
		}

		// 4. Exercise ZincTransport.savePage() against real zinc-host (`POST /api/add/url`).
		const pageRes = await transport.savePage(nativeSettings, {
			url: "https://www.bbc.co.uk/news/articles/c1234567890o",
			title: "Breakthrough in battery storage - BBC News",
			isPdf: false,
			html: `<!DOCTYPE html><html><head>
				<title>Breakthrough in battery storage - BBC News</title>
				<meta property="og:site_name" content="BBC News">
				<script type="application/ld+json">{
					"@context": "https://schema.org",
					"@type": "NewsArticle",
					"headline": "Breakthrough in battery storage",
					"publisher": {"@type": "Organization", "name": "BBC News"}
				}</script>
			</head><body></body></html>`,
		});
		expect(pageRes.mode).toBe("native");
		expect(pageRes.ok).toBe(true);
		expect(pageRes.itemType).toBe("newspaperArticle");
		expect(pageRes.title).toBe("Breakthrough in battery storage");

		// 5. "Move your browser library into Zinc": a library export, framed as `importBrowserLibrary`, is merged into
		// another library. The export is the one the host just filled, zipped as the browser library zips its own.
		const exported = join(tmpDir, "export.sqlite");
		const source = new Database(dbPath);
		try {
			source.run(`VACUUM INTO '${exported.replaceAll("'", "''")}'`);
		} finally {
			source.close();
		}
		const zip = writeZip([{ name: "library.sqlite", data: new Uint8Array(readFileSync(exported)) }]);
		const targetPath = join(tmpDir, "target.sqlite");
		const movePort = new NativeStdioPort(HOST_BIN!, targetPath);
		spawnedPorts.push(movePort);
		const moveClient = new FramedPortClient(movePort, { uploadThresholdBytes: 1024 });
		const browser: MovePort = {
			hello: () => moveClient.hello(),
			request: async (req) => ({
				status: 200,
				headers: {},
				body:
					req.path === "/api/browser/export"
						? zip
						: encodeUtf8(JSON.stringify({ items: 2, collections: 1, dataVersion: 1 })),
			}),
		};
		try {
			const outcome = await moveBrowserLibrary(browser, moveClient);
			if (outcome.kind !== "moved") throw new Error("expected a move");
			expect(outcome.result.topLevelItems).toBeGreaterThan(0);
			const target = new Database(targetPath, { readonly: true });
			try {
				const titles = target.query("SELECT title FROM items").all() as { title: string }[];
				expect(titles.map((r) => r.title)).toContain("Global health outcomes in 2026");
			} finally {
				target.close();
			}
		} finally {
			moveClient.close();
		}

		// 6. Verify GET /api/translators/status is allowlisted on the real native host.
		const statusPort = new NativeStdioPort(HOST_BIN!, dbPath);
		spawnedPorts.push(statusPort);
		const statusClient = new FramedPortClient(statusPort);
		try {
			await statusClient.hello();
			const statusRes = await statusClient.request({
				method: "api",
				http: "GET",
				path: "/api/translators/status",
			});
			expect(statusRes.status).toBe(200);
			const body = JSON.parse(decodeUtf8(statusRes.body)) as {
				installed: boolean;
				translatorCount: number;
				webTranslatorCount: number;
				autoDownloadEnabled: boolean;
				translatorDir?: string;
			};
			expect(typeof body.installed).toBe("boolean");
			expect(typeof body.translatorCount).toBe("number");
			expect(typeof body.webTranslatorCount).toBe("number");
			expect(body.autoDownloadEnabled).toBe(false);
			expect(body.translatorDir).toBeUndefined();
		} finally {
			statusClient.close();
		}
	});
});

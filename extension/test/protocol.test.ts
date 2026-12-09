// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, test } from "bun:test";
import {
	FramedPortClient,
	ProtocolError,
	UPLOAD_THRESHOLD_BYTES,
	decodeBase64,
	decodeUtf8,
	encodeBase64,
	encodeUtf8,
} from "../src/protocol.ts";
import type { PortLike } from "../src/types.ts";

class MockPort implements PortLike {
	readonly name: string;
	readonly sent: unknown[] = [];
	disconnected = false;
	private messageListeners = new Set<(message: unknown, port: PortLike) => void>();
	private disconnectListeners = new Set<(port: PortLike) => void>();
	onPostMessage?: (message: unknown, port: MockPort) => void;

	constructor(name = "mock-port") {
		this.name = name;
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
		if (this.disconnected) {
			throw new Error("Attempting to use a disconnected port object");
		}
		this.sent.push(message);
		this.onPostMessage?.(message, this);
	}

	disconnect(): void {
		this.disconnected = true;
	}

	emitMessage(message: unknown): void {
		for (const cb of [...this.messageListeners]) {
			cb(message, this);
		}
	}

	emitDisconnect(): void {
		this.disconnected = true;
		for (const cb of [...this.disconnectListeners]) {
			cb(this);
		}
	}

	listenerCount(): number {
		return this.messageListeners.size + this.disconnectListeners.size;
	}
}

describe("base64 helpers", () => {
	test("round-trips empty, 1, 2, 3 byte boundaries and all 256 byte values", () => {
		expect(encodeBase64(new Uint8Array(0))).toBe("");
		expect(decodeBase64("")).toEqual(new Uint8Array(0));

		expect(encodeBase64(encodeUtf8("f"))).toBe("Zg==");
		expect(encodeBase64(encodeUtf8("fo"))).toBe("Zm8=");
		expect(encodeBase64(encodeUtf8("foo"))).toBe("Zm9v");
		expect(encodeBase64(encodeUtf8("foobar"))).toBe("Zm9vYmFy");

		const allBytes = new Uint8Array(256);
		for (let i = 0; i < 256; i++) allBytes[i] = i;
		const encoded = encodeBase64(allBytes);
		expect(decodeBase64(encoded)).toEqual(allBytes);
	});

	test("round-trips large binary payload (> 300 KiB) without Buffer", () => {
		const size = 320 * 1024 + 17;
		const buf = new Uint8Array(size);
		for (let i = 0; i < size; i++) buf[i] = (i * 31 + 7) & 0xff;
		const b64 = encodeBase64(buf);
		expect(decodeBase64(b64)).toEqual(buf);
	});

	test("ignores whitespace and rejects invalid base64", () => {
		expect(decodeUtf8(decodeBase64("Zm9v\r\nYmFy "))).toBe("foobar");
		expect(() => decodeBase64("abc")).toThrow(ProtocolError);
		expect(() => decodeBase64("Zm9!")).toThrow(ProtocolError);
	});
});

describe("FramedPortClient", () => {
	test("completes hello handshake", async () => {
		const port = new MockPort("native");
		port.onPostMessage = (raw) => {
			const msg = raw as { t: string; id: string };
			if (msg.t === "hello") {
				queueMicrotask(() => {
					port.emitMessage({
						t: "hello",
						id: msg.id,
						version: "0.1.0",
						db: "/tmp/library.sqlite",
						pid: 4242,
						proto: 2,
					});
				});
			}
		};

		const client = new FramedPortClient(port);
		const reply = await client.hello();
		expect(reply).toEqual({
			t: "hello",
			id: "h1",
			version: "0.1.0",
			db: "/tmp/library.sqlite",
			pid: 4242,
			proto: 2,
		});
		client.close();
		expect(port.listenerCount()).toBe(0);
	});

	test("sends small JSON request and reassembles out-of-order chunked response", async () => {
		const port = new MockPort("zinc-db");
		const fullBody = JSON.stringify({ items: [1, 2, 3], title: "Quiet Paper — 研究" });
		const fullBytes = encodeUtf8(fullBody);
		const c0 = fullBytes.subarray(0, 10);
		const c1 = fullBytes.subarray(10, 25);
		const c2 = fullBytes.subarray(25);

		port.onPostMessage = (raw) => {
			const msg = raw as { t: string; id: string };
			if (msg.t === "req") {
				queueMicrotask(() => {
					port.emitMessage({
						t: "res",
						id: msg.id,
						status: 200,
						headers: { "Content-Type": "application/json" },
						n: 3,
					});
					// Deliver response chunks out of order
					port.emitMessage({ t: "rc", id: msg.id, seq: 2, data: encodeBase64(c2) });
					port.emitMessage({ t: "rc", id: msg.id, seq: 0, data: encodeBase64(c0) });
					port.emitMessage({ t: "rc", id: msg.id, seq: 1, data: encodeBase64(c1) });
				});
			}
		};

		const client = new FramedPortClient(port);
		const res = await client.requestJson<{ items: number[]; title: string }>({
			method: "api",
			http: "POST",
			path: "/api/add/url",
			json: { url: "https://example.org/paper" },
		});

		expect(res.status).toBe(200);
		expect(res.data).toEqual({ items: [1, 2, 3], title: "Quiet Paper — 研究" });

		const sentReq = port.sent[0] as { t: string; body: { kind: string; text: string } };
		expect(sentReq.t).toBe("req");
		expect(sentReq.body.kind).toBe("text");
		expect(JSON.parse(sentReq.body.text)).toEqual({ url: "https://example.org/paper" });
	});

	test("handles empty response (n = 0) immediately", async () => {
		const port = new MockPort();
		port.onPostMessage = (raw) => {
			const msg = raw as { t: string; id: string };
			if (msg.t === "req") {
				queueMicrotask(() => {
					port.emitMessage({
						t: "res",
						id: msg.id,
						status: 204,
						headers: {},
						n: 0,
					});
				});
			}
		};

		const client = new FramedPortClient(port);
		const res = await client.request({ method: "api", http: "HEAD", path: "/api/collections" });
		expect(res.status).toBe(204);
		expect(res.body.byteLength).toBe(0);
	});

	test("chunks uploads > 256 KB as { t: 'up' } frames before { t: 'req' }", async () => {
		const port = new MockPort("native");
		const uploads = new Map<string, Uint8Array[]>();
		let receivedUploadBytes: Uint8Array | null = null;

		port.onPostMessage = (raw) => {
			const msg = raw as Record<string, unknown>;
			if (msg.t === "up") {
				const uid = String(msg.uid);
				const list = uploads.get(uid) ?? [];
				list[Number(msg.seq)] = decodeBase64(String(msg.data));
				uploads.set(uid, list);
			} else if (msg.t === "req") {
				const body = msg.body as { kind: string; uid: string };
				expect(body.kind).toBe("upload");
				const parts = uploads.get(body.uid) ?? [];
				const total = parts.reduce((n, p) => n + p.byteLength, 0);
				const merged = new Uint8Array(total);
				let offset = 0;
				for (const p of parts) {
					merged.set(p, offset);
					offset += p.byteLength;
				}
				receivedUploadBytes = merged;

				const replyBytes = encodeUtf8(JSON.stringify({ ok: true, size: total }));
				queueMicrotask(() => {
					port.emitMessage({
						t: "res",
						id: msg.id,
						status: 201,
						headers: { "Content-Type": "application/json" },
						n: 1,
					});
					port.emitMessage({
						t: "rc",
						id: msg.id,
						seq: 0,
						data: encodeBase64(replyBytes),
					});
				});
			}
		};

		// Payload strictly > 256 KiB (600 KiB -> 3 upload chunks of 256 KiB, 256 KiB, 88 KiB)
		const bigText = "A".repeat(UPLOAD_THRESHOLD_BYTES * 2 + 88 * 1024);
		const client = new FramedPortClient(port);
		const res = await client.requestJson<{ ok: boolean; size: number }>({
			method: "api",
			http: "POST",
			path: "/api/add/url",
			json: { url: "https://example.org", html: bigText },
		});

		expect(res.status).toBe(201);
		expect(res.data.ok).toBe(true);

		const upFrames = port.sent.filter(
			(f) => (f as { t?: string }).t === "up",
		) as Array<{ t: "up"; uid: string; seq: number; last: boolean; data: string }>;
		expect(upFrames.length).toBeGreaterThanOrEqual(3);
		expect(upFrames[0]!.seq).toBe(0);
		expect(upFrames[0]!.last).toBe(false);
		expect(upFrames[upFrames.length - 1]!.last).toBe(true);
		expect((port.sent[port.sent.length - 1] as { t: string }).t).toBe("req");

		const parsedUpload = JSON.parse(decodeUtf8(receivedUploadBytes!)) as {
			url: string;
			html: string;
		};
		expect(parsedUpload.url).toBe("https://example.org");
		expect(parsedUpload.html.length).toBe(bigText.length);
	});

	test("delivers unprompted { t: 'changed' } notifications", async () => {
		const port = new MockPort("zinc-db");
		const client = new FramedPortClient(port);
		const versions: number[] = [];
		const unsub = client.onChanged((v) => versions.push(v));

		port.emitMessage({ t: "changed", dataVersion: 7 });
		port.emitMessage({ t: "changed", dataVersion: 8 });
		unsub();
		port.emitMessage({ t: "changed", dataVersion: 9 });

		expect(versions).toEqual([7, 8]);
	});

	test("rejects timed-out requests with ProtocolError(TIMEOUT)", async () => {
		const port = new MockPort();
		const client = new FramedPortClient(port, { defaultTimeoutMs: 40 });

		await expect(client.hello(30)).rejects.toMatchObject({
			name: "ProtocolError",
			code: "TIMEOUT",
		});

		await expect(
			client.request({ method: "api", http: "GET", path: "/api/collections", timeoutMs: 30 }),
		).rejects.toMatchObject({
			name: "ProtocolError",
			code: "TIMEOUT",
		});
	});

	test("rejects all in-flight promises cleanly on disconnect and surfaces lastError", async () => {
		const port = new MockPort("native");
		let lastError: string | undefined = "Specified native messaging host not found.";
		const disconnectReasons: Array<string | undefined> = [];

		const client = new FramedPortClient(port, {
			getLastError: () => lastError,
		});
		client.onDisconnect((r) => disconnectReasons.push(r));

		const helloPromise = client.hello();
		const reqPromise = client.request({ method: "api", http: "GET", path: "/api/collections" });

		port.emitDisconnect();

		await expect(helloPromise).rejects.toMatchObject({
			code: "DISCONNECTED",
			message: "Specified native messaging host not found.",
		});
		await expect(reqPromise).rejects.toMatchObject({
			code: "DISCONNECTED",
			message: "Specified native messaging host not found.",
		});
		expect(client.isConnected()).toBe(false);
		expect(disconnectReasons).toEqual(["Specified native messaging host not found."]);

		// Further requests fail immediately without touching the closed port
		lastError = undefined;
		await expect(client.hello()).rejects.toMatchObject({ code: "DISCONNECTED" });
	});

	test("rejects malformed protocol frames (invalid chunk count, out-of-bounds seq, corrupt base64, invalid JSON)", async () => {
		const port = new MockPort("native");
		const client = new FramedPortClient(port);

		// 1. Negative chunk count n
		port.onPostMessage = (raw) => {
			const msg = raw as { t: string; id: string };
			if (msg.t === "req") {
				queueMicrotask(() => {
					port.emitMessage({ t: "res", id: msg.id, status: 200, headers: {}, n: -1 });
				});
			}
		};
		await expect(client.request({ method: "api", path: "/a" })).rejects.toMatchObject({
			name: "ProtocolError",
			code: "PROTOCOL",
		});

		// 2. Out-of-bounds chunk seq
		port.onPostMessage = (raw) => {
			const msg = raw as { t: string; id: string };
			if (msg.t === "req") {
				queueMicrotask(() => {
					port.emitMessage({ t: "res", id: msg.id, status: 200, headers: {}, n: 1 });
					port.emitMessage({ t: "rc", id: msg.id, seq: 5, data: encodeBase64(encodeUtf8("x")) });
				});
			}
		};
		await expect(client.request({ method: "api", path: "/b" })).rejects.toMatchObject({
			name: "ProtocolError",
			code: "PROTOCOL",
		});

		// 3. Corrupt base64 in rc chunk
		port.onPostMessage = (raw) => {
			const msg = raw as { t: string; id: string };
			if (msg.t === "req") {
				queueMicrotask(() => {
					port.emitMessage({ t: "res", id: msg.id, status: 200, headers: {}, n: 1 });
					port.emitMessage({ t: "rc", id: msg.id, seq: 0, data: "not!valid!b64" });
				});
			}
		};
		await expect(client.request({ method: "api", path: "/c" })).rejects.toMatchObject({
			name: "ProtocolError",
			code: "PROTOCOL",
		});

		// 4. Invalid JSON in requestJson
		port.onPostMessage = (raw) => {
			const msg = raw as { t: string; id: string };
			if (msg.t === "req") {
				queueMicrotask(() => {
					port.emitMessage({ t: "res", id: msg.id, status: 200, headers: {}, n: 1 });
					port.emitMessage({
						t: "rc",
						id: msg.id,
						seq: 0,
						data: encodeBase64(encodeUtf8("{not json")),
					});
				});
			}
		};
		await expect(client.requestJson({ method: "api", path: "/d" })).rejects.toMatchObject({
			name: "ProtocolError",
			code: "INVALID_RESPONSE",
		});

		client.close();
	});

	test("supports binary Uint8Array uploads (small b64 and chunked > threshold)", async () => {
		const port = new MockPort("native");
		const client = new FramedPortClient(port, {
			uploadThresholdBytes: 16,
			uploadChunkBytes: 8,
		});

		port.onPostMessage = (raw) => {
			const msg = raw as { t: string; id?: string };
			if (msg.t === "req" && msg.id) {
				queueMicrotask(() => {
					port.emitMessage({ t: "res", id: msg.id, status: 204, headers: {}, n: 0 });
				});
			}
		};

		// Small binary -> inline { kind: "b64" }
		const smallRes = await client.requestJson({
			method: "api",
			http: "POST",
			path: "/small",
			body: new Uint8Array([1, 2, 3, 4]),
		});
		expect(smallRes.data).toBeNull();
		expect((port.sent[0] as { body: { kind: string } }).body.kind).toBe("b64");

		// Large binary (> 16 bytes) -> 3 upload chunks (8, 8, 4) + req { kind: "upload" }
		port.sent.length = 0;
		await client.request({
			method: "api",
			http: "POST",
			path: "/large",
			body: new Uint8Array(20).fill(0xab),
		});
		const ups = port.sent.filter((f) => (f as { t?: string }).t === "up");
		expect(ups).toHaveLength(3);
		expect((port.sent[port.sent.length - 1] as { body: { kind: string } }).body.kind).toBe(
			"upload",
		);
		client.close();
	});
});

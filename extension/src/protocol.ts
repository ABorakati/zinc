// SPDX-License-Identifier: MIT OR Apache-2.0

import type {
	HelloReplyFrame,
	PortLike,
	ProtocolResponse,
	RequestFrame,
	WireBody,
} from "./types.ts";

/** Payloads larger than 256 KiB are uploaded via chunked `{ t: "up" }` frames. */
export const UPLOAD_THRESHOLD_BYTES = 256 * 1024;
/** Default raw byte size per `{ t: "up" }` chunk (stays well below native-messaging frame limits). */
export const UPLOAD_CHUNK_BYTES = 256 * 1024;
export const DEFAULT_TIMEOUT_MS = 30_000;

const BASE64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_DECODE = new Int16Array(128).fill(-1);
for (let i = 0; i < BASE64_ALPHABET.length; i++) {
	BASE64_DECODE[BASE64_ALPHABET.charCodeAt(i)] = i;
}

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

/** Encode a UTF-8 string into bytes (no Node Buffer required). */
export function encodeUtf8(text: string): Uint8Array {
	return textEncoder.encode(text);
}

/** Decode UTF-8 bytes into a string (no Node Buffer required). */
export function decodeUtf8(bytes: Uint8Array): string {
	return textDecoder.decode(bytes);
}

/** Pure-TypeScript RFC 4648 Base64 encoder safe for large payloads in service workers. */
export function encodeBase64(bytes: Uint8Array): string {
	const len = bytes.length;
	if (len === 0) return "";
	const chunks: string[] = [];
	const blockBytes = 3 * 8192; // multiple of 3 for clean concatenation without intermediate padding
	for (let offset = 0; offset < len; offset += blockBytes) {
		const end = Math.min(offset + blockBytes, len);
		let out = "";
		let i = offset;
		for (; i + 2 < end; i += 3) {
			const triple = (bytes[i]! << 16) | (bytes[i + 1]! << 8) | bytes[i + 2]!;
			out +=
				BASE64_ALPHABET[(triple >>> 18) & 0x3f]! +
				BASE64_ALPHABET[(triple >>> 12) & 0x3f]! +
				BASE64_ALPHABET[(triple >>> 6) & 0x3f]! +
				BASE64_ALPHABET[triple & 0x3f]!;
		}
		const rem = end - i;
		if (rem === 1) {
			const b0 = bytes[i]!;
			out += BASE64_ALPHABET[b0 >>> 2]! + BASE64_ALPHABET[(b0 & 0x03) << 4]! + "==";
		} else if (rem === 2) {
			const b0 = bytes[i]!;
			const b1 = bytes[i + 1]!;
			out +=
				BASE64_ALPHABET[b0 >>> 2]! +
				BASE64_ALPHABET[((b0 & 0x03) << 4) | (b1 >>> 4)]! +
				BASE64_ALPHABET[(b1 & 0x0f) << 2]! +
				"=";
		}
		chunks.push(out);
	}
	return chunks.length === 1 ? chunks[0]! : chunks.join("");
}

/** Pure-TypeScript RFC 4648 Base64 decoder (ignores ASCII whitespace, rejects malformed input). */
export function decodeBase64(input: string): Uint8Array {
	const cleaned = input.replace(/[\r\n\t ]+/g, "");
	const len = cleaned.length;
	if (len === 0) return new Uint8Array(0);
	if (len % 4 !== 0) {
		throw new ProtocolError("PROTOCOL", "Invalid base64 payload length");
	}
	let padding = 0;
	if (cleaned.charCodeAt(len - 1) === 61 /* '=' */) padding++;
	if (cleaned.charCodeAt(len - 2) === 61 /* '=' */) padding++;

	const outLen = (len / 4) * 3 - padding;
	const out = new Uint8Array(outLen);
	let outIdx = 0;

	for (let i = 0; i < len; i += 4) {
		const c0 = cleaned.charCodeAt(i);
		const c1 = cleaned.charCodeAt(i + 1);
		const c2 = cleaned.charCodeAt(i + 2);
		const c3 = cleaned.charCodeAt(i + 3);

		const isLast = i + 4 === len;
		const v0 = c0 < 128 ? BASE64_DECODE[c0]! : -1;
		const v1 = c1 < 128 ? BASE64_DECODE[c1]! : -1;
		const v2 = isLast && c2 === 61 && padding === 2 ? 0 : c2 < 128 ? BASE64_DECODE[c2]! : -1;
		const v3 = isLast && c3 === 61 && padding >= 1 ? 0 : c3 < 128 ? BASE64_DECODE[c3]! : -1;

		if (v0 < 0 || v1 < 0 || v2 < 0 || v3 < 0) {
			throw new ProtocolError("PROTOCOL", "Invalid base64 character in payload");
		}
		if (!isLast && (c2 === 61 || c3 === 61)) {
			throw new ProtocolError("PROTOCOL", "Unexpected base64 padding before end of payload");
		}

		const triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
		if (outIdx < outLen) out[outIdx++] = (triple >>> 16) & 0xff;
		if (outIdx < outLen) out[outIdx++] = (triple >>> 8) & 0xff;
		if (outIdx < outLen) out[outIdx++] = triple & 0xff;
	}
	return out;
}

export type ProtocolErrorCode = "TIMEOUT" | "DISCONNECTED" | "PROTOCOL" | "INVALID_RESPONSE";

export class ProtocolError extends Error {
	readonly code: ProtocolErrorCode;

	constructor(code: ProtocolErrorCode, message: string) {
		super(message);
		this.name = "ProtocolError";
		this.code = code;
	}
}

export interface FramedPortClientOptions {
	defaultTimeoutMs?: number;
	uploadThresholdBytes?: number;
	uploadChunkBytes?: number;
	getLastError?: () => string | undefined;
}

export interface FramedRequestOptions {
	method: string;
	http?: string;
	path?: string;
	query?: string;
	headers?: Record<string, string>;
	/** Raw string, binary Uint8Array, or explicit WireBody. Strings/Uint8Arrays > 256 KB are auto-chunked. */
	body?: string | Uint8Array | WireBody;
	/** Convenience JSON body; serializes to UTF-8 JSON and sets Content-Type if omitted. */
	json?: unknown;
	timeoutMs?: number;
}

interface PendingHello {
	resolve: (reply: HelloReplyFrame) => void;
	reject: (err: Error) => void;
	timer: ReturnType<typeof setTimeout>;
}

interface PendingRequest {
	resolve: (res: ProtocolResponse) => void;
	reject: (err: Error) => void;
	timer: ReturnType<typeof setTimeout>;
	header?: {
		status: number;
		headers: Record<string, string>;
		n: number;
	};
	chunks?: Array<Uint8Array | undefined>;
	receivedChunks: number;
}

function isWireBody(value: unknown): value is WireBody {
	if (!value || typeof value !== "object") return false;
	const kind = (value as { kind?: unknown }).kind;
	return kind === "text" || kind === "b64" || kind === "upload" || kind === "form";
}

function concatBytes(parts: Uint8Array[]): Uint8Array {
	if (parts.length === 0) return new Uint8Array(0);
	if (parts.length === 1) return parts[0]!;
	let total = 0;
	for (const p of parts) total += p.byteLength;
	const merged = new Uint8Array(total);
	let offset = 0;
	for (const p of parts) {
		merged.set(p, offset);
		offset += p.byteLength;
	}
	return merged;
}

/**
 * Clean-room framed port client implementing the Zinc native-messaging & browser-library
 * frame protocol (`CONTRACT.md`, `zn-connector-host/src/frames.rs`, `db-worker.js`).
 */
export class FramedPortClient {
	private readonly port: PortLike;
	private readonly defaultTimeoutMs: number;
	private readonly uploadThresholdBytes: number;
	private readonly uploadChunkBytes: number;
	private readonly getLastError: () => string | undefined;

	private connected = true;
	private nextId = 1;
	private nextUploadId = 1;

	private readonly pendingHello = new Map<string, PendingHello>();
	private readonly pendingRequests = new Map<string, PendingRequest>();
	private readonly changedListeners = new Set<(dataVersion: number) => void>();
	private readonly disconnectListeners = new Set<(reason?: string) => void>();

	private readonly onMessageBound: (message: unknown) => void;
	private readonly onDisconnectBound: () => void;

	constructor(port: PortLike, options: FramedPortClientOptions = {}) {
		this.port = port;
		this.defaultTimeoutMs = options.defaultTimeoutMs ?? DEFAULT_TIMEOUT_MS;
		this.uploadThresholdBytes = options.uploadThresholdBytes ?? UPLOAD_THRESHOLD_BYTES;
		this.uploadChunkBytes = options.uploadChunkBytes ?? UPLOAD_CHUNK_BYTES;
		this.getLastError =
			options.getLastError ?? (() => globalThis.chrome?.runtime?.lastError?.message);

		this.onMessageBound = (message: unknown) => this.handleMessage(message);
		this.onDisconnectBound = () => this.handleDisconnect();

		this.port.onMessage.addListener(this.onMessageBound);
		this.port.onDisconnect.addListener(this.onDisconnectBound);
	}

	isConnected(): boolean {
		return this.connected;
	}

	onChanged(listener: (dataVersion: number) => void): () => void {
		this.changedListeners.add(listener);
		return () => {
			this.changedListeners.delete(listener);
		};
	}

	onDisconnect(listener: (reason?: string) => void): () => void {
		this.disconnectListeners.add(listener);
		return () => {
			this.disconnectListeners.delete(listener);
		};
	}

	hello(timeoutMs = this.defaultTimeoutMs): Promise<HelloReplyFrame> {
		if (!this.connected) {
			return Promise.reject(new ProtocolError("DISCONNECTED", "Port is disconnected"));
		}
		const id = `h${this.nextId++}`;
		return new Promise<HelloReplyFrame>((resolve, reject) => {
			const timer = setTimeout(() => {
				this.pendingHello.delete(id);
				reject(new ProtocolError("TIMEOUT", `Handshake timed out after ${timeoutMs}ms`));
			}, timeoutMs);

			this.pendingHello.set(id, { resolve, reject, timer });

			try {
				this.port.postMessage({ t: "hello", id });
			} catch (err) {
				clearTimeout(timer);
				this.pendingHello.delete(id);
				this.handleDisconnect(err instanceof Error ? err.message : String(err));
				reject(
					new ProtocolError(
						"DISCONNECTED",
						err instanceof Error ? err.message : String(err),
					),
				);
			}
		});
	}

	request(opts: FramedRequestOptions): Promise<ProtocolResponse> {
		if (!this.connected) {
			return Promise.reject(new ProtocolError("DISCONNECTED", "Port is disconnected"));
		}

		const id = `r${this.nextId++}`;
		const timeoutMs = opts.timeoutMs ?? this.defaultTimeoutMs;
		const headers: Record<string, string> = { ...(opts.headers ?? {}) };

		let wireBody: WireBody | undefined;
		let uploadUid: string | undefined;

		try {
			if (opts.json !== undefined) {
				const hasContentType = Object.keys(headers).some(
					(k) => k.toLowerCase() === "content-type",
				);
				if (!hasContentType) {
					headers["Content-Type"] = "application/json";
				}
				const serialized = JSON.stringify(opts.json);
				const bytes = encodeUtf8(serialized);
				if (bytes.byteLength > this.uploadThresholdBytes) {
					uploadUid = this.sendChunkedUpload(bytes);
					wireBody = { kind: "upload", uid: uploadUid };
				} else {
					wireBody = { kind: "text", text: serialized };
				}
			} else if (opts.body !== undefined) {
				if (typeof opts.body === "string") {
					const bytes = encodeUtf8(opts.body);
					if (bytes.byteLength > this.uploadThresholdBytes) {
						uploadUid = this.sendChunkedUpload(bytes);
						wireBody = { kind: "upload", uid: uploadUid };
					} else {
						wireBody = { kind: "text", text: opts.body };
					}
				} else if (opts.body instanceof Uint8Array) {
					if (opts.body.byteLength > this.uploadThresholdBytes) {
						uploadUid = this.sendChunkedUpload(opts.body);
						wireBody = { kind: "upload", uid: uploadUid };
					} else {
						wireBody = { kind: "b64", data: encodeBase64(opts.body) };
					}
				} else if (isWireBody(opts.body)) {
					wireBody = opts.body;
				}
			}
		} catch (err) {
			if (uploadUid && this.connected) {
				try {
					this.port.postMessage({ t: "drop", uid: uploadUid });
				} catch {
					// ignore best-effort drop errors
				}
			}
			const message = err instanceof Error ? err.message : String(err);
			this.handleDisconnect(message);
			return Promise.reject(new ProtocolError("DISCONNECTED", message));
		}

		const frame: RequestFrame = {
			t: "req",
			id,
			method: opts.method,
			headers,
		};
		if (opts.http !== undefined) frame.http = opts.http;
		if (opts.path !== undefined) frame.path = opts.path;
		if (opts.query !== undefined) frame.query = opts.query;
		if (wireBody !== undefined) frame.body = wireBody;

		return new Promise<ProtocolResponse>((resolve, reject) => {
			const timer = setTimeout(() => {
				this.pendingRequests.delete(id);
				reject(
					new ProtocolError(
						"TIMEOUT",
						`Request ${opts.method}${opts.path ? ` ${opts.path}` : ""} timed out after ${timeoutMs}ms`,
					),
				);
			}, timeoutMs);

			this.pendingRequests.set(id, {
				resolve,
				reject,
				timer,
				receivedChunks: 0,
			});

			try {
				this.port.postMessage(frame);
			} catch (err) {
				clearTimeout(timer);
				this.pendingRequests.delete(id);
				const message = err instanceof Error ? err.message : String(err);
				this.handleDisconnect(message);
				reject(new ProtocolError("DISCONNECTED", message));
			}
		});
	}

	async requestJson<T = unknown>(
		opts: FramedRequestOptions,
	): Promise<{ status: number; headers: Record<string, string>; data: T }> {
		const res = await this.request(opts);
		if (res.body.byteLength === 0) {
			return { status: res.status, headers: res.headers, data: null as T };
		}
		const text = decodeUtf8(res.body);
		try {
			return { status: res.status, headers: res.headers, data: JSON.parse(text) as T };
		} catch (err) {
			throw new ProtocolError(
				"INVALID_RESPONSE",
				`Invalid JSON response (status ${res.status}): ${err instanceof Error ? err.message : String(err)}`,
			);
		}
	}

	close(): void {
		if (!this.connected) return;
		this.handleDisconnect("Client closed");
		try {
			this.port.disconnect();
		} catch {
			// already disconnected
		}
	}

	private sendChunkedUpload(bytes: Uint8Array): string {
		const uid = `u${this.nextUploadId++}`;
		const chunkSize = Math.max(1, this.uploadChunkBytes);
		const totalChunks = Math.max(1, Math.ceil(bytes.byteLength / chunkSize));

		for (let seq = 0; seq < totalChunks; seq++) {
			const start = seq * chunkSize;
			const end = Math.min(start + chunkSize, bytes.byteLength);
			const slice = bytes.subarray(start, end);
			this.port.postMessage({
				t: "up",
				uid,
				seq,
				last: seq === totalChunks - 1,
				data: encodeBase64(slice),
			});
		}
		return uid;
	}

	private handleMessage(raw: unknown): void {
		if (!raw || typeof raw !== "object") return;
		const msg = raw as Record<string, unknown>;
		const t = msg.t;

		if (t === "changed") {
			const dataVersion = Number(msg.dataVersion ?? 0);
			for (const listener of this.changedListeners) {
				try {
					listener(dataVersion);
				} catch {
					// isolate listener errors
				}
			}
			return;
		}

		if (t === "hello") {
			const id = String(msg.id ?? "");
			const pending = this.pendingHello.get(id);
			if (!pending) return;
			this.pendingHello.delete(id);
			clearTimeout(pending.timer);
			pending.resolve({
				t: "hello",
				id: (msg.id as string | number) ?? id,
				version: String(msg.version ?? ""),
				db: typeof msg.db === "string" || msg.db === null ? msg.db : undefined,
				pid: Number(msg.pid ?? 0),
				proto: Number(msg.proto ?? 0),
			});
			return;
		}

		if (t === "res") {
			const id = String(msg.id ?? "");
			const pending = this.pendingRequests.get(id);
			if (!pending) return;

			const status = Number(msg.status ?? 0);
			const n = Number(msg.n ?? 0);
			const rawHeaders =
				msg.headers && typeof msg.headers === "object"
					? (msg.headers as Record<string, unknown>)
					: {};
			const headers: Record<string, string> = {};
			for (const [k, v] of Object.entries(rawHeaders)) {
				if (v !== undefined && v !== null) headers[k] = String(v);
			}

			if (!Number.isInteger(n) || n < 0) {
				this.failRequest(
					id,
					new ProtocolError("PROTOCOL", `Invalid response chunk count: ${String(msg.n)}`),
				);
				return;
			}

			if (n === 0) {
				this.pendingRequests.delete(id);
				clearTimeout(pending.timer);
				pending.resolve({ status, headers, body: new Uint8Array(0) });
				return;
			}

			pending.header = { status, headers, n };
			pending.chunks = new Array<Uint8Array | undefined>(n);
			pending.receivedChunks = 0;
			return;
		}

		if (t === "rc") {
			const id = String(msg.id ?? "");
			const pending = this.pendingRequests.get(id);
			if (!pending || !pending.header || !pending.chunks) return;

			const seq = Number(msg.seq);
			if (!Number.isInteger(seq) || seq < 0 || seq >= pending.header.n) {
				this.failRequest(
					id,
					new ProtocolError("PROTOCOL", `Response chunk seq ${String(msg.seq)} out of bounds`),
				);
				return;
			}

			let decoded: Uint8Array;
			try {
				decoded = decodeBase64(String(msg.data ?? ""));
			} catch (err) {
				this.failRequest(
					id,
					err instanceof ProtocolError
						? err
						: new ProtocolError("PROTOCOL", "Failed to decode response chunk"),
				);
				return;
			}

			if (pending.chunks[seq] === undefined) {
				pending.receivedChunks++;
			}
			pending.chunks[seq] = decoded;

			if (pending.receivedChunks === pending.header.n) {
				const { status, headers } = pending.header;
				const parts = pending.chunks as Uint8Array[];
				this.pendingRequests.delete(id);
				clearTimeout(pending.timer);
				pending.resolve({ status, headers, body: concatBytes(parts) });
			}
		}
	}

	private failRequest(id: string, err: Error): void {
		const pending = this.pendingRequests.get(id);
		if (!pending) return;
		this.pendingRequests.delete(id);
		clearTimeout(pending.timer);
		pending.reject(err);
	}

	private handleDisconnect(explicitReason?: string): void {
		if (!this.connected) return;
		this.connected = false;

		const reason = explicitReason || this.getLastError() || "Port disconnected";

		try {
			this.port.onMessage.removeListener(this.onMessageBound);
			this.port.onDisconnect.removeListener(this.onDisconnectBound);
		} catch {
			// ignore teardown errors
		}

		const err = new ProtocolError("DISCONNECTED", reason);

		for (const [, pending] of this.pendingHello) {
			clearTimeout(pending.timer);
			pending.reject(err);
		}
		this.pendingHello.clear();

		for (const [, pending] of this.pendingRequests) {
			clearTimeout(pending.timer);
			pending.reject(err);
		}
		this.pendingRequests.clear();

		for (const listener of this.disconnectListeners) {
			try {
				listener(reason);
			} catch {
				// isolate listener errors
			}
		}
	}
}

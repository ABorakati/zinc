// Zotero Web API v3 client: at most `concurrency` requests in flight, and every request waits while the
// server asked for a pause (Backoff header on any response, Retry-After on 429/503).

export class WebApiError extends Error {
	constructor(
		readonly status: number,
		message: string,
	) {
		super(message);
		this.name = "WebApiError";
	}
}

/** 412: the library changed since the version we sent. Pull, then try again. */
export class PreconditionFailed extends WebApiError {
	constructor() {
		super(412, "the library changed on zotero.org");
		this.name = "PreconditionFailed";
	}
}

export const DEFAULT_API = "https://api.zotero.org";

/** Base URL: ZN_ZOTERO_API (tests point it at a local mock server), else zotero.org. */
export function apiBase(): string {
	// (a browser worker may have no `process`: then the default)
	const env = typeof process !== "undefined" ? process.env?.ZN_ZOTERO_API : undefined;
	return (env || DEFAULT_API).replace(/\/+$/, "");
}

export interface ClientOptions {
	/** Base URL; a function so the environment is read when a request is made. */
	base?: () => string;
	getKey: () => Promise<string | null>;
	concurrency?: number;
	fetch?: typeof fetch;
	/** Pauses are awaited through these; tests inject a fake clock instead of really waiting. */
	sleep?: (ms: number) => Promise<void>;
	now?: () => number;
}

export interface RequestInitEx {
	query?: Record<string, string | number | undefined>;
	headers?: Record<string, string>;
	body?: BodyInit;
	redirect?: "manual" | "follow";
	/** Use this key instead of the stored one (validating a key before it is saved). */
	key?: string;
}

const MAX_ATTEMPTS = 5;
const MAX_HOPS = 5;
const REDIRECT_STATUS = new Set([301, 302, 303, 307, 308]);

/** Names and literals that point at this machine or a private network (a browser worker cannot load core's netguard, so a small local check). */
function isPrivateHostName(raw: string): boolean {
	const h = raw
		.trim()
		.toLowerCase()
		.replace(/^\[|\]$/g, "")
		.replace(/\.+$/, "");
	if (!h) return true;
	if (h === "localhost" || /\.(localhost|local|internal|lan)$/.test(h) || h.endsWith(".home.arpa")) return true;
	if (h.includes(":")) {
		const v4 = /(\d+\.\d+\.\d+\.\d+)$/.exec(h);
		if (v4) return isPrivateHostName(v4[1]!);
		return h === "::" || h === "::1" || /^f[cd]/.test(h) || /^fe[89ab]/.test(h);
	}
	if (/^[\d.]+$/.test(h) || /^0x/.test(h)) {
		const p = h.split(".").map(Number);
		if (p.length !== 4 || p.some((n) => !(n >= 0 && n <= 255))) return true; // odd numeric spellings cannot be told from a private address
		const [a, b] = p as [number, number];
		return (
			a === 0 || a === 10 || a === 127 || (a === 169 && b === 254) || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) || (a === 100 && b >= 64 && b <= 127) || a >= 224
		);
	}
	return false;
}

function dropCrossOrigin(headers: Record<string, string>): Record<string, string> {
	const out: Record<string, string> = {};
	for (const [k, v] of Object.entries(headers)) if (!/^(zotero-api-key|authorization|cookie|proxy-authorization)$/i.test(k)) out[k] = v;
	return out;
}

function retryAfterMs(res: Response, now: number): number {
	const v = res.headers.get("retry-after");
	if (v) {
		if (/^\d+$/.test(v.trim())) return Number(v) * 1000;
		const t = Date.parse(v);
		if (!Number.isNaN(t)) return Math.max(0, t - now);
	}
	return 10_000;
}

export class ZoteroWebClient {
	/** Epoch ms until which all requests wait. */
	pausedUntil = 0;
	private active = 0;
	private waiters: (() => void)[] = [];
	private readonly limit: number;
	private readonly doFetch: (input: string | URL | Request, init?: RequestInit) => Promise<Response>;
	private readonly sleep: (ms: number) => Promise<void>;
	readonly now: () => number;

	constructor(private readonly opts: ClientOptions) {
		this.limit = opts.concurrency ?? 4;
		// (an arrow, not `fetch` itself: a browser's fetch throws "Illegal invocation" when called as a method of this object)
		this.doFetch = opts.fetch ?? ((input, init) => fetch(input, init));
		this.sleep = opts.sleep ?? ((ms) => new Promise((r) => setTimeout(r, ms)));
		this.now = opts.now ?? Date.now;
	}

	get base(): string {
		return (this.opts.base ?? apiBase)();
	}

	private async acquire(): Promise<void> {
		if (this.active < this.limit) {
			this.active++;
			return;
		}
		await new Promise<void>((r) => this.waiters.push(r));
	}

	private release(): void {
		const next = this.waiters.shift();
		if (next)
			next(); // the slot passes straight to the next waiter
		else this.active--;
	}

	private async gate(): Promise<void> {
		for (;;) {
			const wait = this.pausedUntil - this.now();
			if (wait <= 0) return;
			await this.sleep(wait);
		}
	}

	private pause(ms: number): void {
		this.pausedUntil = Math.max(this.pausedUntil, this.now() + ms);
	}

	/**
	 * A request to a host that is not zotero.org's API (the file host a download redirects to, the upload URL the API hands out).
	 * It goes through the same injected fetch but never carries the API key or the API headers.
	 */
	async external(url: string | URL, init: RequestInit = {}): Promise<Response> {
		let cur = new URL(url);
		let method = init.method ?? "GET";
		let body = init.body;
		const apiOrigin = new URL(this.base).origin;
		for (let hop = 0; ; hop++) {
			// the configured API origin (a local mock in tests) is trusted; any other host must be https and public
			if (cur.origin !== apiOrigin && (cur.protocol !== "https:" || isPrivateHostName(cur.hostname)))
				throw new Error(`refusing to fetch ${cur.protocol}//${cur.hostname}: only public https hosts are allowed`);
			const res = await this.doFetch(cur, { ...init, method, body, redirect: init.redirect === "follow" ? "follow" : "manual" });
			const loc = res.headers.get("location");
			if (init.redirect === "manual" || init.redirect === "follow" || !loc || !REDIRECT_STATUS.has(res.status)) return res;
			await res.body?.cancel();
			if (hop >= MAX_HOPS) throw new Error("too many redirects");
			if (res.status === 303 || ((res.status === 301 || res.status === 302) && method === "POST")) {
				method = "GET";
				body = undefined;
			}
			cur = new URL(loc, cur);
		}
	}

	async request(method: string, path: string, init: RequestInitEx = {}): Promise<Response> {
		const key = init.key ?? (await this.opts.getKey());
		if (!key) throw new WebApiError(401, "no zotero.org API key is set");
		const url = new URL(this.base + path);
		for (const [k, v] of Object.entries(init.query ?? {})) if (v !== undefined) url.searchParams.set(k, String(v));
		const headers: Record<string, string> = { "Zotero-API-Key": key, "Zotero-API-Version": "3", ...init.headers };
		let res!: Response;
		const own = init.redirect === undefined; // follow redirects here, so the API key never leaves the API's origin
		for (let attempt = 0; attempt < MAX_ATTEMPTS; attempt++) {
			await this.acquire();
			try {
				await this.gate();
				res = await this.send(url, method, headers, init.body, init.redirect ?? "manual", own);
			} finally {
				this.release();
			}
			const backoff = Number(res.headers.get("backoff"));
			if (backoff > 0) this.pause(backoff * 1000);
			if (res.status !== 429 && res.status !== 503) return res;
			this.pause(retryAfterMs(res, this.now()));
			if (attempt < MAX_ATTEMPTS - 1) await res.body?.cancel(); // the final answer keeps its body for the caller
		}
		return res;
	}

	private async send(
		start: URL,
		method: string,
		headers: Record<string, string>,
		body: BodyInit | undefined,
		redirect: "manual" | "follow",
		follow: boolean,
	): Promise<Response> {
		let url = start;
		let hdrs = headers;
		for (let hop = 0; ; hop++) {
			const res = await this.doFetch(url, { method, headers: hdrs, body, redirect });
			const loc = res.headers.get("location");
			if (!follow || !loc || !REDIRECT_STATUS.has(res.status)) return res;
			await res.body?.cancel();
			if (hop >= MAX_HOPS) throw new Error("too many redirects");
			const next = new URL(loc, url);
			if (next.origin !== url.origin) hdrs = dropCrossOrigin(hdrs);
			if (res.status === 303 || ((res.status === 301 || res.status === 302) && method === "POST")) {
				method = "GET";
				body = undefined;
			}
			url = next;
		}
	}
}

export function libraryVersion(res: Response): number | undefined {
	const v = res.headers.get("last-modified-version");
	return v === null || v === "" ? undefined : Number(v);
}

/** Error for a failed response; never echoes request headers (the API key). */
export async function failure(res: Response): Promise<WebApiError> {
	if (res.status === 412) return new PreconditionFailed();
	let text = "";
	try {
		text = (await res.text()).slice(0, 200);
	} catch {
		// no body
	}
	if (res.status === 401) return new WebApiError(401, "the API key was rejected");
	if (res.status === 403) return new WebApiError(403, "the API key does not allow this");
	return new WebApiError(res.status, text ? `zotero.org answered ${res.status}: ${text}` : `zotero.org answered ${res.status}`);
}

// SPDX-License-Identifier: MIT OR Apache-2.0

import { FramedPortClient, ProtocolError, decodeUtf8 } from "./protocol.ts";
import type {
	CapturedPage,
	CollectionSummary,
	ExtensionSettings,
	PortLike,
	SaveResult,
	TransportMode,
} from "./types.ts";

export const DEFAULT_DESKTOP_HEALTH_TIMEOUT_MS = 800;
export const DEFAULT_HELLO_TIMEOUT_MS = 3_000;
export const DEFAULT_PORT_REQUEST_TIMEOUT_MS = 30_000;

export interface TransportDeps {
	fetch?: typeof fetch;
	connectNative?: (hostName: string) => PortLike;
	connectBrowserDb?: () => PortLike;
	ensureBrowserDb?: () => Promise<void>;
	desktopHealthTimeoutMs?: number;
	helloTimeoutMs?: number;
	portRequestTimeoutMs?: number;
}

export interface ProbeResult {
	mode: TransportMode;
	desktopVersion?: string;
	error?: string;
}

export interface CollectionsResult {
	mode: TransportMode;
	desktopVersion?: string;
	collections: CollectionSummary[];
	error?: string;
}

export interface SaveOptions {
	collectionKey?: string;
	tags?: string[];
	includePdf?: boolean;
}

interface HttpCallResult {
	status: number;
	data: unknown;
}

interface ActiveBackend {
	mode: Exclude<TransportMode, "offline">;
	desktopVersion?: string;
	callApi: (method: string, path: string, body?: unknown) => Promise<HttpCallResult>;
	callMethod?: (
		method: string,
		http: string,
		body?: unknown,
	) => Promise<HttpCallResult>;
}

function normalizeTags(tags?: string[]): string[] {
	if (!Array.isArray(tags)) return [];
	const seen = new Set<string>();
	const out: string[] = [];
	for (const raw of tags) {
		const trimmed = String(raw ?? "").trim();
		if (trimmed && !seen.has(trimmed)) {
			seen.add(trimmed);
			out.push(trimmed);
		}
	}
	return out;
}

function normalizeCollections(raw: unknown): CollectionSummary[] {
	const list = Array.isArray(raw)
		? raw
		: raw && typeof raw === "object" && Array.isArray((raw as { collections?: unknown }).collections)
			? ((raw as { collections: unknown[] }).collections)
			: [];

	const out: CollectionSummary[] = [];
	for (const entry of list) {
		if (!entry || typeof entry !== "object") continue;
		const obj = entry as Record<string, unknown>;
		const key = typeof obj.key === "string" ? obj.key : "";
		const name = typeof obj.name === "string" ? obj.name : "";
		if (!key) continue;
		out.push({
			key,
			name: name || key,
			parentKey:
				typeof obj.parentKey === "string"
					? obj.parentKey
					: typeof obj.parent_key === "string"
						? obj.parent_key
						: null,
			itemCount:
				typeof obj.itemCount === "number"
					? obj.itemCount
					: typeof obj.item_count === "number"
						? obj.item_count
						: undefined,
			libraryId:
				typeof obj.libraryId === "number"
					? obj.libraryId
					: typeof obj.library_id === "number"
						? obj.library_id
						: undefined,
		});
	}
	return out;
}

function extractErrorMessage(data: unknown, fallback: string): string {
	if (data && typeof data === "object") {
		const obj = data as Record<string, unknown>;
		if (typeof obj.error === "string" && obj.error.trim()) return obj.error.trim();
		if (typeof obj.message === "string" && obj.message.trim()) return obj.message.trim();
	}
	if (typeof data === "string" && data.trim()) return data.trim();
	return fallback;
}

function extractItemFields(rawItem: unknown): { key?: string; title?: string } {
	if (!rawItem || typeof rawItem !== "object") return {};
	const item = rawItem as Record<string, unknown>;
	const data =
		item.data && typeof item.data === "object"
			? (item.data as Record<string, unknown>)
			: undefined;

	const key =
		(typeof data?.key === "string" && data.key) ||
		(typeof item.key === "string" && item.key) ||
		undefined;
	const title =
		(typeof data?.title === "string" && data.title) ||
		(typeof item.title === "string" && item.title) ||
		undefined;
	return { key, title };
}

function parseAddUrlResponse(
	data: unknown,
	fallbackTitle: string,
	mode: TransportMode,
): SaveResult {
	if (!data || typeof data !== "object") {
		return { ok: false, error: "Unexpected response from Zinc", mode };
	}
	const obj = data as Record<string, unknown>;
	const fromItem = extractItemFields(obj.item);
	const key =
		fromItem.key ||
		(typeof obj.key === "string" && obj.key) ||
		(typeof obj.existingKey === "string" && obj.existingKey) ||
		"";
	const duplicate = Boolean(obj.duplicate || (!obj.item && obj.existingKey));
	const title =
		fromItem.title ||
		(typeof obj.title === "string" && obj.title) ||
		fallbackTitle;
	const pdfUrl = typeof obj.pdfUrl === "string" ? obj.pdfUrl : undefined;

	if (!key) {
		return {
			ok: false,
			error: extractErrorMessage(data, "Zinc did not return a saved item key"),
			mode,
		};
	}

	return {
		ok: true,
		key,
		title,
		duplicate: duplicate || undefined,
		mode,
		...(pdfUrl ? { pdfUrl } : {}),
	};
}

function parseAddIdentifierResponse(
	data: unknown,
	identifier: string,
	mode: TransportMode,
): SaveResult {
	if (!data || typeof data !== "object") {
		return { ok: false, error: "Unexpected response from Zinc", mode };
	}
	const obj = data as Record<string, unknown>;

	if (Array.isArray(obj.added) && obj.added.length > 0) {
		const first = extractItemFields(obj.added[0]);
		if (first.key) {
			return {
				ok: true,
				key: first.key,
				title: first.title || identifier,
				mode,
			};
		}
	}

	if (Array.isArray(obj.existing) && obj.existing.length > 0) {
		const first = obj.existing[0] as Record<string, unknown>;
		const key = typeof first?.key === "string" ? first.key : "";
		if (key) {
			return {
				ok: true,
				key,
				title: typeof first.title === "string" && first.title ? first.title : identifier,
				duplicate: true,
				mode,
			};
		}
	}

	const fromItem = extractItemFields(obj.item);
	const directKey =
		fromItem.key ||
		(typeof obj.key === "string" && obj.key) ||
		(typeof obj.existingKey === "string" && obj.existingKey) ||
		"";
	if (directKey) {
		return {
			ok: true,
			key: directKey,
			title:
				fromItem.title ||
				(typeof obj.title === "string" && obj.title) ||
				identifier,
			duplicate: Boolean(obj.duplicate || (!obj.item && obj.existingKey)) || undefined,
			mode,
		};
	}

	if (Array.isArray(obj.failed) && obj.failed.length > 0) {
		const errors = obj.failed
			.map((f) =>
				f && typeof f === "object" && typeof (f as { error?: unknown }).error === "string"
					? (f as { error: string }).error
					: "",
			)
			.filter(Boolean);
		if (errors.length > 0) {
			return { ok: false, error: errors.join("; "), mode };
		}
	}

	return {
		ok: false,
		error: extractErrorMessage(data, `Could not resolve identifier "${identifier}"`),
		mode,
	};
}

async function parseFetchBody(res: Response): Promise<unknown> {
	const text = await res.text();
	if (!text) return null;
	try {
		return JSON.parse(text);
	} catch {
		return text;
	}
}

/**
 * 3-tier Zinc transport waterfall:
 *   1. Desktop HTTP (`http://127.0.0.1:${desktopPort}`)
 *   2. Native Messaging Host (`chrome.runtime.connectNative(nativeHostName)`)
 *   3. Browser WASM Library (`chrome.runtime.connect({ name: "zinc-db" })`)
 */
export class ZincTransport {
	private readonly fetchFn: typeof fetch;
	private readonly connectNativeFn: (hostName: string) => PortLike;
	private readonly connectBrowserDbFn: () => PortLike;
	private readonly ensureBrowserDbFn: () => Promise<void>;
	private readonly desktopHealthTimeoutMs: number;
	private readonly helloTimeoutMs: number;
	private readonly portRequestTimeoutMs: number;

	private nativeClient: { hostName: string; client: FramedPortClient; version?: string } | null =
		null;
	private browserClient: { client: FramedPortClient; version?: string } | null = null;

	constructor(deps: TransportDeps = {}) {
		this.fetchFn = deps.fetch ?? ((...args) => globalThis.fetch(...args));
		this.connectNativeFn =
			deps.connectNative ??
			((hostName: string) => {
				if (!globalThis.chrome?.runtime?.connectNative) {
					throw new Error("Native messaging is not available in this browser");
				}
				return globalThis.chrome.runtime.connectNative(hostName);
			});
		this.connectBrowserDbFn =
			deps.connectBrowserDb ??
			(() => {
				if (!globalThis.chrome?.runtime?.connect) {
					throw new Error("Extension runtime port API is unavailable");
				}
				return globalThis.chrome.runtime.connect({ name: "zinc-db" });
			});
		this.ensureBrowserDbFn =
			deps.ensureBrowserDb ??
			(async () => {
				if (!globalThis.chrome?.runtime?.sendMessage) {
					throw new Error("Extension runtime messaging is unavailable");
				}
				const reply = (await globalThis.chrome.runtime.sendMessage({
					zincEnsureDb: true,
				})) as { ok?: boolean; error?: string } | undefined;
				if (reply && reply.ok === false) {
					throw new Error(reply.error || "Failed to initialize browser library");
				}
			});
		this.desktopHealthTimeoutMs =
			deps.desktopHealthTimeoutMs ?? DEFAULT_DESKTOP_HEALTH_TIMEOUT_MS;
		this.helloTimeoutMs = deps.helloTimeoutMs ?? DEFAULT_HELLO_TIMEOUT_MS;
		this.portRequestTimeoutMs =
			deps.portRequestTimeoutMs ?? DEFAULT_PORT_REQUEST_TIMEOUT_MS;
	}

	dispose(): void {
		if (this.nativeClient) {
			this.nativeClient.client.close();
			this.nativeClient = null;
		}
		if (this.browserClient) {
			this.browserClient.client.close();
			this.browserClient = null;
		}
	}

	async probe(settings: ExtensionSettings): Promise<ProbeResult> {
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return { mode: "offline", error: resolved.error };
		}
		return {
			mode: resolved.backend.mode,
			desktopVersion: resolved.backend.desktopVersion,
		};
	}

	async listCollections(settings: ExtensionSettings): Promise<CollectionsResult> {
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				mode: "offline",
				collections: [],
				error: resolved.error,
			};
		}

		const backend = resolved.backend;
		try {
			const res = await backend.callApi("GET", "/api/collections");
			if (res.status < 200 || res.status >= 300) {
				return {
					mode: backend.mode,
					desktopVersion: backend.desktopVersion,
					collections: [],
					error: extractErrorMessage(res.data, `HTTP ${res.status}`),
				};
			}
			return {
				mode: backend.mode,
				desktopVersion: backend.desktopVersion,
				collections: normalizeCollections(res.data),
			};
		} catch (err) {
			return {
				mode: backend.mode,
				desktopVersion: backend.desktopVersion,
				collections: [],
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	async savePage(
		settings: ExtensionSettings,
		page: CapturedPage,
		options: SaveOptions = {},
	): Promise<SaveResult> {
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				ok: false,
				mode: "offline",
				error: resolved.error || "Zinc is unavailable. Open Zinc Desktop or enable the browser library.",
			};
		}

		const backend = resolved.backend;
		const collectionKey = (options.collectionKey ?? settings.defaultCollectionKey ?? "").trim();
		const tags = normalizeTags(options.tags);
		const includePdf = options.includePdf ?? settings.autoAttachPdf;

		const payload: Record<string, unknown> = {
			url: page.canonicalUrl || page.url,
			html: page.html,
			collectionKey: collectionKey || undefined,
			tags: tags.length > 0 ? tags : undefined,
			enrich: true,
		};
		if (includePdf && page.pdfUrl) {
			payload.pdfUrl = page.pdfUrl;
		}

		try {
			const res = await backend.callApi("POST", "/api/add/url", payload);

			// Browser WASM library fallback if `/api/add/url` is not mounted in wasm_route_api yet
			if (res.status === 404 && backend.mode === "browser" && backend.callMethod) {
				return await this.savePageViaConnectorSaveItems(
					backend,
					page,
					collectionKey,
					tags,
				);
			}

			if (res.status < 200 || res.status >= 300) {
				return {
					ok: false,
					mode: backend.mode,
					error: extractErrorMessage(res.data, `Save failed (HTTP ${res.status})`),
				};
			}

			const parsed = parseAddUrlResponse(
				res.data,
				page.title || page.url,
				backend.mode,
			);

			if (parsed.ok && tags.length > 0 && !parsed.duplicate) {
				const alreadyApplied =
					res.data &&
					typeof res.data === "object" &&
					(res.data as { tagsApplied?: unknown }).tagsApplied === true;
				if (!alreadyApplied) {
					await this.applyTagsBestEffort(backend, parsed.key, tags);
				}
			}

			return parsed;
		} catch (err) {
			return {
				ok: false,
				mode: backend.mode,
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	async saveIdentifier(
		settings: ExtensionSettings,
		identifier: string,
		options: SaveOptions = {},
	): Promise<SaveResult> {
		const trimmed = identifier.trim();
		if (!trimmed) {
			return { ok: false, error: "Enter a DOI, PMID, arXiv ID, or ISBN." };
		}

		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				ok: false,
				mode: "offline",
				error: resolved.error || "Zinc is unavailable. Open Zinc Desktop or enable the browser library.",
			};
		}

		const backend = resolved.backend;
		const collectionKey = (options.collectionKey ?? settings.defaultCollectionKey ?? "").trim();
		const tags = normalizeTags(options.tags);

		const payload: Record<string, unknown> = {
			text: trimmed,
			identifier: trimmed,
			collectionKey: collectionKey || undefined,
			tags: tags.length > 0 ? tags : undefined,
		};

		try {
			// Primary Rust core route is `/api/add/identifier`; fall back to `/api/add/identifiers` and `/api/add` on 404.
			let res = await backend.callApi("POST", "/api/add/identifier", payload);
			if (res.status === 404) {
				res = await backend.callApi("POST", "/api/add/identifiers", payload);
			}
			if (res.status === 404) {
				res = await backend.callApi("POST", "/api/add", payload);
			}

			if (res.status < 200 || res.status >= 300) {
				return {
					ok: false,
					mode: backend.mode,
					error: extractErrorMessage(res.data, `Identifier save failed (HTTP ${res.status})`),
				};
			}

			const parsed = parseAddIdentifierResponse(res.data, trimmed, backend.mode);
			if (parsed.ok && tags.length > 0 && !parsed.duplicate) {
				const alreadyApplied =
					res.data &&
					typeof res.data === "object" &&
					(res.data as { tagsApplied?: unknown }).tagsApplied === true;
				if (!alreadyApplied) {
					await this.applyTagsBestEffort(backend, parsed.key, tags);
				}
			}

			return parsed;
		} catch (err) {
			return {
				ok: false,
				mode: backend.mode,
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	private async savePageViaConnectorSaveItems(
		backend: ActiveBackend,
		page: CapturedPage,
		collectionKey: string,
		tags: string[],
	): Promise<SaveResult> {
		if (!backend.callMethod) {
			return { ok: false, mode: backend.mode, error: "Browser library save endpoint unavailable" };
		}
		const sessionID = `zn-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
		const itemPayload: Record<string, unknown> = {
			itemType: "webpage",
			title: page.title || page.url,
			url: page.canonicalUrl || page.url,
			tags: tags.map((tag) => ({ tag })),
		};
		const res = await backend.callMethod("saveItems", "POST", {
			sessionID,
			uri: page.url,
			items: [itemPayload],
		});
		if (res.status < 200 || res.status >= 300) {
			return {
				ok: false,
				mode: backend.mode,
				error: extractErrorMessage(res.data, `Browser save failed (HTTP ${res.status})`),
			};
		}
		if (collectionKey) {
			await backend
				.callMethod("updateSession", "POST", {
					sessionID,
					target: `C${collectionKey}`,
					tags: tags.join(", "),
				})
				.catch(() => {});
		}
		const sessionRes = await backend
			.callMethod("sessionItems", "POST", { sessionID })
			.catch(() => null);
		let key = sessionID;
		let title = page.title || page.url;
		if (sessionRes && sessionRes.status >= 200 && sessionRes.status < 300 && sessionRes.data) {
			const items = Array.isArray((sessionRes.data as { items?: unknown }).items)
				? ((sessionRes.data as { items: unknown[] }).items)
				: Array.isArray(sessionRes.data)
					? sessionRes.data
					: [];
			if (items.length > 0) {
				const first = extractItemFields(items[0]);
				if (first.key) key = first.key;
				if (first.title) title = first.title;
			}
		}
		return { ok: true, key, title, mode: backend.mode };
	}

	private async applyTagsBestEffort(
		backend: ActiveBackend,
		itemKey: string,
		tags: string[],
	): Promise<void> {
		try {
			await backend.callApi(
				"POST",
				`/api/items/${encodeURIComponent(itemKey)}/tags`,
				{ tags },
			);
		} catch {
			// non-fatal: item is already saved
		}
	}

	private async resolveBackend(
		settings: ExtensionSettings,
	): Promise<{ backend?: ActiveBackend; error?: string }> {
		const order: Array<Exclude<TransportMode, "offline">> =
			settings.mode === "desktop"
				? ["desktop"]
				: settings.mode === "native"
					? ["native"]
					: settings.mode === "browser"
						? ["browser"]
						: ["desktop", "native", "browser"];

		const errors: string[] = [];

		for (const tier of order) {
			if (tier === "desktop") {
				const result = await this.tryDesktop(settings.desktopPort);
				if (result.backend) return { backend: result.backend };
				if (result.error) errors.push(`Desktop: ${result.error}`);
			} else if (tier === "native") {
				const result = await this.tryNative(settings.nativeHostName);
				if (result.backend) return { backend: result.backend };
				if (result.error) errors.push(`Native host: ${result.error}`);
			} else if (tier === "browser") {
				const result = await this.tryBrowser();
				if (result.backend) return { backend: result.backend };
				if (result.error) errors.push(`Browser library: ${result.error}`);
			}
		}

		return {
			error:
				errors.length > 0
					? errors.join(" | ")
					: "No Zinc backend available",
		};
	}

	private async tryDesktop(
		port: number,
	): Promise<{ backend?: ActiveBackend; error?: string }> {
		const baseUrl = `http://127.0.0.1:${port}`;
		const healthRes = await this.fetchWithTimeout(
			`${baseUrl}/api/health`,
			{ method: "GET", headers: { Accept: "application/json" } },
			this.desktopHealthTimeoutMs,
		);

		let desktopVersion: string | undefined;

		if (healthRes.ok && healthRes.response) {
			if (healthRes.response.status >= 200 && healthRes.response.status < 300) {
				const body = await parseFetchBody(healthRes.response);
				if (body && typeof body === "object" && typeof (body as { version?: unknown }).version === "string") {
					desktopVersion = (body as { version: string }).version;
				}
			} else if (healthRes.response.status === 404) {
				// Current Zinc Desktop serves `/connector/ping` for health checks.
				const pingRes = await this.fetchWithTimeout(
					`${baseUrl}/connector/ping`,
					{ method: "GET", headers: { Accept: "application/json" } },
					this.desktopHealthTimeoutMs,
				);
				if (!pingRes.ok || !pingRes.response || pingRes.response.status < 200 || pingRes.response.status >= 300) {
					return { error: pingRes.error || `HTTP ${pingRes.response?.status ?? 0}` };
				}
				const body = await parseFetchBody(pingRes.response);
				if (body && typeof body === "object" && typeof (body as { version?: unknown }).version === "string") {
					desktopVersion = (body as { version: string }).version;
				}
			} else {
				return { error: `HTTP ${healthRes.response.status}` };
			}
		} else {
			return { error: healthRes.error || "unreachable" };
		}

		return {
			backend: {
				mode: "desktop",
				desktopVersion,
				callApi: async (method, path, body) => {
					const init: RequestInit = {
						method,
						headers: {
							Accept: "application/json",
							...(body !== undefined ? { "Content-Type": "application/json" } : {}),
						},
						...(body !== undefined ? { body: JSON.stringify(body) } : {}),
					};
					const res = await this.fetchFn(`${baseUrl}${path}`, init);
					return {
						status: res.status,
						data: await parseFetchBody(res),
					};
				},
			},
		};
	}

	private async tryNative(
		hostName: string,
	): Promise<{ backend?: ActiveBackend; error?: string }> {
		try {
			if (
				this.nativeClient &&
				this.nativeClient.hostName === hostName &&
				this.nativeClient.client.isConnected()
			) {
				return {
					backend: this.makePortBackend(
						"native",
						this.nativeClient.client,
						this.nativeClient.version,
					),
				};
			}

			if (this.nativeClient) {
				this.nativeClient.client.close();
				this.nativeClient = null;
			}

			const port = this.connectNativeFn(hostName);
			const client = new FramedPortClient(port, {
				defaultTimeoutMs: this.portRequestTimeoutMs,
			});
			client.onDisconnect(() => {
				if (this.nativeClient?.client === client) {
					this.nativeClient = null;
				}
			});

			const hello = await client.hello(this.helloTimeoutMs);
			this.nativeClient = { hostName, client, version: hello.version || undefined };
			return {
				backend: this.makePortBackend("native", client, hello.version || undefined),
			};
		} catch (err) {
			if (this.nativeClient) {
				this.nativeClient.client.close();
				this.nativeClient = null;
			}
			return { error: err instanceof Error ? err.message : String(err) };
		}
	}

	private async tryBrowser(): Promise<{ backend?: ActiveBackend; error?: string }> {
		try {
			if (this.browserClient && this.browserClient.client.isConnected()) {
				return {
					backend: this.makePortBackend(
						"browser",
						this.browserClient.client,
						this.browserClient.version,
					),
				};
			}

			await this.ensureBrowserDbFn();
			const port = this.connectBrowserDbFn();
			const client = new FramedPortClient(port, {
				defaultTimeoutMs: this.portRequestTimeoutMs,
			});
			client.onDisconnect(() => {
				if (this.browserClient?.client === client) {
					this.browserClient = null;
				}
			});

			const hello = await client.hello(this.helloTimeoutMs);
			this.browserClient = { client, version: hello.version || undefined };
			return {
				backend: this.makePortBackend("browser", client, hello.version || undefined),
			};
		} catch (err) {
			if (this.browserClient) {
				this.browserClient.client.close();
				this.browserClient = null;
			}
			return { error: err instanceof Error ? err.message : String(err) };
		}
	}

	private makePortBackend(
		mode: "native" | "browser",
		client: FramedPortClient,
		version?: string,
	): ActiveBackend {
		const parsePortResponse = (status: number, body: Uint8Array): HttpCallResult => {
			if (body.byteLength === 0) return { status, data: null };
			const text = decodeUtf8(body);
			try {
				return { status, data: JSON.parse(text) };
			} catch {
				return { status, data: text };
			}
		};

		return {
			mode,
			desktopVersion: version,
			callApi: async (method, path, body) => {
				const res = await client.request({
					method: "api",
					http: method,
					path,
					headers: { Accept: "application/json" },
					...(body !== undefined ? { json: body } : {}),
					timeoutMs: this.portRequestTimeoutMs,
				});
				return parsePortResponse(res.status, res.body);
			},
			callMethod: async (method, http, body) => {
				const res = await client.request({
					method,
					http,
					headers: { Accept: "application/json" },
					...(body !== undefined ? { json: body } : {}),
					timeoutMs: this.portRequestTimeoutMs,
				});
				return parsePortResponse(res.status, res.body);
			},
		};
	}

	private async fetchWithTimeout(
		url: string,
		init: RequestInit,
		timeoutMs: number,
	): Promise<{ ok: boolean; response?: Response; error?: string }> {
		const controller = new AbortController();
		const timer = setTimeout(() => controller.abort(), timeoutMs);
		try {
			const response = await this.fetchFn(url, {
				...init,
				signal: controller.signal,
			});
			return { ok: true, response };
		} catch (err) {
			if (err instanceof ProtocolError) {
				return { ok: false, error: err.message };
			}
			const isAbort =
				err instanceof Error &&
				(err.name === "AbortError" || /abort/i.test(err.message));
			return {
				ok: false,
				error: isAbort
					? `Timed out after ${timeoutMs}ms`
					: err instanceof Error
						? err.message
						: String(err),
			};
		} finally {
			clearTimeout(timer);
		}
	}
}

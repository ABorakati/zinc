// SPDX-License-Identifier: Apache-2.0

import {
	STORAGE_KEY_TRANSLATOR_CACHE,
	type TranslatorCatalogStatus,
} from "./types.ts";

/** Upstream Zotero translators repository (AGPL-3.0; never bundled, opt-in download only). */
export const TRANSLATORS_REPO = "zotero/translators";
export const TRANSLATORS_DEFAULT_BRANCH = "master";
export const TRANSLATORS_GITHUB_URL = `https://github.com/${TRANSLATORS_REPO}`;

/** Optional host origins declared in `manifest.json` for opt-in GitHub translator downloads. */
export const OPTIONAL_TRANSLATOR_ORIGINS = [
	"https://api.github.com/*",
	"https://raw.githubusercontent.com/*",
	"https://codeload.github.com/*",
] as const;

/** Default lightweight file-tree index cache TTL (7 days). */
export const TRANSLATOR_INDEX_TTL_MS = 7 * 24 * 60 * 60 * 1000;

/** Zotero bitmask flag for web translators (`translatorType & 4`). */
export const TRANSLATOR_TYPE_WEB = 4;

/** Maximum candidate `.js` files fetched on demand for a single uncached hostname. */
export const DEFAULT_MAX_CANDIDATE_FETCHES = 5;

const MAX_REGEX_LENGTH = 4096;

export interface TranslatorTreeEntry {
	path: string;
	sha: string;
	size?: number;
}

export interface TranslatorHeader {
	translatorID: string;
	label: string;
	target?: string | null;
	priority: number;
	translatorType: number;
	lastUpdated?: string;
	minVersion?: string;
	maxVersion?: string;
	browserSupport?: string;
	creator?: string;
}

export interface CachedTranslatorEntry {
	path: string;
	sha: string;
	header: TranslatorHeader;
	source: string;
	cachedAt: number;
	byteLength: number;
}

export interface TranslatorCache {
	version: 1;
	repo: string;
	branch: string;
	commitSha?: string;
	indexFetchedAt?: number;
	treeFiles: TranslatorTreeEntry[];
	/** Parsed headers discovered so far (indexed by repository file path). */
	headers: Record<string, TranslatorHeader>;
	/** On-demand downloaded `.js` translator files (indexed by repository file path). */
	translators: Record<string, CachedTranslatorEntry>;
}

export interface TranslatorStorageLike {
	get(
		keys?: string | string[] | Record<string, unknown> | null,
	): Promise<Record<string, unknown>>;
	set(items: Record<string, unknown>): Promise<void>;
	remove(keys: string | string[]): Promise<void>;
}

export interface TranslatorExecutionContext {
	url: string;
	title: string;
	html?: string;
	translator: CachedTranslatorEntry;
}

export interface TranslatorExecutionResult {
	ok: boolean;
	items?: Array<Record<string, unknown>>;
	error?: string;
}

/**
 * Pluggable sandboxed JavaScript execution hook for running cached Zotero
 * translator `.js` files inside MV3's strict `'wasm-unsafe-eval'` CSP (for
 * example via a QuickJS-WASM module). Zinc never calls `eval()` or `new Function()`.
 *
 * Drop-in integration example:
 * ```ts
 * setTranslatorJsRunner(async ({ url, html, translator }) => {
 *   const items = await quickJsWasmRunTranslator(translator.source, { url, html });
 *   return { ok: true, items };
 * });
 * ```
 */
export type TranslatorJsRunner = (
	context: TranslatorExecutionContext,
) => Promise<TranslatorExecutionResult>;

export interface TranslatorManagerDeps {
	fetch?: typeof fetch;
	storage?: TranslatorStorageLike;
	now?: () => number;
	repo?: string;
	branch?: string;
	indexTtlMs?: number;
	maxCandidateFetches?: number;
	runTranslatorJs?: TranslatorJsRunner;
}

export interface SyncCatalogOptions {
	force?: boolean;
	downloadAll?: boolean;
	concurrency?: number;
}

export interface ResolveForUrlOptions {
	allowDownload: boolean;
	forceRefresh?: boolean;
}

let registeredJsRunner: TranslatorJsRunner | null = null;

/**
 * Register (or clear with `null`) the global QuickJS-WASM translator runner hook.
 */
export function setTranslatorJsRunner(runner: TranslatorJsRunner | null): void {
	registeredJsRunner = runner;
}

/** Return the currently registered QuickJS-WASM translator runner hook, if any. */
export function getTranslatorJsRunner(): TranslatorJsRunner | null {
	return registeredJsRunner;
}

// ---------------------------------------------------------------------------
// Optional Host Permission Helpers
// ---------------------------------------------------------------------------

/** Check whether optional GitHub host permissions are already granted. */
export async function hasTranslatorHostPermission(): Promise<boolean> {
	const perms = globalThis.chrome?.permissions;
	if (!perms?.contains) return true;
	try {
		return await perms.contains({ origins: [...OPTIONAL_TRANSLATOR_ORIGINS] });
	} catch {
		return false;
	}
}

/** Request optional GitHub host permissions (must be called from a user gesture). */
export async function requestTranslatorHostPermission(): Promise<boolean> {
	const perms = globalThis.chrome?.permissions;
	if (!perms?.request) return true;
	try {
		return await perms.request({ origins: [...OPTIONAL_TRANSLATOR_ORIGINS] });
	} catch {
		return false;
	}
}

// ---------------------------------------------------------------------------
// Pure Leading JSON Header Parser (Zero eval())
// ---------------------------------------------------------------------------

function skipLeadingWhitespaceAndComments(src: string, start: number): number {
	let i = start;
	const len = src.length;
	while (i < len) {
		const ch = src.charCodeAt(i);
		// Whitespace: space, tab, LF, CR, VT, FF
		if (ch === 32 || ch === 9 || ch === 10 || ch === 13 || ch === 11 || ch === 12) {
			i++;
			continue;
		}
		// Single-line comment //
		if (ch === 47 && i + 1 < len && src.charCodeAt(i + 1) === 47) {
			i += 2;
			while (i < len && src.charCodeAt(i) !== 10 && src.charCodeAt(i) !== 13) {
				i++;
			}
			continue;
		}
		// Block comment /* ... */
		if (ch === 47 && i + 1 < len && src.charCodeAt(i + 1) === 42) {
			const end = src.indexOf("*/", i + 2);
			if (end === -1) return len;
			i = end + 2;
			continue;
		}
		break;
	}
	return i;
}

function extractLeadingJsonBlock(source: string): string | null {
	if (typeof source !== "string" || source.length === 0) return null;
	let start = source.charCodeAt(0) === 0xfeff ? 1 : 0;
	start = skipLeadingWhitespaceAndComments(source, start);
	if (start >= source.length || source.charCodeAt(start) !== 123 /* '{' */) {
		return null;
	}

	let depth = 0;
	let inString = false;
	let escaped = false;

	for (let i = start; i < source.length; i++) {
		const ch = source.charCodeAt(i);
		if (inString) {
			if (escaped) {
				escaped = false;
			} else if (ch === 92 /* '\\' */) {
				escaped = true;
			} else if (ch === 34 /* '"' */) {
				inString = false;
			}
			continue;
		}

		if (ch === 34 /* '"' */) {
			inString = true;
		} else if (ch === 123 /* '{' */) {
			depth++;
		} else if (ch === 125 /* '}' */) {
			depth--;
			if (depth === 0) {
				return source.slice(start, i + 1);
			}
			if (depth < 0) {
				return null;
			}
		}
	}

	return null;
}

function sanitizeHeaderObject(raw: unknown): TranslatorHeader | null {
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
	const obj = raw as Record<string, unknown>;

	const translatorID = typeof obj.translatorID === "string" ? obj.translatorID.trim() : "";
	const label = typeof obj.label === "string" ? obj.label.trim() : "";
	if (!translatorID || !label) return null;

	const translatorType = obj.translatorType;
	if (
		typeof translatorType !== "number" ||
		!Number.isInteger(translatorType) ||
		translatorType < 0
	) {
		return null;
	}

	let priority = 100;
	if (obj.priority !== undefined) {
		if (typeof obj.priority !== "number" || !Number.isFinite(obj.priority)) {
			return null;
		}
		priority = obj.priority;
	}

	let target: string | null | undefined;
	if (obj.target !== undefined) {
		if (obj.target === null) {
			target = null;
		} else if (typeof obj.target === "string") {
			target = obj.target;
		} else {
			return null;
		}
	}

	const header: TranslatorHeader = {
		translatorID,
		label,
		priority,
		translatorType,
	};
	if (target !== undefined) header.target = target;
	if (typeof obj.lastUpdated === "string" && obj.lastUpdated.trim()) {
		header.lastUpdated = obj.lastUpdated.trim();
	}
	if (typeof obj.minVersion === "string" && obj.minVersion.trim()) {
		header.minVersion = obj.minVersion.trim();
	}
	if (typeof obj.maxVersion === "string" && obj.maxVersion.trim()) {
		header.maxVersion = obj.maxVersion.trim();
	}
	if (typeof obj.browserSupport === "string" && obj.browserSupport.trim()) {
		header.browserSupport = obj.browserSupport.trim();
	}
	if (typeof obj.creator === "string" && obj.creator.trim()) {
		header.creator = obj.creator.trim();
	}

	return header;
}

/**
 * Parse a Zotero translator's leading JSON metadata block without `eval()`.
 * Returns `null` when the header block is missing, unterminated, or invalid.
 */
export function parseTranslatorHeader(source: string): TranslatorHeader | null {
	const jsonBlock = extractLeadingJsonBlock(source);
	if (!jsonBlock) return null;
	try {
		const parsed: unknown = JSON.parse(jsonBlock);
		return sanitizeHeaderObject(parsed);
	} catch {
		return null;
	}
}

// ---------------------------------------------------------------------------
// Target URL Matching & Candidate Tree Discovery
// ---------------------------------------------------------------------------

function safeMatchesTarget(url: string, target: string | null | undefined): boolean {
	if (!target || target.length > MAX_REGEX_LENGTH) return false;
	try {
		const re = new RegExp(target, "i");
		return re.test(url);
	} catch {
		return false;
	}
}

/**
 * Match a page URL against translator headers, safely ignoring malformed regexes
 * and sorting matches by ascending Zotero `priority` (lower number = higher priority).
 */
export function matchTranslatorsForUrl(
	url: string,
	headers: readonly TranslatorHeader[],
	opts: { webOnly?: boolean } = {},
): TranslatorHeader[] {
	if (!url || !Array.isArray(headers) || headers.length === 0) return [];
	const webOnly = opts.webOnly !== false;
	const matched: TranslatorHeader[] = [];

	for (const header of headers) {
		if (!header || !header.target) continue;
		if (webOnly && (header.translatorType & TRANSLATOR_TYPE_WEB) === 0) {
			continue;
		}
		if (safeMatchesTarget(url, header.target)) {
			matched.push(header);
		}
	}

	matched.sort((a, b) => {
		if (a.priority !== b.priority) return a.priority - b.priority;
		return a.label.localeCompare(b.label, undefined, { sensitivity: "base" });
	});

	return matched;
}

const COMMON_HOST_NOISE = new Set([
	"www",
	"m",
	"mobile",
	"en",
	"com",
	"org",
	"net",
	"edu",
	"gov",
	"ac",
	"co",
	"uk",
	"us",
	"ca",
	"au",
	"de",
	"fr",
	"jp",
	"cn",
	"eu",
	"io",
	"news",
	"link",
	"www2",
	"web",
	"app",
	"site",
	"online",
	"journal",
	"journals",
	"press",
	"library",
	"search",
]);

function normalizeToken(value: string): string {
	return value.toLowerCase().replace(/[^a-z0-9]+/g, "");
}

function extractHostSignals(url: string): { bareHost: string; tokens: string[] } {
	let hostname = "";
	try {
		hostname = new URL(url).hostname.toLowerCase();
	} catch {
		return { bareHost: "", tokens: [] };
	}

	const bareHost = hostname.replace(/^(?:www|m|mobile)\./, "");
	const labels = bareHost.split(".").filter(Boolean);
	const tokens = new Set<string>();

	if (bareHost) {
		tokens.add(bareHost);
		const compactHost = normalizeToken(bareHost);
		if (compactHost.length >= 3) tokens.add(compactHost);
	}

	for (const rawLabel of labels) {
		const norm = normalizeToken(rawLabel);
		if (!norm || norm.length < 2) continue;
		if (COMMON_HOST_NOISE.has(norm)) continue;
		tokens.add(norm);
		if (norm.startsWith("the") && norm.length >= 6) {
			tokens.add(norm.slice(3));
		}
	}

	return { bareHost, tokens: [...tokens] };
}

function scoreTreeFilename(path: string, bareHost: string, tokens: readonly string[]): number {
	const stem = path.replace(/\.js$/i, "").trim();
	const lowerStem = stem.toLowerCase();
	const normStem = normalizeToken(stem);
	const strippedStem = normStem.startsWith("the") && normStem.length >= 6
		? normStem.slice(3)
		: normStem;
	const words = stem
		.toLowerCase()
		.split(/[^a-z0-9]+/)
		.filter((w) => w.length >= 2);

	if (!normStem) return 0;

	let best = 0;
	if (bareHost && lowerStem === bareHost) {
		best = Math.max(best, 120);
	}

	for (const token of tokens) {
		if (!token) continue;
		if (lowerStem === token) {
			best = Math.max(best, 115);
			continue;
		}
		const normTok = normalizeToken(token);
		if (!normTok) continue;

		if (normStem === normTok || strippedStem === normTok) {
			best = Math.max(best, 100);
		} else if (words.includes(normTok)) {
			best = Math.max(best, 85);
		} else if (normTok.length >= 3 && (normStem.startsWith(normTok) || strippedStem.startsWith(normTok))) {
			best = Math.max(best, 70);
		} else if (normTok.length >= 4 && (normStem.includes(normTok) || normTok.includes(normStem))) {
			if (normStem.length >= 3) {
				best = Math.max(best, 55);
			}
		}
	}

	return best;
}

/**
 * Select the highest-probability `.js` files from the lightweight GitHub file tree
 * for a given page URL so only matching candidates are fetched on demand.
 */
export function findCandidateTreeFilesForUrl(
	url: string,
	treeFiles: readonly TranslatorTreeEntry[],
	maxCandidates = DEFAULT_MAX_CANDIDATE_FETCHES,
): TranslatorTreeEntry[] {
	if (!url || !Array.isArray(treeFiles) || treeFiles.length === 0 || maxCandidates <= 0) {
		return [];
	}

	const { bareHost, tokens } = extractHostSignals(url);
	if (!bareHost && tokens.length === 0) return [];

	const scored: Array<{ entry: TranslatorTreeEntry; score: number }> = [];
	for (const entry of treeFiles) {
		if (!entry?.path || !entry.path.endsWith(".js")) continue;
		const score = scoreTreeFilename(entry.path, bareHost, tokens);
		if (score > 0) {
			scored.push({ entry, score });
		}
	}

	scored.sort((a, b) => {
		if (b.score !== a.score) return b.score - a.score;
		return a.entry.path.localeCompare(b.entry.path, undefined, { sensitivity: "base" });
	});

	return scored.slice(0, maxCandidates).map((item) => item.entry);
}

// ---------------------------------------------------------------------------
// Cache Serialization, TTL, and Status Computation
// ---------------------------------------------------------------------------

function utf8ByteLength(text: string): number {
	return new TextEncoder().encode(text).byteLength;
}

export function createEmptyTranslatorCache(
	repo = TRANSLATORS_REPO,
	branch = TRANSLATORS_DEFAULT_BRANCH,
): TranslatorCache {
	return {
		version: 1,
		repo,
		branch,
		treeFiles: [],
		headers: {},
		translators: {},
	};
}

export function sanitizeTranslatorCache(
	raw: unknown,
	repo = TRANSLATORS_REPO,
	branch = TRANSLATORS_DEFAULT_BRANCH,
): TranslatorCache {
	const empty = createEmptyTranslatorCache(repo, branch);
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) return empty;
	const obj = raw as Record<string, unknown>;

	const treeFiles: TranslatorTreeEntry[] = [];
	if (Array.isArray(obj.treeFiles)) {
		for (const item of obj.treeFiles) {
			if (!item || typeof item !== "object") continue;
			const rec = item as Record<string, unknown>;
			if (typeof rec.path === "string" && rec.path.endsWith(".js") && typeof rec.sha === "string") {
				treeFiles.push({
					path: rec.path,
					sha: rec.sha,
					...(typeof rec.size === "number" && Number.isFinite(rec.size)
						? { size: rec.size }
						: {}),
				});
			}
		}
	}

	const headers: Record<string, TranslatorHeader> = {};
	if (obj.headers && typeof obj.headers === "object" && !Array.isArray(obj.headers)) {
		for (const [path, val] of Object.entries(obj.headers as Record<string, unknown>)) {
			const header = sanitizeHeaderObject(val);
			if (header) headers[path] = header;
		}
	}

	const translators: Record<string, CachedTranslatorEntry> = {};
	if (obj.translators && typeof obj.translators === "object" && !Array.isArray(obj.translators)) {
		for (const [path, val] of Object.entries(obj.translators as Record<string, unknown>)) {
			if (!val || typeof val !== "object") continue;
			const rec = val as Record<string, unknown>;
			const header = sanitizeHeaderObject(rec.header);
			if (
				header &&
				typeof rec.path === "string" &&
				typeof rec.sha === "string" &&
				typeof rec.source === "string"
			) {
				const byteLength =
					typeof rec.byteLength === "number" && Number.isFinite(rec.byteLength)
						? rec.byteLength
						: utf8ByteLength(rec.source);
				const cachedAt =
					typeof rec.cachedAt === "number" && Number.isFinite(rec.cachedAt)
						? rec.cachedAt
						: 0;
				translators[path] = {
					path: rec.path,
					sha: rec.sha,
					header,
					source: rec.source,
					cachedAt,
					byteLength,
				};
				if (!headers[path]) {
					headers[path] = header;
				}
			}
		}
	}

	return {
		version: 1,
		repo: typeof obj.repo === "string" && obj.repo.trim() ? obj.repo.trim() : repo,
		branch: typeof obj.branch === "string" && obj.branch.trim() ? obj.branch.trim() : branch,
		...(typeof obj.commitSha === "string" && obj.commitSha.trim()
			? { commitSha: obj.commitSha.trim() }
			: {}),
		...(typeof obj.indexFetchedAt === "number" && Number.isFinite(obj.indexFetchedAt)
			? { indexFetchedAt: obj.indexFetchedAt }
			: {}),
		treeFiles,
		headers,
		translators,
	};
}

export function isTranslatorIndexFresh(
	cache: TranslatorCache,
	now = Date.now(),
	ttlMs = TRANSLATOR_INDEX_TTL_MS,
): boolean {
	if (typeof cache.indexFetchedAt !== "number" || !Number.isFinite(cache.indexFetchedAt)) {
		return false;
	}
	if (cache.treeFiles.length === 0) return false;
	return now - cache.indexFetchedAt < ttlMs;
}

export function computeTranslatorStatus(
	cache: TranslatorCache,
	now = Date.now(),
	ttlMs = TRANSLATOR_INDEX_TTL_MS,
): TranslatorCatalogStatus {
	const cachedEntries = Object.values(cache.translators);
	const cachedCount = cachedEntries.length;
	const indexedCount = Object.keys(cache.headers).length;
	const availableCount = cache.treeFiles.length;
	const installed = Boolean(cache.indexFetchedAt || cachedCount > 0 || indexedCount > 0);

	let cacheBytes = 0;
	let latestCachedAt = 0;
	for (const entry of cachedEntries) {
		cacheBytes += entry.byteLength || utf8ByteLength(entry.source);
		if (entry.cachedAt > latestCachedAt) latestCachedAt = entry.cachedAt;
	}
	if (availableCount > 0 || indexedCount > 0) {
		cacheBytes += utf8ByteLength(
			JSON.stringify({
				commitSha: cache.commitSha,
				treeFiles: cache.treeFiles,
				headers: cache.headers,
			}),
		);
	}

	const updatedAt = Math.max(cache.indexFetchedAt ?? 0, latestCachedAt) || undefined;
	const stale = installed && !isTranslatorIndexFresh(cache, now, ttlMs);

	return {
		installed,
		availableCount,
		indexedCount,
		cachedCount,
		...(cache.commitSha ? { commitSha: cache.commitSha } : {}),
		...(cache.indexFetchedAt ? { indexFetchedAt: cache.indexFetchedAt } : {}),
		...(updatedAt ? { updatedAt } : {}),
		cacheBytes,
		stale,
	};
}

export function formatByteSize(bytes: number): string {
	if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
	if (bytes < 1024) return `${Math.round(bytes)} B`;
	if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
	return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

// ---------------------------------------------------------------------------
// TranslatorManager — On-Demand GitHub Index & Storage Manager
// ---------------------------------------------------------------------------

function resolveDefaultStorage(): TranslatorStorageLike | null {
	return globalThis.chrome?.storage?.local ?? null;
}

export class TranslatorManager {
	private readonly fetchFn: typeof fetch;
	private readonly storageOverride?: TranslatorStorageLike;
	private readonly nowFn: () => number;
	private readonly repo: string;
	private readonly branch: string;
	private readonly indexTtlMs: number;
	private readonly maxCandidateFetches: number;
	private readonly runTranslatorJsOverride?: TranslatorJsRunner;

	constructor(deps: TranslatorManagerDeps = {}) {
		this.fetchFn = deps.fetch ?? ((...args) => globalThis.fetch(...args));
		this.storageOverride = deps.storage;
		this.nowFn = deps.now ?? (() => Date.now());
		this.repo = deps.repo ?? TRANSLATORS_REPO;
		this.branch = deps.branch ?? TRANSLATORS_DEFAULT_BRANCH;
		this.indexTtlMs = deps.indexTtlMs ?? TRANSLATOR_INDEX_TTL_MS;
		this.maxCandidateFetches = deps.maxCandidateFetches ?? DEFAULT_MAX_CANDIDATE_FETCHES;
		this.runTranslatorJsOverride = deps.runTranslatorJs;
	}

	private getStorage(): TranslatorStorageLike | null {
		return this.storageOverride ?? resolveDefaultStorage();
	}

	async loadCache(): Promise<TranslatorCache> {
		const storage = this.getStorage();
		if (!storage) return createEmptyTranslatorCache(this.repo, this.branch);
		const record = await storage.get(STORAGE_KEY_TRANSLATOR_CACHE);
		return sanitizeTranslatorCache(record[STORAGE_KEY_TRANSLATOR_CACHE], this.repo, this.branch);
	}

	async saveCache(cache: TranslatorCache): Promise<void> {
		const storage = this.getStorage();
		if (!storage) return;
		await storage.set({ [STORAGE_KEY_TRANSLATOR_CACHE]: cache });
	}

	async getStatus(): Promise<TranslatorCatalogStatus> {
		const cache = await this.loadCache();
		return computeTranslatorStatus(cache, this.nowFn(), this.indexTtlMs);
	}

	async clearCache(): Promise<TranslatorCatalogStatus> {
		const storage = this.getStorage();
		if (storage) {
			await storage.remove(STORAGE_KEY_TRANSLATOR_CACHE);
		}
		return computeTranslatorStatus(
			createEmptyTranslatorCache(this.repo, this.branch),
			this.nowFn(),
			this.indexTtlMs,
		);
	}

	/**
	 * Fetch and cache the lightweight GitHub file tree for `zotero/translators`.
	 * Skips network I/O when the cached index is within the 7-day TTL unless `force` is true.
	 */
	async refreshIndex(opts: { force?: boolean } = {}): Promise<TranslatorCache> {
		const cache = await this.loadCache();
		const now = this.nowFn();
		if (!opts.force && isTranslatorIndexFresh(cache, now, this.indexTtlMs)) {
			return cache;
		}

		const treeUrl = `https://api.github.com/repos/${this.repo}/git/trees/${encodeURIComponent(this.branch)}`;
		const res = await this.fetchFn(treeUrl, {
			method: "GET",
			headers: { Accept: "application/vnd.github+json" },
		});
		if (!res.ok) {
			throw new Error(`Failed to fetch translator index (HTTP ${res.status})`);
		}

		const data = (await res.json()) as {
			sha?: unknown;
			tree?: Array<{ path?: unknown; type?: unknown; sha?: unknown; size?: unknown }>;
		};
		const rawTree = Array.isArray(data?.tree) ? data.tree : [];
		const treeFiles: TranslatorTreeEntry[] = [];
		const validPaths = new Set<string>();

		for (const node of rawTree) {
			if (
				node &&
				node.type === "blob" &&
				typeof node.path === "string" &&
				node.path.endsWith(".js") &&
				!node.path.includes("/") &&
				typeof node.sha === "string" &&
				node.sha.length > 0
			) {
				treeFiles.push({
					path: node.path,
					sha: node.sha,
					...(typeof node.size === "number" && Number.isFinite(node.size)
						? { size: node.size }
						: {}),
				});
				validPaths.add(node.path);
			}
		}

		// Prune deleted upstream translators from local cache
		for (const path of Object.keys(cache.translators)) {
			if (!validPaths.has(path)) {
				delete cache.translators[path];
			}
		}
		for (const path of Object.keys(cache.headers)) {
			if (!validPaths.has(path)) {
				delete cache.headers[path];
			}
		}

		cache.treeFiles = treeFiles;
		cache.indexFetchedAt = now;
		if (typeof data?.sha === "string" && data.sha.trim()) {
			cache.commitSha = data.sha.trim();
		}

		await this.saveCache(cache);
		return cache;
	}

	/**
	 * Fetch a single `.js` translator file from `raw.githubusercontent.com`,
	 * parse its leading JSON header (without `eval()`), and store it in local cache.
	 */
	async downloadTranslator(
		entry: TranslatorTreeEntry,
		existingCache?: TranslatorCache,
	): Promise<CachedTranslatorEntry | null> {
		const cache = existingCache ?? (await this.loadCache());
		const ref = cache.commitSha || this.branch;
		const encodedPath = entry.path
			.split("/")
			.map((segment) => encodeURIComponent(segment))
			.join("/");
		const rawUrl = `https://raw.githubusercontent.com/${this.repo}/${encodeURIComponent(ref)}/${encodedPath}`;

		const res = await this.fetchFn(rawUrl, { method: "GET" });
		if (!res.ok) {
			return null;
		}

		const source = await res.text();
		const header = parseTranslatorHeader(source);
		if (!header) {
			return null;
		}

		const cachedEntry: CachedTranslatorEntry = {
			path: entry.path,
			sha: entry.sha,
			header,
			source,
			cachedAt: this.nowFn(),
			byteLength: utf8ByteLength(source),
		};

		cache.headers[entry.path] = header;
		cache.translators[entry.path] = cachedEntry;
		await this.saveCache(cache);
		return cachedEntry;
	}

	/**
	 * Refresh the lightweight catalog index, update any already-cached translator
	 * files whose blob SHA changed, and optionally download all files when
	 * `downloadAll` is explicitly requested.
	 */
	async syncCatalog(opts: SyncCatalogOptions = {}): Promise<TranslatorCatalogStatus> {
		const cache = await this.refreshIndex({ force: opts.force ?? true });
		const byPath = new Map(cache.treeFiles.map((entry) => [entry.path, entry]));

		const toFetch: TranslatorTreeEntry[] = [];
		if (opts.downloadAll) {
			for (const entry of cache.treeFiles) {
				const existing = cache.translators[entry.path];
				if (!existing || existing.sha !== entry.sha) {
					toFetch.push(entry);
				}
			}
		} else {
			for (const [path, cached] of Object.entries(cache.translators)) {
				const upstream = byPath.get(path);
				if (upstream && upstream.sha !== cached.sha) {
					toFetch.push(upstream);
				}
			}
		}

		const concurrency = Math.max(1, Math.min(opts.concurrency ?? 6, 12));
		for (let i = 0; i < toFetch.length; i += concurrency) {
			const batch = toFetch.slice(i, i + concurrency);
			await Promise.all(
				batch.map(async (entry) => {
					try {
						await this.downloadTranslator(entry, cache);
					} catch {
						// Ignore individual translator fetch failures during batch sync.
					}
				}),
			);
		}

		await this.saveCache(cache);
		return computeTranslatorStatus(cache, this.nowFn(), this.indexTtlMs);
	}

	/**
	 * Find and cache the highest-priority matching Zotero translator for `url`.
	 *
	 * Strictly respects opt-in: when `opts.allowDownload` is `false`, this method
	 * NEVER performs any network requests and returns `null`.
	 */
	async resolveForUrl(
		url: string,
		opts: ResolveForUrlOptions,
	): Promise<CachedTranslatorEntry | null> {
		if (!opts.allowDownload || !url) {
			return null;
		}

		const cache = await this.refreshIndex({ force: opts.forceRefresh });
		const treeByPath = new Map(cache.treeFiles.map((e) => [e.path, e]));

		// 1. Check already-indexed headers first (zero extra network requests when cached).
		const headerEntries = Object.entries(cache.headers);
		if (headerEntries.length > 0) {
			const pathById = new Map<string, string>();
			const allHeaders: TranslatorHeader[] = [];
			for (const [path, header] of headerEntries) {
				pathById.set(header.translatorID, path);
				allHeaders.push(header);
			}

			const matchedHeaders = matchTranslatorsForUrl(url, allHeaders, { webOnly: true });
			for (const header of matchedHeaders) {
				const path = pathById.get(header.translatorID);
				if (!path) continue;
				const upstream = treeByPath.get(path);
				const cached = cache.translators[path];
				if (cached && (!upstream || cached.sha === upstream.sha)) {
					return cached;
				}
				if (upstream) {
					const downloaded = await this.downloadTranslator(upstream, cache);
					if (downloaded) return downloaded;
				}
			}
		}

		// 2. On-demand fetch only top candidate `.js` files from the lightweight file tree.
		const candidates = findCandidateTreeFilesForUrl(
			url,
			cache.treeFiles,
			this.maxCandidateFetches,
		).filter((entry) => !cache.headers[entry.path]);

		const matchedEntries: CachedTranslatorEntry[] = [];
		for (const candidate of candidates) {
			const ref = cache.commitSha || this.branch;
			const encodedPath = candidate.path
				.split("/")
				.map((segment) => encodeURIComponent(segment))
				.join("/");
			const rawUrl = `https://raw.githubusercontent.com/${this.repo}/${encodeURIComponent(ref)}/${encodedPath}`;

			let res: Response;
			try {
				res = await this.fetchFn(rawUrl, { method: "GET" });
			} catch {
				continue;
			}
			if (!res.ok) continue;

			const source = await res.text();
			const header = parseTranslatorHeader(source);
			if (!header) continue;

			// Always index parsed header so we avoid refetching non-matching candidates.
			cache.headers[candidate.path] = header;

			if (
				(header.translatorType & TRANSLATOR_TYPE_WEB) !== 0 &&
				safeMatchesTarget(url, header.target)
			) {
				matchedEntries.push({
					path: candidate.path,
					sha: candidate.sha,
					header,
					source,
					cachedAt: this.nowFn(),
					byteLength: utf8ByteLength(source),
				});
			}
		}

		if (matchedEntries.length === 0) {
			await this.saveCache(cache);
			return null;
		}

		matchedEntries.sort((a, b) => {
			if (a.header.priority !== b.header.priority) {
				return a.header.priority - b.header.priority;
			}
			return a.header.label.localeCompare(b.header.label, undefined, {
				sensitivity: "base",
			});
		});

		const winner = matchedEntries[0]!;
		cache.translators[winner.path] = winner;
		await this.saveCache(cache);
		return winner;
	}

	/**
	 * Execute a cached translator via the injected or globally registered
	 * QuickJS-WASM runner hook. Returns `null` if no JS sandbox runtime is plugged in.
	 */
	async executeIfAvailable(
		context: TranslatorExecutionContext,
	): Promise<TranslatorExecutionResult | null> {
		const runner = this.runTranslatorJsOverride ?? registeredJsRunner;
		if (!runner) return null;
		return await runner(context);
	}
}

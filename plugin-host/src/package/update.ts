// Update checks. The update manifest has the shape of Zotero's updates.json with an `applications.zinc` key:
//   { "addons": { "<id>": { "updates": [ { "version", "update_link", "update_hash": "sha256:...", "notes_url"?, "applications": { "zinc": { "strict_min_version" } } } ] } } }
// `update_url` and `update_link` must be https, and `update_hash` is required (lifecycle.md 2.3).
import type { PluginManifest } from "../manifest";
import { semverCompare } from "./semver";
import { sha256Hex } from "./hash";
import { fetchPinned, isLoopbackOrUnspecified, isOwnAddress, isPrivateAddress, NetBlockedError, normalizeHost, resolveAddresses } from "../../../core/src/translate/netguard";

export interface UpdateCandidate {
	version: string;
	link: string;
	/** Lower-case hex SHA-256 of the package. */
	sha256: string;
	notesUrl?: string;
}

export interface UpdateResponse {
	ok: boolean;
	status: number;
	json(): Promise<unknown>;
	arrayBuffer(): Promise<ArrayBuffer>;
	/** When present the package is streamed and aborted past the cap, instead of buffered whole. */
	body?: ReadableStream<Uint8Array> | null;
	headers?: { get(name: string): string | null };
}

export interface UpdateOptions {
	zincVersion: string;
	fetch?: (url: string, init?: { signal?: AbortSignal }) => Promise<UpdateResponse>;
	timeoutMs?: number;
}

const MAX_PACKAGE_BYTES = 256 * 1024 * 1024;

export class UpdateError extends Error {}

const MAX_HOPS = 5;

/**
 * The default fetch for update checks: https only, every hop's host resolved, refused when it is private, loopback or this machine,
 * connected through the checked address (no second DNS lookup), and redirects followed by hand so each hop is checked again.
 */
export async function guardedUpdateFetch(url: string, init?: { signal?: AbortSignal }): Promise<UpdateResponse> {
	let cur = new URL(url);
	for (let hop = 0; hop <= MAX_HOPS; hop++) {
		if (cur.protocol !== "https:") throw new UpdateError("update requests must be https");
		if (cur.username || cur.password) throw new UpdateError("credentials in an update URL are not allowed");
		let addrs: string[];
		try {
			addrs = await resolveAddresses(normalizeHost(cur.hostname));
		} catch (e) {
			if (e instanceof NetBlockedError) throw new UpdateError(e.message);
			throw e;
		}
		for (const a of addrs) {
			if (isPrivateAddress(a) || isLoopbackOrUnspecified(a) || isOwnAddress(a)) throw new UpdateError(`${cur.hostname} resolves to a private address`);
		}
		const res = await fetchPinned(cur, addrs, { redirect: "manual", signal: init?.signal, headers: { "User-Agent": "Zinc/0.1" } });
		if (res.status >= 300 && res.status < 400 && res.headers.get("location")) {
			await res.body?.cancel().catch(() => {});
			cur = new URL(res.headers.get("location")!, cur);
			continue;
		}
		return res as unknown as UpdateResponse;
	}
	throw new UpdateError("too many redirects");
}

/** The newest update that is above the installed version and runs on this Zinc, or undefined. */
export async function checkForUpdate(m: PluginManifest, o: UpdateOptions): Promise<UpdateCandidate | undefined> {
	const url = (m as { update_url?: string }).update_url;
	if (!url) return undefined;
	if (!url.startsWith("https://")) throw new UpdateError("update_url must be https");
	const doFetch = o.fetch ?? guardedUpdateFetch;
	const res = await doFetch(url, { signal: AbortSignal.timeout(o.timeoutMs ?? 15_000) });
	if (!res.ok) throw new UpdateError(`update manifest: HTTP ${res.status}`);
	const body = (await res.json()) as { addons?: Record<string, { updates?: Array<Record<string, any>> }> };
	const updates = body?.addons?.[m.id]?.updates;
	if (!Array.isArray(updates)) return undefined;
	let best: UpdateCandidate | undefined;
	for (const u of updates) {
		if (typeof u?.version !== "string" || typeof u.update_link !== "string" || typeof u.update_hash !== "string") continue;
		if (!u.update_link.startsWith("https://")) continue;
		const hash = /^sha256:([0-9a-fA-F]{64})$/.exec(u.update_hash);
		if (!hash) continue;
		const min = u.applications?.zinc?.strict_min_version;
		if (typeof min === "string" && semverCompare(o.zincVersion, min) < 0) continue;
		if (semverCompare(u.version, m.version) <= 0) continue;
		if (best && semverCompare(u.version, best.version) <= 0) continue;
		best = { version: u.version, link: u.update_link, sha256: hash[1].toLowerCase(), notesUrl: typeof u.notes_url === "string" ? u.notes_url : undefined };
	}
	return best;
}

/** Downloads the package of an update and checks its hash. Never installs it. */
export async function downloadUpdate(c: UpdateCandidate, o: UpdateOptions): Promise<Uint8Array> {
	if (!c.link.startsWith("https://")) throw new UpdateError("update_link must be https");
	const doFetch = o.fetch ?? guardedUpdateFetch;
	const res = await doFetch(c.link, { signal: AbortSignal.timeout(o.timeoutMs ?? 120_000) });
	if (!res.ok) throw new UpdateError(`download: HTTP ${res.status}`);
	const declared = Number(res.headers?.get("content-length") ?? NaN);
	if (Number.isFinite(declared) && declared > MAX_PACKAGE_BYTES) throw new UpdateError("update package is too large");
	let bytes: Uint8Array;
	if (res.body) {
		const reader = res.body.getReader();
		const chunks: Uint8Array[] = [];
		let total = 0;
		for (;;) {
			const { done, value } = await reader.read();
			if (done) break;
			total += value.byteLength;
			if (total > MAX_PACKAGE_BYTES) {
				await reader.cancel().catch(() => {});
				throw new UpdateError("update package is too large");
			}
			chunks.push(value);
		}
		bytes = new Uint8Array(total);
		let off = 0;
		for (const ch of chunks) (bytes.set(ch, off), (off += ch.byteLength));
	} else {
		bytes = new Uint8Array(await res.arrayBuffer());
		if (bytes.length > MAX_PACKAGE_BYTES) throw new UpdateError("update package is too large");
	}
	if (sha256Hex(bytes) !== c.sha256) throw new UpdateError("update package does not match update_hash");
	return bytes;
}

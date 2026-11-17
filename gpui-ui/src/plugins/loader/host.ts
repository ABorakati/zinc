// The PluginHostServices implementation: prefs, Fluent, URI resolution (rootURI / resource:// / chrome://), scratch folders, logging.
// Loader-only extras (chrome registration, module stubs, plugin bookkeeping) live in HostInternals, looked up with hostInternals().
import { existsSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import type { CreatePluginHost, LoadedPlugin, PluginHostServices, PluginWindow } from "../contract";
import { createL10n } from "./l10n";
import { defaultWorkDir, fileURIToPath, isInside } from "./paths";
import { createPrefStore } from "./prefs";

export interface HostInternals {
	workDir: string;
	/** where .xpi files are unpacked: <workDir>/unpacked/<id> */
	unpackedRoot: string;
	tmpDir: string;
	/** maps `chrome://<pkg>/<kind>/` (kind: content | locale | skin) and `resource://<name>/` to folders; returns an undo */
	registerChrome(kind: string, pkg: string, dirOrURI: string): () => void;
	registerResource(name: string, dirOrURI: string): () => void;
	/** modules ChromeUtils.importESModule can return (the zotero/ layer or the app adds richer ones) */
	registerModule(url: string, exports: object): void;
	modules: Map<string, object>;
	/** every registered locale folder holding `file`, preferred locale first (MozXULElement.insertFTLIfNeeded) */
	findFtl(file: string): string[];
	addPlugin(p: LoadedPlugin): void;
	removePlugin(id: string): void;
	setMainWindow(w: PluginWindow | null): void;
	firePluginShutdown(id: string): void;
}

const internals = new WeakMap<PluginHostServices, HostInternals>();

export function hostInternals(host: PluginHostServices): HostInternals {
	const i = internals.get(host);
	if (!i) throw new Error("not a host created by createPluginHost");
	return i;
}

/** plugin code reaches the network only through host.fetch: http(s) only, never the user's own apps' loopback ports */
const BLOCKED_PORTS = new Set(["23119", "23120"]);
const guardedFetch: PluginHostServices["fetch"] = (url, init) => {
	const u = new URL(url);
	if (u.protocol !== "http:" && u.protocol !== "https:") return Promise.reject(new Error(`blocked URL scheme: ${u.protocol}`));
	if (BLOCKED_PORTS.has(u.port)) return Promise.reject(new Error(`blocked port: ${u.port}`));
	return fetch(url, init);
};

export const createPluginHost: CreatePluginHost = (opts) => {
	const workDir = opts.workDir ?? defaultWorkDir();
	const dataDir = join(workDir, "data");
	const profileDir = join(workDir, "profile");
	const tmpDir = join(workDir, "tmp");
	const unpackedRoot = join(workDir, "unpacked");
	for (const d of [dataDir, profileDir, tmpDir, unpackedRoot]) mkdirSync(d, { recursive: true });

	const prefs = createPrefStore(join(workDir, "prefs.json"));
	const l10n = createL10n();
	const plugins = new Map<string, LoadedPlugin>();
	const chrome = new Map<string, string[]>(); // "<kind>/<pkg>" and "resource/<name>" -> folders
	const modules = new Map<string, object>();
	const shutdownCbs = new Set<(id: string) => void>();
	let mainWindow: PluginWindow | null = null;
	const log: PluginHostServices["log"] =
		opts.log ??
		((level, message, pluginId) => {
			const line = `[plugin${pluginId ? ` ${pluginId}` : ""}] ${message}`;
			if (level === "error") console.error(line);
			else if (level === "warn") console.warn(line);
			else if (level !== "debug") console.log(line);
		});

	/** a registered folder must sit under the work dir: plugin code cannot map chrome:// onto arbitrary disk */
	const toDir = (dirOrURI: string): string | null => {
		const p = dirOrURI.startsWith("file://") ? fileURIToPath(dirOrURI) : dirOrURI;
		return p && isInside(p, workDir) ? p : null;
	};
	const register = (key: string, dirOrURI: string) => {
		const dir = toDir(dirOrURI);
		if (!dir) {
			log("warn", `ignored chrome registration outside the plugin folder: ${dirOrURI}`);
			return () => {};
		}
		chrome.set(key, [...(chrome.get(key) ?? []), dir]);
		return () => {
			const left = (chrome.get(key) ?? []).filter((d) => d !== dir);
			if (left.length) chrome.set(key, left);
			else chrome.delete(key);
		};
	};

	const inFolders = (folders: string[] | undefined, rest: string): string | null => {
		for (const base of folders ?? []) {
			const p = join(base, decodeURIComponent(rest));
			if (isInside(p, base) && existsSync(p)) return p;
		}
		return null;
	};

	const resolveURI: PluginHostServices["resolveURI"] = (uri) => {
		const clean = uri.split(/[?#]/)[0]!;
		if (clean.startsWith("file://")) {
			const p = fileURIToPath(clean);
			return p && isInside(p, workDir) ? p : null;
		}
		const m = /^(chrome|resource):\/\/([^/]+)\/?(.*)$/.exec(clean);
		if (!m) return null;
		const [, scheme, name, rest] = m as unknown as [string, string, string, string];
		if (scheme === "resource") return inFolders(chrome.get(`resource/${name}`), rest);
		const [kind, ...tail] = rest.split("/");
		return inFolders(chrome.get(`${kind}/${name}`), tail.join("/"));
	};

	const host: PluginHostServices = {
		request: opts.request,
		fetch: opts.fetch ?? guardedFetch,
		prefs,
		l10n,
		ui: opts.ui,
		dataDir,
		profileDir,
		log,
		resolveURI,
		getMainWindow: () => mainWindow,
		plugins: () => [...plugins.values()],
		onPluginShutdown(cb) {
			shutdownCbs.add(cb);
			return () => void shutdownCbs.delete(cb);
		},
	};

	internals.set(host, {
		workDir,
		unpackedRoot,
		tmpDir,
		registerChrome: (kind, pkg, dir) => register(`${kind}/${pkg}`, dir),
		registerResource: (name, dir) => register(`resource/${name}`, dir),
		registerModule: (url, exports) => void modules.set(url, exports),
		modules,
		findFtl(file) {
			const found: string[] = [];
			for (const [key, dirs] of chrome) {
				if (!key.startsWith("locale/")) continue;
				for (const d of dirs) {
					const p = join(d, file);
					if (existsSync(p)) found.push(p);
				}
			}
			return found.sort((a, b) => Number(b.includes("en-US")) - Number(a.includes("en-US")));
		},
		addPlugin: (p) => void plugins.set(p.id, p),
		removePlugin: (id) => void plugins.delete(id),
		setMainWindow: (w) => void (mainWindow = w),
		firePluginShutdown(id) {
			for (const cb of [...shutdownCbs]) {
				try {
					cb(id);
				} catch (e) {
					log("error", `shutdown observer failed: ${e}`, id);
				}
			}
		},
	});
	return host;
};

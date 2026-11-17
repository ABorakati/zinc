// Test helpers: a PluginHostServices whose `request` is the REAL core (handleApi) on a throwaway database created under
// os.tmpdir()/zn-plugins (never the user's library). Not imported by app code.
import { mkdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { LoadedPlugin, PluginHostServices, PluginPrefStore, PrefValue } from "../contract";

export function memPrefs(): PluginPrefStore & { data: Map<string, PrefValue> } {
	const data = new Map<string, PrefValue>();
	const defaults = new Map<string, PrefValue>();
	const obs: { prefix: string; cb: (n: string) => void }[] = [];
	const fire = (n: string) => obs.filter((o) => n.startsWith(o.prefix)).forEach((o) => o.cb(n));
	return {
		data,
		get: (n) => data.get(n) ?? defaults.get(n),
		set(n, v) {
			data.set(n, v);
			fire(n);
		},
		clear(n) {
			data.delete(n);
			fire(n);
		},
		setDefault: (n, v) => void defaults.set(n, v),
		observe(prefix, cb) {
			const o = { prefix, cb };
			obs.push(o);
			return () => void obs.splice(obs.indexOf(o), 1);
		},
	};
}

export interface TestHost {
	host: PluginHostServices;
	logs: { level: string; message: string }[];
	notes: string[];
	workDir: string;
	prefs: ReturnType<typeof memPrefs>;
	plugins: LoadedPlugin[];
	/** direct access to the throwaway core for assertions */
	api<T = any>(method: string, path: string, body?: unknown): Promise<T>;
	close(): void;
}

export async function makeTestHost(opts: { fetch?: PluginHostServices["fetch"] } = {}): Promise<TestHost> {
	const workDir = join(tmpdir(), "zn-plugins", `test-zotero-${process.pid}-${Math.random().toString(36).slice(2, 8)}`);
	mkdirSync(join(workDir, "data"), { recursive: true });
	mkdirSync(join(workDir, "profile"), { recursive: true });
	// literal specifiers (a bundler can follow them) typed as string so `bun check` does not pull the core's sources in
	const dbMod = (await import("../../../../core/src/db" as string)) as { openDb(p: string): any };
	const apiMod = (await import("../../../../core/src/api" as string)) as { handleApi(r: Request, db: any): Promise<Response | null> };
	const db = dbMod.openDb(join(workDir, "library.sqlite"));
	const api = async (method: string, path: string, body?: unknown) => {
		const res = await apiMod.handleApi(
			new Request("http://127.0.0.1/api" + path, {
				method,
				headers: body !== undefined ? { "Content-Type": "application/json" } : undefined,
				body: body !== undefined ? JSON.stringify(body) : undefined,
			}),
			db,
		);
		if (!res) throw Object.assign(new Error("no route"), { status: 404 });
		const text = await res.text();
		const json = text ? JSON.parse(text) : {};
		if (!res.ok) throw Object.assign(new Error(json.error ?? res.statusText), { status: res.status });
		return json;
	};
	const logs: TestHost["logs"] = [];
	const notes: string[] = [];
	const prefs = memPrefs();
	const plugins: LoadedPlugin[] = [];
	const host: PluginHostServices = {
		request: api as PluginHostServices["request"],
		fetch: opts.fetch ?? ((u, i) => fetch(u, i)),
		prefs,
		l10n: { addFiles() {}, format: () => null },
		ui: {
			selectedItemKeys: () => [],
			selectedCollectionKey: () => null,
			libraryId: () => 1,
			selectItem() {},
			openUrl() {},
			notify: (m) => void notes.push(m),
		},
		dataDir: join(workDir, "data"),
		profileDir: join(workDir, "profile"),
		log: (level, message) => void logs.push({ level, message }),
		resolveURI: () => null,
		getMainWindow: () => null,
		plugins: () => plugins,
		onPluginShutdown: () => () => {},
	};
	return {
		host,
		logs,
		notes,
		workDir,
		prefs,
		plugins,
		api,
		close() {
			try {
				db.close();
			} catch {}
			rmSync(workDir, { recursive: true, force: true });
		},
	};
}

// The shared preference store: defaults in memory (from prefs.js), user values persisted to <workDir>/prefs.json.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import type { PluginPrefStore, PrefValue } from "../contract";

export function createPrefStore(file: string | null): PluginPrefStore {
	const defaults = new Map<string, PrefValue>();
	let user: Record<string, PrefValue> = {};
	if (file) {
		try {
			user = JSON.parse(readFileSync(file, "utf8"));
		} catch {
			user = {}; // missing or corrupt: start clean
		}
	}
	const observers = new Set<{ prefix: string; cb: (name: string) => void }>();
	const save = () => {
		if (!file) return;
		try {
			mkdirSync(dirname(file), { recursive: true });
			writeFileSync(file, JSON.stringify(user, null, "\t"));
		} catch {
			// persistence is best effort; the in-memory value still applies
		}
	};
	const fire = (name: string) => {
		for (const o of [...observers]) if (name.startsWith(o.prefix)) o.cb(name);
	};
	return {
		get: (name) => (Object.hasOwn(user, name) ? user[name] : defaults.get(name)),
		set(name, value) {
			user[name] = value;
			save();
			fire(name);
		},
		clear(name) {
			if (!Object.hasOwn(user, name)) return;
			delete user[name];
			save();
			fire(name);
		},
		setDefault(name, value) {
			defaults.set(name, value);
		},
		observe(prefix, cb) {
			const o = { prefix, cb };
			observers.add(o);
			return () => void observers.delete(o);
		},
	};
}

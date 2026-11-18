// The console API plugins call (zotero-plugin-toolkit uses group/groupEnd/table/time too), routed to one log function: the sandbox's
// console, Console.sys.mjs and the main window's console all use it.
import { inspect } from "node:util";

/** `untrusted`: the values come from plugin code, so an object's own [util.inspect.custom] must not run (it would get the host's inspect) */
export const fmt = (args: unknown[], untrusted = false) =>
	args.map((a) => (typeof a === "string" ? a : inspect(a, { depth: 3, breakLength: 120, customInspect: !untrusted }))).join(" ");

/** `prep` turns a value that came through the plugin membrane back into the object itself, so inspect shows it (not a proxy's shadow) */
export function createConsole(log: (level: "debug" | "info" | "warn" | "error", message: string) => void, prep?: (v: unknown) => unknown) {
	const show = (a: unknown[]) => (prep ? fmt(a.map(prep), true) : fmt(a));
	const at =
		(level: "debug" | "info" | "warn" | "error") =>
		(...a: unknown[]) =>
			log(level, show(a));
	const timers = new Map<string, number>();
	const counts = new Map<string, number>();
	const elapsed = (label: string) => (performance.now() - (timers.get(label) ?? performance.now())).toFixed(1);
	return {
		log: at("info"),
		info: at("info"),
		warn: at("warn"),
		error: at("error"),
		debug: at("debug"),
		trace: at("debug"),
		dir: at("debug"),
		dirxml: at("debug"),
		table: at("debug"),
		group: at("debug"),
		groupCollapsed: at("debug"),
		groupEnd() {},
		assert(cond: unknown, ...a: unknown[]) {
			if (!cond) log("error", `Assertion failed: ${show(a)}`);
		},
		count(label = "default") {
			const n = (counts.get(label) ?? 0) + 1;
			counts.set(label, n);
			log("debug", `${label}: ${n}`);
		},
		countReset: (label = "default") => void counts.delete(label),
		time: (label = "default") => void timers.set(label, performance.now()),
		timeLog: (label = "default", ...a: unknown[]) => log("debug", `${label}: ${elapsed(label)} ms ${show(a)}`),
		timeEnd(label = "default") {
			log("debug", `${label}: ${elapsed(label)} ms`);
			timers.delete(label);
		},
	};
}

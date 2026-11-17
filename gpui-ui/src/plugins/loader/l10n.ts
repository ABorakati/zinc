// Fluent registry behind document.l10n / data-l10n-id: one FluentBundle per (locale), fed by the .ftl files plugins register.
import { readFileSync } from "node:fs";
import { basename, dirname } from "node:path";
import { FluentBundle, FluentResource } from "@fluent/bundle";
import type { PluginL10n } from "../contract";

const PREFERRED = "en-US";

/** locale/<lang>/x.ftl -> "<lang>"; anything else counts as the preferred locale */
const localeOf = (p: string) => (basename(dirname(dirname(p))) === "locale" ? basename(dirname(p)) : PREFERRED);

export function createL10n(): PluginL10n {
	const bundles = new Map<string, FluentBundle>();
	const added = new Set<string>();
	const bundleFor = (loc: string) => {
		let b = bundles.get(loc);
		if (!b) bundles.set(loc, (b = new FluentBundle(loc, { useIsolating: false })));
		return b;
	};
	return {
		addFiles(_pluginId, paths) {
			for (const p of paths) {
				if (added.has(p)) continue;
				added.add(p);
				let src: string;
				try {
					src = readFileSync(p, "utf8");
				} catch {
					continue;
				}
				// allowOverrides: a later file wins instead of reporting duplicate ids
				bundleFor(localeOf(p)).addResource(new FluentResource(src), { allowOverrides: true });
			}
		},
		format(id, args) {
			// preferred locale first, then the rest in registration order
			const order = [...bundles.entries()].sort(([a], [b]) => Number(b === PREFERRED) - Number(a === PREFERRED));
			for (const [, b] of order) {
				const msg = b.getMessage(id);
				if (!msg) continue;
				const errors: Error[] = [];
				const fmt = (p: NonNullable<typeof msg.value>) => b.formatPattern(p, args as never, errors);
				const attributes: Record<string, string> = {};
				for (const [k, v] of Object.entries(msg.attributes)) attributes[k] = fmt(v);
				return { value: msg.value ? fmt(msg.value) : null, attributes };
			}
			return null;
		},
	};
}

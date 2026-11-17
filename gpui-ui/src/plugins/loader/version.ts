// Mozilla-style version comparison, enough for strict_min_version / strict_max_version ("7.1.*", "10.999.999").
import type { PluginManifest } from "../contract";

/** "*" sorts above every number, as in Mozilla's version comparator */
function parts(v: string): number[] {
	return v.split(".").map((p) => (p === "*" ? Number.POSITIVE_INFINITY : Number.parseInt(p, 10) || 0));
}

export function compareVersions(a: string, b: string): number {
	const x = parts(a);
	const y = parts(b);
	for (let i = 0; i < Math.max(x.length, y.length); i++) {
		const d = (x[i] ?? 0) - (y[i] ?? 0);
		if (d !== 0 && !Number.isNaN(d)) return d < 0 ? -1 : 1;
	}
	return 0;
}

export function zoteroSection(m: PluginManifest) {
	return m.applications?.zotero ?? m.browser_specific_settings?.zotero;
}

/** null when `version` is inside the manifest's range, else the reason it is not */
export function incompatibility(m: PluginManifest, version: string): string | null {
	const z = zoteroSection(m);
	if (z?.strict_min_version && compareVersions(version, z.strict_min_version) < 0)
		return `requires Zotero >= ${z.strict_min_version} (this is ${version})`;
	if (z?.strict_max_version && compareVersions(version, z.strict_max_version) > 0)
		return `requires Zotero <= ${z.strict_max_version} (this is ${version})`;
	return null;
}

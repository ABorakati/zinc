// Moved to core/src/cite/docfields.ts so the core (Word integration endpoints) and the add-in share one copy.
import type { Run as CoreRun } from "../../../core/src/cite/docfields";

export * from "../../../core/src/cite/docfields";

/** A piece of result text with its character formatting (extends core Run with dashed underline for delayed updates). */
export interface Run extends CoreRun {
	/** Dashed underline shown on unrefreshed citations in delayed-update mode (Zotero's \uldash). */
	uld?: 1;
}

/** Zotero's RTF marker stored in formattedCitation for delayed (not yet refreshed) citations. */
export const DELAYED_RTF_PREFIX = "\\uldash";

/** Wrap a citation's RTF string the way Zotero's writeDelayedCitation does (`\uldash{...}`). */
export function wrapDelayedRtf(rtf: string): string {
	return `${DELAYED_RTF_PREFIX}{${rtf}}`;
}

/** True when a citation's stored formattedCitation carries Zotero's delayed-update dashed-underline marker. */
export function isDelayedFormatted(formattedCitation: string | undefined): boolean {
	return !!formattedCitation && formattedCitation.includes(DELAYED_RTF_PREFIX);
}

/** Mark every run with a dashed underline (for delayed-update preview writes). */
export function markRunsDelayed(runs: Run[]): Run[] {
	return runs.map((r) => ({ ...r, uld: 1 as const }));
}

/**
 * Deep structural equality for JSON values (citation field data, embedded CSL itemData, bibliography data):
 * ignores object key order and undefined properties (which JSON.stringify omits), while preserving array order
 * and exact primitive types. Used so harmless key-order differences (e.g. Zotero-authored itemData vs Zinc's
 * libraryItemToCsl) do not trigger needless Word field-code rewrites.
 */
export function jsonEqual(a: unknown, b: unknown): boolean {
	if (a === b) return true;
	if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return false;
	const aArr = Array.isArray(a);
	const bArr = Array.isArray(b);
	if (aArr || bArr) {
		if (!aArr || !bArr || (a as unknown[]).length !== (b as unknown[]).length) return false;
		const aa = a as unknown[];
		const ba = b as unknown[];
		for (let i = 0; i < aa.length; i++) if (!jsonEqual(aa[i], ba[i])) return false;
		return true;
	}
	const ao = a as Record<string, unknown>;
	const bo = b as Record<string, unknown>;
	let aCount = 0;
	for (const k in ao) {
		if (!Object.prototype.hasOwnProperty.call(ao, k)) continue;
		const av = ao[k];
		if (av === undefined) continue;
		aCount++;
		if (!Object.prototype.hasOwnProperty.call(bo, k)) return false;
		const bv = bo[k];
		if (bv === undefined || !jsonEqual(av, bv)) return false;
	}
	let bCount = 0;
	for (const k in bo) {
		if (Object.prototype.hasOwnProperty.call(bo, k) && bo[k] !== undefined) bCount++;
	}
	return aCount === bCount;
}

/** Normalize line endings when comparing Word field result text (\r) against formatted plain text (\n or \r). */
export function normFieldText(s: string): string {
	return s.split("\r\n").join("\n").split("\r").join("\n");
}

// Style resolution, locale normalization, and shared types/helpers for whole-document citation formatting
// (Word/LibreOffice/Office.js add-ins and the website Word demo). Formatting itself runs in Rust via citeproc-rs
// (through Zinc's document API or the zn-cite-runtime WASM module); no citeproc-js npm dependency is required.
import type { ZoteroItemData } from "../api-types";
import { itemToCsl } from "./csl";
import type { CslItem, Run } from "./docfields";

/** The two host calls style/locale loaders expose. */
export interface StyleSource {
	styleXml(id: string): Promise<string>;
	localeXml(lang: string): Promise<string | null>;
}

export interface ResolvedStyle {
	xml: string;
	defaultLocale?: string;
	xclass: "note" | "in-text";
	title: string;
	hasBibliography: boolean;
}

/** CSL base-language to default regional tag mapping (matches CSL / citeproc-rs). */
const LANG_BASES: Record<string, string> = {
	af: "af-ZA",
	ar: "ar",
	bg: "bg-BG",
	ca: "ca-AD",
	cs: "cs-CZ",
	cy: "cy-GB",
	da: "da-DK",
	de: "de-DE",
	el: "el-GR",
	en: "en-US",
	es: "es-ES",
	et: "et-EE",
	eu: "eu",
	fa: "fa-IR",
	fi: "fi-FI",
	fr: "fr-FR",
	he: "he-IL",
	hi: "hi-IN",
	hr: "hr-HR",
	hu: "hu-HU",
	id: "id-ID",
	is: "is-IS",
	it: "it-IT",
	ja: "ja-JP",
	km: "km-KH",
	ko: "ko-KR",
	la: "la",
	lt: "lt-LT",
	lv: "lv-LV",
	mn: "mn-MN",
	nb: "nb-NO",
	nl: "nl-NL",
	nn: "nn-NO",
	pl: "pl-PL",
	pt: "pt-PT",
	ro: "ro-RO",
	ru: "ru-RU",
	sk: "sk-SK",
	sl: "sl-SI",
	sr: "sr-RS",
	sv: "sv-SE",
	th: "th-TH",
	tr: "tr-TR",
	uk: "uk-UA",
	vi: "vi-VN",
	zh: "zh-CN",
};

/** Fetch a style; a dependent style resolves to its independent parent with the dependent's locale. */
export async function resolveStyle(src: StyleSource, id: string, depth = 0): Promise<ResolvedStyle> {
	const xml = await src.styleXml(id);
	const parent = /<link\b[^>]*\brel="independent-parent"[^>]*>/.exec(xml);
	const title = decodeXml(/<info>[\s\S]*?<title[^>]*>([\s\S]*?)<\/title>/.exec(xml)?.[1]?.trim() ?? id);
	if (!parent) {
		return {
			xml,
			defaultLocale: /<style\b[^>]*\bdefault-locale="([^"]+)"/.exec(xml)?.[1],
			xclass: /<style\b[^>]*\bclass="note"/.test(xml) ? "note" : "in-text",
			title,
			hasBibliography: /<bibliography[\s>]/.test(xml),
		};
	}
	if (depth > 2) throw new Error(`style "${id}": too many parent levels`);
	const href = /\bhref="([^"]+)"/.exec(parent[0])?.[1] ?? "";
	const pid = href.replace(/\/+$/, "").split("/").pop() ?? "";
	if (!pid) throw new Error(`style "${id}" has an unreadable independent-parent link`);
	const resolved = await resolveStyle(src, pid, depth + 1);
	const depLocale = /<style\b[^>]*\bdefault-locale="([^"]+)"/.exec(xml)?.[1];
	return { ...resolved, defaultLocale: depLocale ?? resolved.defaultLocale, title: title || resolved.title };
}

function decodeXml(s: string): string {
	return s
		.replace(/&lt;/g, "<")
		.replace(/&gt;/g, ">")
		.replace(/&quot;/g, '"')
		.replace(/&apos;/g, "'")
		.replace(/&amp;/g, "&");
}

/** Locale to run with: explicit, else the style's default, else en-US; "de" -> "de-DE". */
export function effectiveLocale(locale: string | undefined, style: ResolvedStyle): string {
	let lang = locale || style.defaultLocale || "en-US";
	if (!lang.includes("-") && LANG_BASES[lang]) lang = LANG_BASES[lang]!;
	return lang;
}

export interface DocCitationItem {
	id: string; // CSL id of the item (library key, or an embedded-item id)
	locator?: string;
	label?: string;
	prefix?: string;
	suffix?: string;
	"suppress-author"?: boolean;
	"author-only"?: boolean;
}
export interface DocCitation {
	citationID: string;
	noteIndex: number;
	items: DocCitationItem[];
	/** keep the items in the order given instead of the style's sort order (Zotero's properties.unsorted) */
	unsorted?: boolean;
}
export interface CitationOut {
	runs: Run[];
	plain: string;
	rtf: string;
}
/** One bibliography entry as the citation engine produced it (one item, or several for a collapsed entry). */
export interface BibEntry {
	/** CSL ids of the item(s) in the entry */
	ids: string[];
	/** what the entry shows: custom text when set, else the style's formatting */
	runs: Run[];
	/** the style's own formatting of the entry */
	defaultRuns: Run[];
	/** left out of the bibliography (the "exclude" choice of the bibliography editor) */
	omitted: boolean;
	/** shows custom text (the bibliography editor's "edit entry") */
	custom: boolean;
}
/** Bibliography editor state of a document: what to leave out and what text to replace. */
export interface BibliographyEdits {
	/** CSL ids left out of the bibliography */
	omitted?: Iterable<string>;
	/** CSL id -> replacement text */
	custom?: Map<string, Run[]>;
}
export interface BibliographyOut {
	runs: Run[]; // entries separated by "\r"
	entries: string[]; // plain text per entry
	/** every entry the engine made, in order, including omitted ones (for the bibliography editor) */
	all: BibEntry[];
	hanging: boolean;
	secondFieldAlign: boolean;
	entrySpacing: number;
	/** the Bibliography paragraph style as Zotero sets it (see bibliographyStyleFormat) */
	styleFormat: BibliographyStyleFormat;
}

/**
 * The paragraph format Zotero gives a document's "Bibliography" style, in twips (1/20 pt), exactly as Zotero computes it
 * (Zotero.Cite.getBibliographyFormatParameters, chrome/content/zotero/xpcom/cite.js) and applies it once per document
 * (setBibliographyStyle in the word-processor plugins; bibliographyStyleHasBeenSet in the document preferences).
 */
export interface BibliographyStyleFormat {
	firstLineIndent: number;
	indent: number;
	lineSpacing: number;
	entrySpacing: number;
	tabStops: number[];
}

/** CSL bibliography parameters -> Zotero's Bibliography style format (port of getBibliographyFormatParameters). */
export function bibliographyStyleFormat(params: Record<string, unknown>): BibliographyStyleFormat {
	const num = (v: unknown, d: number) =>
		typeof v === "number" && Number.isFinite(v) ? v : Number.isFinite(Number(v)) && v !== null && v !== "" ? Number(v) : d;
	const f: BibliographyStyleFormat = {
		tabStops: [],
		indent: 0,
		firstLineIndent: 0,
		lineSpacing: 240 * num(params.linespacing, 1),
		entrySpacing: 240 * num(params.entryspacing, 1),
	};
	if (params.hangingindent) {
		f.indent = 720; // 720 twips = 0.5 in
		f.firstLineIndent = -720;
	} else if (params["second-field-align"]) {
		// Zotero: "works for first fields that look like [1] and 1."
		const alignAt = 24 + num(params.maxoffset, 0) * 120;
		f.firstLineIndent = -alignAt;
		if (params["second-field-align"] === "margin") f.tabStops = [0];
		else {
			f.indent = alignAt;
			f.tabStops = [alignAt];
		}
	}
	return f;
}

export interface FormatResult {
	citations: Map<string, CitationOut>;
	bibliography: BibliographyOut | null;
}

/** Library item (Zotero Web API JSON) -> CSL-JSON, with the item key as CSL id. */
export function libraryItemToCsl(data: ZoteroItemData): CslItem {
	return itemToCsl(data) as CslItem;
}

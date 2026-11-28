import type { Database } from "bun:sqlite";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

export type NativeSlice = "IO" | "BBT" | "PURE" | "EXTRACT" | "DB" | "API" | "ONNX" | "CITE";

export interface OnnxTensorPayload {
	name?: string;
	type: string;
	dims: number[];
	values: number[];
}

export interface OnnxRunResult {
	outputs: Record<string, { type: string; dims: number[]; values: number[] }>;
}

export interface NativeDbHandle {
	close(): void;
	listItemsJson(optsJson: string): string;
	listItemGroupsJson(by: string, dir: string | null | undefined, optsJson: string): string;
	itemIndex(key: string, optsJson: string): number;
	getItemDetailJson(key: string): string | null;
	listCollectionsJson(library?: number | null): string;
	listTagsJson(library?: number | null): string;
	searchJson(query: string, limit?: number | null, offset?: number | null, library?: number | null): string;
	detectDuplicatesJson(includeSummary?: boolean | null, library?: number | null): string;
	exportDbJson(reqJson: string): string;
	flushDirtyBbtKeys?(settingsJson: string, formulaVersion: string): number;
	backfillBbtKeys?(settingsJson: string, formulaVersion: string): number;
	refreshBbtKeys?(settingsJson: string, formulaVersion: string, itemKeysJson?: string | null): number;
	routeApiJson(reqJson: string): string | null;
}

export interface NativeCoreAddon {
	initSchema(
		itemTypes: {
			itemType: string;
			fields: { field: string; baseField?: string }[];
			creatorTypes: { creatorType: string; primary?: boolean }[];
		}[],
	): void;
	getSchemaJson?(): string;
	parseEndnoteXmlJson(xml: string): string;
	parseNbibJson(text: string): string;
	parseRisJson(text: string): string;
	parseModsJson(xml: string): string;
	parseZoteroRdfJson(xml: string): string;
	parseBibtexJson(text: string): string;
	parseCslJson(text: string): string;
	detectFormat(text: string): string | null;
	toLatex(input: string): string;
	exportItemsJson(format: string, itemsJson: string, optsJson?: string | null): string;
	bbtParseFormulaJson(source: string): string;
	bbtEvaluateFormulaJson(source: string, itemJson: string, settingsJson: string): string;
	bbtGenerateCitekeyJson(itemJson: string, settingsJson: string): string;
	bbtExportJson(format: string, itemsJson: string, settingsJson: string): string;
	parseBibliographyJson(text: string): string;
	parseIdentifiersJson(text: string): string;
	venueOfJson(dataJson: string, itemType?: string | null): string;
	preprintServerJson(dataJson: string): string;
	zoteroStrToMultipart(input: string, currentYear: number): string;
	compareVersions(a: string, b: string): number;
	extractPdfTextJson(bytes: Buffer | Uint8Array, maxPages?: number | null, maxChars?: number | null): string;
	extractHtmlTextJson(html: string, maxChars?: number | null): string;
	onnxRun?(
		modelPath: string,
		inputs: { name: string; type: string; dims: number[]; values: number[] }[],
		outputNames?: string[] | null,
		accelerator?: string | null,
	): OnnxRunResult;
	onnxRunAsync?(
		modelPath: string,
		inputs: { name: string; type: string; dims: number[]; values: number[] }[],
		outputNames?: string[] | null,
		accelerator?: string | null,
	): Promise<OnnxRunResult>;
	onnxCapabilitiesJson?(): string;
	onnxDetectLayoutJson?(
		engine: string,
		modelPath: string,
		bgraPixels: Buffer | Uint8Array,
		imgW: number,
		imgH: number,
		pageW: number,
		pageH: number,
		confThreshold?: number | null,
		accelerator?: string | null,
	): string;
	onnxDetectLayoutAsync?(
		engine: string,
		modelPath: string,
		bgraPixels: Buffer | Uint8Array,
		imgW: number,
		imgH: number,
		pageW: number,
		pageH: number,
		confThreshold?: number | null,
		accelerator?: string | null,
	): Promise<string>;
	onnxReleaseSessions?(): void;
	cropAndTrimBgra?(
		bgraPixels: Buffer | Uint8Array,
		imgW: number,
		imgH: number,
		cropX: number,
		cropY: number,
		cropW: number,
		cropH: number,
		trimWhite: boolean,
		margin?: number | null,
	): { width: number; height: number; pixels: Buffer };
	reconstructTableGeometricJson?(wordsJson: string): string;
	reconstructTableOnnxJson?(
		modelPath: string,
		bgraPixels: Buffer | Uint8Array,
		imgW: number,
		imgH: number,
		wordsJson: string,
		vocabJson?: string | null,
		accelerator?: string | null,
	): string;
	readPdfAnnotationsJson?(pdfBytes: Buffer | Uint8Array): string;
	writePdfAnnotationsJson?(pdfBytes: Buffer | Uint8Array, annotationsJson: string): Buffer;
	htmlToMarkdown?(html: string): string;
	markdownToHtml?(md: string): string;
	batchHtmlToMarkdownJson?(htmlsJson: string): string;
	notePlainTextAndTitleJson?(html: string): string;
	// zn-plugin-sup and the Find Full Text scraper: native ports not called from TypeScript yet
	diffPluginPermissionsJson?(reqJson: string): string;
	checkNetHostAllowed?(patternsJson: string, url: string): boolean;
	parseNdjsonFramesCount?(chunk: Buffer | Uint8Array): number;
	extractPdfCandidatesJson?(html: string, baseUrl: string): string;
	sniffResponseJson?(bytes: Buffer | Uint8Array, contentType?: string | null): string;
	hayagrivaFormatJson?(reqJson: string): string;
	hayagrivaPreviewJson?(reqJson: string): string;
	hayagrivaFormatDocJson?(reqJson: string): string;
	hayagrivaClearCache?(): void;
	NativeDb?: {
		open(path: string): NativeDbHandle;
	};
}

function loadAddon(): NativeCoreAddon | null {
	try {
		const here = dirname(fileURLToPath(import.meta.url));
		const addonPath = join(here, "..", "native", "zn_core.node");
		if (!existsSync(addonPath)) return null;
		const req = createRequire(import.meta.url);
		return req(addonPath) as NativeCoreAddon;
	} catch {
		return null;
	}
}

const addon: NativeCoreAddon | null = loadAddon();

function isDisabled(v: string | undefined): boolean {
	return v === "0" || v === "ts" || v === "false";
}

/**
 * Returns the in-process native `zn_core` addon for `slice` unless disabled globally (`ZN_NATIVE=0`)
 * or per slice (`ZN_NATIVE_<SLICE>=0|ts`).
 */
export function nativeSlice(slice: NativeSlice): NativeCoreAddon | null {
	if (!addon) return null;
	if (isDisabled(process.env.ZN_NATIVE)) return null;
	if (isDisabled(process.env[`ZN_NATIVE_${slice}`])) return null;
	return addon;
}

const nativeDbCache = new WeakMap<Database, NativeDbHandle>();
const closeHooked = new WeakSet<Database>();

/**
 * Returns a cached `NativeDbHandle` sharing the same on-disk WAL SQLite file as `db`,
 * closing automatically when `db.close()` is called. Returns `null` for `:memory:` DBs,
 * during active Bun transactions (so uncommitted writes stay visible to TS), or when disabled.
 * Throws if `db` is already closed (matching `bun:sqlite`).
 */
export function nativeDbFor(db: Database, slice: NativeSlice = "DB"): NativeDbHandle | null {
	const native = nativeSlice(slice);
	if (!native?.NativeDb) return null;
	// Accessing db.inTransaction throws when `db` is closed and avoids reading stale WAL snapshots mid-tx.
	if (db.inTransaction) return null;
	const filename = db.filename;
	if (!filename || filename === ":memory:" || !existsSync(filename)) return null;
	let handle = nativeDbCache.get(db);
	if (!handle) {
		handle = native.NativeDb.open(filename);
		nativeDbCache.set(db, handle);
		if (!closeHooked.has(db)) {
			closeHooked.add(db);
			const origClose = db.close.bind(db);
			db.close = ((throwOnError?: boolean) => {
				const h = nativeDbCache.get(db);
				if (h) {
					nativeDbCache.delete(db);
					try {
						h.close();
					} catch {}
				}
				return origClose(throwOnError);
			}) as Database["close"];
		}
	}
	return handle;
}

/** Parse `__ZN_HTTP__:<status>:<message>` errors thrown across N-API back into `{ status, message }`. */
export function parseNativeHttpError(err: unknown): { status: number; message: string } | null {
	const msg = err instanceof Error ? err.message : String(err);
	const m = /^__ZN_HTTP__:(\d{3}):([\s\S]*)$/.exec(msg);
	if (!m) return null;
	return { status: Number(m[1]), message: m[2]! };
}

// Pure-Rust PDF annotation reader and incremental-update writer backed by `zn_core.node` (`zn-pdf-annot`).
// Reads and writes ISO 32000-1 PDF annotations (Highlight, Underline, StrikeOut, Text/note, FreeText, Ink, Square/image)
// directly in-process (71x-150x faster than spawning Zotero's document-worker / PDF.js).

import { nativeSlice } from "../native";

export interface PdfAnnotationPosition {
	pageIndex: number;
	rects?: [number, number, number, number][];
	paths?: number[][];
	width?: number;
	rotation?: number;
	fontSize?: number;
}

export interface PdfAnnotation {
	id: string;
	type: string;
	text?: string;
	comment?: string;
	color?: string;
	position: PdfAnnotationPosition;
	authorName?: string;
	dateModified?: string;
	tags?: string[];
	transferable?: boolean;
}

export interface ImportedPdfAnnotations {
	annotations: PdfAnnotation[];
	pageCount: number;
	hasAnyAnnotations: boolean;
}

/**
 * Read embedded PDF annotations using the native Rust `zn-pdf-annot` parser.
 * Returns `null` when native acceleration is disabled (`ZN_NATIVE=0` / `ZN_NATIVE_EXTRACT=0`)
 * or unavailable, or throws on malformed / encrypted PDFs.
 */
export function readPdfAnnotationsNative(pdfBytes: Uint8Array | Buffer): ImportedPdfAnnotations | null {
	const native = nativeSlice("EXTRACT");
	if (!native?.readPdfAnnotationsJson) return null;
	return JSON.parse(native.readPdfAnnotationsJson(pdfBytes)) as ImportedPdfAnnotations;
}

/**
 * Embed annotations into a PDF as an ISO 32000-1 incremental update using the native Rust `zn-pdf-annot` writer.
 * Preserves the original PDF bytes byte-for-byte as a prefix.
 * Returns `null` when native acceleration is disabled or unavailable, or throws on malformed / encrypted PDFs.
 */
export function writePdfAnnotationsNative(
	pdfBytes: Uint8Array | Buffer,
	annotations: readonly Record<string, unknown>[],
): Uint8Array | null {
	const native = nativeSlice("EXTRACT");
	if (!native?.writePdfAnnotationsJson) return null;
	const out = native.writePdfAnnotationsJson(pdfBytes, JSON.stringify(annotations));
	return new Uint8Array(out.buffer, out.byteOffset, out.byteLength);
}

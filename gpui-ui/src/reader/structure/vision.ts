// Vision-based Reading Mode layout pipeline for optional downloaded ONNX models (DocLayout-YOLO, Docling Heron).
// Renders each page via native zn_pdf.dll, detects semantic layout boxes in Rust (zn-onnx / ort with DirectML/CoreML/WebGPU/CPU),
// aligns PDF text-layer words into each region, orders columns, pairs figures/tables with captions, and emits DocStructure.
import { nativeSlice } from "../../../../core/src/native";
import { PdfDoc, type TextWord } from "../pdf";
import { captionLabel } from "./convert";
import type { LayoutEngineId, OnnxAccelerator } from "./models";
import { modelInfo } from "./models";
import type { Block, BlockType, DocStructure, FigureOrTable, PdfRect, ReferenceEntry } from "./types";

interface DetectedRegion {
	kind: BlockType;
	rawLabel: string;
	score: number;
	rect: PdfRect;
}

const VALID_KINDS = new Set<BlockType>([
	"title",
	"heading",
	"paragraph",
	"list",
	"figure",
	"table",
	"caption",
	"equation",
	"footnote",
	"reference",
	"header",
	"footer",
	"other",
]);

function wordToPdfRect(w: TextWord, pageW: number, pageH: number): PdfRect {
	const x1 = w.x * pageW;
	const x2 = (w.x + w.w) * pageW;
	const y2 = pageH - w.y * pageH;
	const y1 = pageH - (w.y + w.h) * pageH;
	return [Math.min(x1, x2), Math.min(y1, y2), Math.max(x1, x2), Math.max(y1, y2)];
}

function centerInRect(wordRect: PdfRect, box: PdfRect, pad = 2.0): boolean {
	const cx = (wordRect[0] + wordRect[2]) * 0.5;
	const cy = (wordRect[1] + wordRect[3]) * 0.5;
	return cx >= box[0] - pad && cx <= box[2] + pad && cy >= box[1] - pad && cy <= box[3] + pad;
}

function joinWords(words: TextWord[]): string {
	if (!words.length) return "";
	const sorted = [...words].sort((a, b) => a.l - b.l || a.x - b.x);
	let out = "";
	let prevLine = sorted[0]!.l;
	for (const w of sorted) {
		if (!out) {
			out = w.t;
		} else if (w.l !== prevLine) {
			if (/[A-Za-z]-$/.test(out) && /^[a-z]/.test(w.t)) out = out.slice(0, -1) + w.t;
			else out += " " + w.t;
		} else {
			out += " " + w.t;
		}
		prevLine = w.l;
	}
	return out.replace(/\s+/g, " ").trim();
}

/** Two-column aware reading order: full-width regions split the page vertically; within a band, left column before right column. */
function sortRegionsReadingOrder(regions: DetectedRegion[], pageW: number): DetectedRegion[] {
	const mid = pageW * 0.5;
	const colOf = (r: PdfRect): number => {
		const w = r[2] - r[0];
		if (w > pageW * 0.62 || (r[0] < mid - pageW * 0.08 && r[2] > mid + pageW * 0.08)) return 0; // spanning
		return (r[0] + r[2]) * 0.5 < mid ? 1 : 2;
	};
	// Sort top-to-bottom (higher PDF y2 is higher on page) within columns, respecting spanning bands
	const spanning = regions
		.filter((r) => colOf(r.rect) === 0)
		.sort((a, b) => b.rect[3] - a.rect[3]);
	const cols = regions.filter((r) => colOf(r.rect) !== 0);

	if (spanning.length === 0) {
		const left = cols.filter((r) => colOf(r.rect) === 1).sort((a, b) => b.rect[3] - a.rect[3]);
		const right = cols.filter((r) => colOf(r.rect) === 2).sort((a, b) => b.rect[3] - a.rect[3]);
		return [...left, ...right];
	}

	const ordered: DetectedRegion[] = [];
	const used = new Set<DetectedRegion>();
	let ceiling = Infinity;
	for (const sp of spanning) {
		const bandTop = sp.rect[3];
		const above = cols.filter((r) => !used.has(r) && (r.rect[1] + r.rect[3]) * 0.5 >= bandTop && (r.rect[1] + r.rect[3]) * 0.5 < ceiling);
		const left = above.filter((r) => colOf(r.rect) === 1).sort((a, b) => b.rect[3] - a.rect[3]);
		const right = above.filter((r) => colOf(r.rect) === 2).sort((a, b) => b.rect[3] - a.rect[3]);
		for (const x of [...left, ...right]) {
			used.add(x);
			ordered.push(x);
		}
		ordered.push(sp);
		ceiling = sp.rect[1];
	}
	const rest = cols.filter((r) => !used.has(r));
	const left = rest.filter((r) => colOf(r.rect) === 1).sort((a, b) => b.rect[3] - a.rect[3]);
	const right = rest.filter((r) => colOf(r.rect) === 2).sort((a, b) => b.rect[3] - a.rect[3]);
	return [...ordered, ...left, ...right];
}

function rectDist(a: PdfRect, b: PdfRect): number {
	const dx = Math.max(0, Math.max(a[0] - b[2], b[0] - a[2]));
	const dy = Math.max(0, Math.max(a[1] - b[3], b[1] - a[3]));
	return Math.hypot(dx, dy);
}

/**
 * Build a full DocStructure for a PDF using a downloaded vision ONNX model (`doclayout-yolo` or `docling-heron`)
 * running natively in Rust (`zn-onnx` / `ort`) over `zn_pdf.dll` page bitmaps + hayro text layer.
 */
export async function buildVisionStructure(
	engine: Exclude<LayoutEngineId, "builtin">,
	modelPath: string,
	pdfBytes: Uint8Array,
	accelerator: OnnxAccelerator,
	onProgress?: (pct: number) => void,
	signal?: AbortSignal,
): Promise<DocStructure> {
	const throwIfAborted = () => {
		if (signal?.aborted) throw signal.reason instanceof Error ? signal.reason : new DOMException("Layout analysis aborted", "AbortError");
	};
	throwIfAborted();
	const native = nativeSlice("ONNX");
	if (!native?.onnxDetectLayoutAsync && !native?.onnxDetectLayoutJson) {
		throw new Error("Native ONNX vision runtime is not available");
	}

	const info = modelInfo(engine);
	const confThreshold = info.confThreshold ?? 0.25;
	const doc = PdfDoc.openBytes(pdfBytes);

	let nextPrepared: ReturnType<typeof preparePage> | null = null;
	const preparePage = (p: number) => {
		const [pw, ph] = doc.sizes[p] ?? [612, 792];
		const scale = Math.min(2.0, Math.max(1.0, 1100 / Math.max(pw, ph, 1)));
		return Promise.all([doc.textLayerAsync(p), doc.renderAsync(p, scale)]);
	};

	try {
		const pageCount = doc.pageCount;
		const blocks: Block[] = [];
		const figures: FigureOrTable[] = [];
		const tables: FigureOrTable[] = [];
		const references: ReferenceEntry[] = [];
		const outline: { title: string; level: number; blockId: string }[] = [];

		let nextId = 1;
		let inReferences = false;
		let hasTitle = false;

		// a prefetched page nobody awaits (abort / error) must not become an unhandled rejection
		const prepare = (p: number) => {
			const pr = preparePage(p);
			pr.catch(() => {});
			return pr;
		};
		nextPrepared = pageCount > 0 ? prepare(0) : null;
		for (let p = 0; p < pageCount; p++) {
			throwIfAborted();
			onProgress?.(Math.min(95, Math.round((p / Math.max(1, pageCount)) * 95)));
			const current = nextPrepared!;
			nextPrepared = p + 1 < pageCount ? prepare(p + 1) : null;
			const [layer, rendered] = await current;
			if (signal?.aborted) {
				rendered?.release();
				throwIfAborted();
			}
			const pageW = layer.pw || 612;
			const pageH = layer.ph || 792;
			const words = layer.words;
			if (!rendered) continue;
			let regions: DetectedRegion[];
			try {
				throwIfAborted();
				const raw = native.onnxDetectLayoutAsync
					? await native.onnxDetectLayoutAsync(
							engine,
							modelPath,
							rendered.pixels,
							rendered.width,
							rendered.height,
							pageW,
							pageH,
							confThreshold,
							accelerator,
						)
					: native.onnxDetectLayoutJson!(
							engine,
							modelPath,
							rendered.pixels,
							rendered.width,
							rendered.height,
							pageW,
							pageH,
							confThreshold,
							accelerator,
						);
				regions = (JSON.parse(raw) as DetectedRegion[]).map((r) => ({
					...r,
					kind: VALID_KINDS.has(r.kind) ? r.kind : "other",
				}));
			} finally {
				rendered.release();
			}
			throwIfAborted();

			const wordRects = words.map((w) => wordToPdfRect(w, pageW, pageH));
			const ordered = sortRegionsReadingOrder(regions, pageW);

			const pageBlocks: Block[] = [];
			for (const reg of ordered) {
				const matched: TextWord[] = [];
				if (reg.kind !== "figure") {
					for (let i = 0; i < words.length; i++) {
						if (centerInRect(wordRects[i]!, reg.rect)) matched.push(words[i]!);
					}
				}
				const text = joinWords(matched);
				if (!text && reg.kind !== "figure" && reg.kind !== "table" && reg.kind !== "equation") continue;

				let kind: BlockType = reg.kind;
				if (kind === "heading" && p === 0 && !hasTitle && text.length >= 8) {
					kind = "title";
					hasTitle = true;
				} else if (kind === "title") {
					if (!hasTitle && p <= 1) hasTitle = true;
					else kind = "heading";
				}
				if (kind === "heading" && /^(?:\d+\.?\s+)?(?:references|bibliography|works cited)$/i.test(text)) {
					inReferences = true;
				} else if (inReferences && kind === "heading" && !/^references$/i.test(text)) {
					inReferences = false;
				}
				if (inReferences && (kind === "paragraph" || kind === "list")) {
					kind = "reference";
				}

				const id = `b${nextId++}`;
				const level =
					kind === "title"
						? 1
						: kind === "heading"
							? /^\d+\.\d+/.test(text)
								? 3
								: 2
							: undefined;
				const block: Block = {
					id,
					type: kind,
					page: p,
					rects: [reg.rect],
					text,
					...(level !== undefined ? { level } : {}),
				};
				blocks.push(block);
				pageBlocks.push(block);

				if (kind === "title" || kind === "heading") {
					outline.push({ title: text, level: level ?? 2, blockId: id });
				} else if (kind === "reference" && text) {
					references.push({
						index: references.length + 1,
						text: text.replace(/^\s*(?:\[\d+\]|\d+[.)])\s*/, ""),
						page: p,
						rects: [reg.rect],
					});
				}
			}

			// Pair figures and tables on this page with their nearest caption block
			const pageFigs = pageBlocks.filter((b) => b.type === "figure" || b.type === "table");
			const pageCaps = pageBlocks.filter((b) => b.type === "caption");
			const usedCaps = new Set<string>();

			for (const fb of pageFigs) {
				const kind = fb.type === "table" ? "table" : "figure";
				let bestCap: Block | null = null;
				let bestDist = 140; // max 140 pt distance
				for (const cb of pageCaps) {
					if (usedCaps.has(cb.id)) continue;
					const d = rectDist(fb.rects[0]!, cb.rects[0]!);
					if (d < bestDist) {
						bestDist = d;
						bestCap = cb;
					}
				}
				if (bestCap) {
					usedCaps.add(bestCap.id);
					bestCap.captionOf = fb.id;
				}
				const lbl = bestCap ? captionLabel(bestCap.text) : null;
				const entry: FigureOrTable = {
					id: fb.id,
					kind: lbl?.kind ?? kind,
					...(lbl ? { label: lbl.label } : {}),
					page: p,
					rect: fb.rects[0]!,
					...(bestCap ? { captionBlockId: bestCap.id, caption: bestCap.text } : {}),
				};
				if (entry.kind === "table") tables.push(entry);
				else figures.push(entry);
			}
		}

		onProgress?.(100);
		return { blocks, figures, tables, references, outline };
	} finally {
		if (nextPrepared) {
			try {
				const [, r] = await nextPrepared;
				r?.release();
			} catch {
				/* ignore */
			}
		}
		doc.close();
	}
}

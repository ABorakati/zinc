// Reading Mode ONNX model catalog, local storage, cross-platform hardware acceleration info, and opt-in downloader.
// Models are NEVER downloaded automatically — only when the user explicitly clicks Download in Settings > Reader.
import { createSignal } from "solid-js";
import { existsSync, mkdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { dataDir } from "../../../../core/src/platform-dirs";
import { nativeSlice } from "../../../../core/src/native";

export type LayoutEngineId = "builtin" | "doclayout-yolo" | "docling-heron";
export type OnnxAccelerator = "auto" | "gpu" | "cpu";

export interface LayoutModelInfo {
	id: LayoutEngineId;
	label: string;
	shortLabel: string;
	hint: string;
	approxMB: number;
	bundled: boolean;
	url?: string;
	filename?: string;
	confThreshold?: number;
}

export const LAYOUT_MODELS: readonly LayoutModelInfo[] = [
	{
		id: "builtin",
		label: "Zotero built-in (fast, 8.7 MB)",
		shortLabel: "Zotero built-in",
		hint: "Bundled geometry & text-feature ONNX models (~35 ms/page, zero download)",
		approxMB: 8.7,
		bundled: true,
	},
	{
		id: "doclayout-yolo",
		label: "DocLayout-YOLO (visual, ~39 MB)",
		shortLabel: "DocLayout-YOLO",
		hint: "Fast vision layout detector for scanned PDFs, dense figures & multi-column layouts",
		approxMB: 39,
		bundled: false,
		url: "https://huggingface.co/wybxc/DocLayout-YOLO-DocStructBench-onnx/resolve/main/doclayout_yolo_docstructbench_imgsz1024.onnx",
		filename: "doclayout_yolo_docstructbench_imgsz1024.onnx",
		confThreshold: 0.25,
	},
	{
		id: "docling-heron",
		label: "Docling Heron (high accuracy, ~165 MB)",
		shortLabel: "Docling Heron",
		hint: "IBM RT-DETRv2 layout model with 17 fine-grained academic classes",
		approxMB: 165,
		bundled: false,
		url: "https://huggingface.co/docling-project/docling-layout-heron-onnx/resolve/main/model.onnx",
		filename: "model.onnx",
		confThreshold: 0.35,
	},
] as const;

export const LAYOUT_MODEL_IDS = new Set<string>(LAYOUT_MODELS.map((m) => m.id));

export function modelInfo(id: LayoutEngineId): LayoutModelInfo {
	return LAYOUT_MODELS.find((m) => m.id === id) ?? LAYOUT_MODELS[0]!;
}

export interface OnnxCapabilities {
	platform: string;
	hardwareEp: string | null;
	hardwareLabel: string;
	supportsGpu: boolean;
	defaultAccelerator: OnnxAccelerator;
	nativeRepairMlp: boolean;
}

let cachedCaps: OnnxCapabilities | null = null;
export function onnxCapabilities(): OnnxCapabilities {
	if (cachedCaps) return cachedCaps;
	const native = nativeSlice("ONNX");
	if (native?.onnxCapabilitiesJson) {
		try {
			cachedCaps = JSON.parse(native.onnxCapabilitiesJson()) as OnnxCapabilities;
			return cachedCaps;
		} catch {
			/* fall through */
		}
	}
	const p = process.platform;
	const arch = process.arch;
	const hwLabel =
		p === "win32"
			? "DirectML (GPU / NPU)"
			: p === "darwin" && arch === "arm64"
				? "CoreML (Apple Neural Engine / Metal)"
				: p === "linux" && arch === "x64"
					? "WebGPU (Vulkan GPU)"
					: "CPU";
	cachedCaps = {
		platform: p,
		hardwareEp: hwLabel === "CPU" ? null : hwLabel.split(" ")[0]!.toLowerCase(),
		hardwareLabel: hwLabel,
		supportsGpu: hwLabel !== "CPU",
		defaultAccelerator: "auto",
		nativeRepairMlp: !!native?.onnxRun,
	};
	return cachedCaps;
}

/** Root directory for user-downloaded optional ONNX layout models. */
export function modelsDir(): string {
	return process.env.ZN_MODELS_DIR ?? join(dataDir(), "zotero-next-gpui", "models");
}

export function modelFilePath(id: LayoutEngineId): string | null {
	const info = modelInfo(id);
	if (info.bundled || !info.filename) return null;
	return join(modelsDir(), id, info.filename);
}

export function isModelInstalled(id: LayoutEngineId): boolean {
	if (id === "builtin") return true;
	const p = modelFilePath(id);
	if (!p || !existsSync(p)) return false;
	try {
		return statSync(p).size > 1024;
	} catch {
		return false;
	}
}

export function installedModelSizeMB(id: LayoutEngineId): number | null {
	const p = modelFilePath(id);
	if (!p || !existsSync(p)) return null;
	try {
		return Math.round((statSync(p).size / 1048576) * 10) / 10;
	} catch {
		return null;
	}
}

export interface ModelDownloadState {
	downloading: LayoutEngineId | null;
	progressPct: number;
	error: string | null;
	revision: number;
}

const [dlState, setDlState] = createSignal<ModelDownloadState>({
	downloading: null,
	progressPct: 0,
	error: null,
	revision: 0,
});
export const modelDownloadState = dlState;

let activeAbort: AbortController | null = null;

/** Explicitly download an optional ONNX model (triggered by the user in Settings). */
export async function downloadLayoutModel(id: LayoutEngineId): Promise<void> {
	const info = modelInfo(id);
	const dest = modelFilePath(id);
	if (!info.url || !dest) return;
	if (dlState().downloading) return;

	activeAbort = new AbortController();
	setDlState((s) => ({ ...s, downloading: id, progressPct: 0, error: null }));
	const part = `${dest}.part`;
	try {
		const res = await fetch(info.url, { signal: activeAbort.signal, redirect: "follow" });
		if (!res.ok) throw new Error(`HTTP ${res.status} downloading ${info.shortLabel}`);
		const total = Number(res.headers.get("content-length") ?? 0);
		mkdirSync(dirname(dest), { recursive: true });

		const chunks: Uint8Array[] = [];
		let received = 0;
		const reader = res.body?.getReader();
		if (reader) {
			for (;;) {
				const { done, value } = await reader.read();
				if (done) break;
				if (value) {
					chunks.push(value);
					received += value.byteLength;
					if (total > 0) {
						const pct = Math.min(99, Math.round((received / total) * 100));
						setDlState((s) => (s.progressPct === pct ? s : { ...s, progressPct: pct }));
					}
				}
			}
		} else {
			const buf = new Uint8Array(await res.arrayBuffer());
			chunks.push(buf);
			received = buf.byteLength;
		}
		if (received < 1024) throw new Error("Downloaded model file is unexpectedly small");

		const merged = new Uint8Array(received);
		let off = 0;
		for (const c of chunks) {
			merged.set(c, off);
			off += c.byteLength;
		}
		writeFileSync(part, merged);
		renameSync(part, dest);
		setDlState((s) => ({ downloading: null, progressPct: 100, error: null, revision: s.revision + 1 }));
	} catch (e) {
		try {
			rmSync(part, { force: true });
		} catch {}
		const aborted = e instanceof Error && e.name === "AbortError";
		setDlState((s) => ({
			downloading: null,
			progressPct: 0,
			error: aborted ? null : e instanceof Error ? e.message : String(e),
			revision: s.revision + 1,
		}));
	} finally {
		activeAbort = null;
	}
}

export function cancelModelDownload(): void {
	activeAbort?.abort();
}

export function removeLayoutModel(id: LayoutEngineId): void {
	const p = modelFilePath(id);
	if (!p) return;
	try {
		nativeSlice("ONNX")?.onnxReleaseSessions?.();
	} catch {}
	try {
		rmSync(dirname(p), { recursive: true, force: true });
	} catch {}
	setDlState((s) => ({ ...s, error: null, revision: s.revision + 1 }));
}

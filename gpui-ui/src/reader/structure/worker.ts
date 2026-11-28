// Client for Zotero's document worker running in a Bun Worker (see docworker-entry.ts), modelled on
// reader-next/src/structure/worker.ts and reader-host/src/host.js: request/response by numeric id, plus the worker's own Fetch*
// requests for cmaps / fonts / wasm / models, answered from the build directory on disk.
import { existsSync, realpathSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { isAbsolute, join, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";
import { nativeSlice } from "../../../../core/src/native";
import { reflowSettings } from "../reflow/state";
import { logError } from "../../shell/errorlog";

interface Pending {
	resolve: (v: unknown) => void;
	reject: (e: Error) => void;
	onProgress?: (p: number) => void;
}
interface WorkerMessage {
	__ready?: boolean;
	progressID?: number;
	responseID?: number;
	id?: number;
	action?: string;
	data?: any;
	error?: unknown; // eslint-disable-line @typescript-eslint/no-explicit-any
}

export const ROOT = process.env.ZN_ROOT ?? join(import.meta.dir, "../../../..");
export const WORKER_DIR = join(ROOT, "vendor", "document-worker", "build");
/** WORKER_DIR, but following ZN_ROOT as it is NOW (the tests point it at a stand-in folder after this module was loaded). */
const workerDir = () => join(process.env.ZN_ROOT ?? ROOT, "vendor", "document-worker", "build");

export class DocumentWorker {
	private worker: Worker | null;
	private pending = new Map<number, Pending>();
	private last = 0;
	private ready: Promise<void>;
	private failed = false;

	/** False once the worker crashed, never started in time or was terminated: every query then fails, so the owner makes a new one. */
	get usable(): boolean {
		return this.worker !== null && !this.failed;
	}

	constructor() {
		// ZN_DOCWORKER_ENTRY: an on-disk copy of docworker-entry.ts (the packaged app ships one next to the exe)
		const entry = process.env.ZN_DOCWORKER_ENTRY;
		const bundle = join(workerDir(), "worker.js");
		// say what is missing (a copy of the exe without its folder, or an install without vendor/) instead of failing inside the worker
		if (!existsSync(bundle))
			throw new Error(
				`The reading view needs Zotero's document worker, which was not found (${bundle}). Keep the vendor folder next to zotero-next-gpui.exe, or set ZN_ROOT.`,
			);
		if (entry && !existsSync(entry))
			throw new Error(
				`The document worker's entry script was not found (${entry}); keep docworker-entry.ts next to zotero-next-gpui.exe.`,
			);
		const w = new Worker(entry ? pathToFileURL(entry).href : new URL("./docworker-entry.ts", import.meta.url).href);
		this.worker = w;
		(w as unknown as { unref?: () => void }).unref?.(); // never keeps a headless script alive
		this.ready = new Promise<void>((resolve, reject) => {
			const timer = setTimeout(() => {
				this.failed = true;
				reject(new Error("The document worker did not start"));
			}, 60_000);
			w.addEventListener("message", (ev: MessageEvent) => {
				if ((ev.data as WorkerMessage)?.__ready) {
					clearTimeout(timer);
					resolve();
				}
			});
			w.addEventListener("error", (ev: ErrorEvent) => {
				clearTimeout(timer);
				const msg = ev.message || String(ev);
				logError("worker", ev.error ?? msg, "document structure worker");
				console.warn("[structure] document worker failed:", msg);
				for (const p of this.pending.values()) p.reject(new Error("Document worker unavailable"));
				this.pending.clear();
				this.worker = null;
				this.failed = true;
				reject(new Error(`Document worker unavailable: ${msg}`));
			});
		});
		this.ready.catch(() => {});
		w.addEventListener("message", (ev: MessageEvent) => void this.onMessage(ev.data as WorkerMessage));
	}

	private async onMessage(m: WorkerMessage): Promise<void> {
		if (m.__ready) return;
		if (m.progressID) {
			this.pending.get(m.progressID)?.onProgress?.(m.data?.progress);
			return;
		}
		if (m.responseID) {
			const p = this.pending.get(m.responseID);
			if (!p) return;
			this.pending.delete(m.responseID);
			if ("error" in m) p.reject(new Error(JSON.stringify(m.error)));
			else p.resolve(m.data);
			return;
		}
		if (m.id) {
			let data: unknown = null;
			try {
				const bytes = async (path: string) => new Uint8Array(await readFile(join(workerDir(), path)));
				switch (m.action) {
					case "FetchBuiltInCMap":
						data = { isCompressed: true, cMapData: await bytes(`cmaps/${m.data}.bcmap`) };
						break;
					case "FetchStandardFontData":
						data = await bytes(`standard_fonts/${m.data}`);
						break;
					case "FetchWasm":
						data = await bytes(`wasm/${m.data}`);
						break;
					case "FetchData":
						data = await bytes(String(m.data));
						break;
					case "NativeONNXRun": {
						const native = nativeSlice("ONNX");
						if (!native?.onnxRunAsync && !native?.onnxRun) throw new Error("Native ONNX runtime is not available");
						const req = m.data as {
							model?: string;
							inputs?: { name: string; type: string; dims: number[]; values: number[] }[];
							outputNames?: string[] | null;
						};
						const root = resolve(workerDir());
						const refuse = () => new Error(`Refused ONNX model path outside worker dir: ${String(req?.model ?? "")}`);
						let modelPath = resolve(root, String(req?.model ?? ""));
						try {
							// real paths on both sides: a symlink or junction inside the dir cannot lead out of it
							modelPath = realpathSync(modelPath);
							const rel = relative(realpathSync(root), modelPath);
							if (!rel || rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) throw refuse();
						} catch (e) {
							throw e instanceof Error && e.message.startsWith("Refused") ? e : refuse();
						}
						const acc = reflowSettings().onnxAccelerator;
						data = native.onnxRunAsync
							? await native.onnxRunAsync(modelPath, req.inputs ?? [], req.outputNames ?? null, acc)
							: native.onnxRun!(modelPath, req.inputs ?? [], req.outputNames ?? null, acc);
						break;
					}
				}
			} catch (e) {
				console.warn(`[structure] document worker ${m.action} failed:`, e);
				if (m.action === "NativeONNXRun") {
					this.worker?.postMessage({ responseID: m.id, error: { message: e instanceof Error ? e.message : String(e) } });
					return;
				}
			}
			this.worker?.postMessage({ responseID: m.id, data });
		}
	}

	async query<T>(action: string, data: unknown, transfer: Transferable[] = [], onProgress?: (p: number) => void): Promise<T> {
		// Fast-path unencrypted PDF annotation read/write through in-process Rust `zn-pdf-annot` (71x-150x faster, zero worker wait).
		// Falls back to Zotero's document-worker for password-protected/encrypted PDFs, `transfer: true`, or when `ZN_NATIVE=0`.
		if (action === "pdf.writeAnnotations" || action === "pdf.importAnnotations") {
			const native = nativeSlice("EXTRACT");
			const d = data as {
				buf?: ArrayBuffer | Uint8Array;
				annotations?: unknown[];
				existingAnnotations?: unknown[];
				password?: string;
				transfer?: boolean;
			} | null;
			const bytes =
				d?.buf instanceof Uint8Array
					? d.buf
					: d?.buf instanceof ArrayBuffer
						? new Uint8Array(d.buf)
						: null;
			if (native && bytes && !d?.password && !d?.transfer) {
				try {
					if (action === "pdf.writeAnnotations" && native.writePdfAnnotationsJson && Array.isArray(d?.annotations)) {
						const out = native.writePdfAnnotationsJson(bytes, JSON.stringify(d.annotations));
						const buf = out.buffer.slice(out.byteOffset, out.byteOffset + out.byteLength);
						return { buf } as T;
					}
					if (action === "pdf.importAnnotations" && native.readPdfAnnotationsJson && !(d?.existingAnnotations?.length)) {
						const parsed = JSON.parse(native.readPdfAnnotationsJson(bytes));
						return parsed as T;
					}
				} catch {
					// Encrypted, XRef-stream edge case, or unsupported construct: fall through to document-worker.
				}
			}
		}
		await this.ready;
		const w = this.worker;
		if (!w) throw new Error("Document worker unavailable");
		return new Promise<T>((resolve, reject) => {
			const id = ++this.last;
			this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject, onProgress });
			w.postMessage({ id, action, data }, transfer);
		});
	}

	terminate(): void {
		this.worker?.terminate();
		this.worker = null;
		for (const p of this.pending.values()) p.reject(new Error("Document worker terminated"));
		this.pending.clear();
	}
}

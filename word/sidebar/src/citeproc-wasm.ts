// Loader and C-ABI bridge for Zinc's pure-Rust citeproc-rs WebAssembly module (`zn_cite_runtime.wasm`).
// Works in both browsers (website Word demo via fetch) and Bun unit tests (via Bun.file) without requiring
// wasm-bindgen-cli or any npm citation library.

interface CiteWasmExports {
	memory: WebAssembly.Memory;
	zn_cite_alloc(len: number): number;
	zn_cite_dealloc(ptr: number, len: number): void;
	zn_cite_result_ptr(): number;
	zn_cite_document_api_call(aPtr: number, aLen: number, bPtr: number, bLen: number): number;
}

export interface CiteWasmInstance {
	call(action: string, body: Record<string, unknown>): { status: number; body: any };
}

const enc = new TextEncoder();
const dec = new TextDecoder();

/** Compiled WebAssembly.Module cache keyed by source identifier so bytes are fetched & compiled once. */
const moduleCache = new Map<string, Promise<WebAssembly.Module>>();

async function loadWasmBytes(wasmUrl?: string): Promise<ArrayBuffer> {
	if (wasmUrl) {
		const res = await fetch(wasmUrl);
		if (!res.ok) throw new Error(`failed to fetch citeproc-rs WASM (${wasmUrl}): HTTP ${res.status}`);
		return res.arrayBuffer();
	}

	const bunGlobal = (globalThis as Record<string, any>).Bun;
	if (bunGlobal && typeof bunGlobal.file === "function") {
		const envPath = (globalThis as Record<string, any>).process?.env?.ZN_CITE_WASM;
		const candidates: (string | URL)[] = [];
		if (envPath) candidates.push(String(envPath));
		candidates.push(
			new URL("../../../gpui-rs/target/wasm32-unknown-unknown/release/zn_cite_runtime.wasm", import.meta.url),
			new URL("../../../gpui-rs/target/wasm32-unknown-unknown/debug/zn_cite_runtime.wasm", import.meta.url),
			new URL("../../../website/public/word-demo/citeproc-rs/zn_cite_runtime.wasm", import.meta.url),
			new URL("../../../website/word-demo/citeproc-rs/zn_cite_runtime.wasm", import.meta.url),
		);
		for (const candidate of candidates) {
			const f = bunGlobal.file(candidate);
			if (await f.exists()) return f.arrayBuffer();
		}
		throw new Error(
			"zn_cite_runtime.wasm not found. Build it with: " +
				"cargo rustc --manifest-path gpui-rs/Cargo.toml --target-dir gpui-rs/target -p zn-cite-runtime --lib --target wasm32-unknown-unknown --crate-type cdylib " +
				"(or set ZN_CITE_WASM=/path/to/zn_cite_runtime.wasm).",
		);
	}

	const defaultUrl = "citeproc-rs/zn_cite_runtime.wasm";
	const res = await fetch(defaultUrl);
	if (!res.ok) throw new Error(`failed to fetch citeproc-rs WASM (${defaultUrl}): HTTP ${res.status}`);
	return res.arrayBuffer();
}

function getCompiledModule(wasmUrl?: string): Promise<WebAssembly.Module> {
	const key = wasmUrl || "__default__";
	let p = moduleCache.get(key);
	if (!p) {
		p = loadWasmBytes(wasmUrl).then((bytes) => WebAssembly.compile(bytes));
		p.catch(() => moduleCache.delete(key));
		moduleCache.set(key, p);
	}
	return p;
}

/** Instantiate an isolated citeproc-rs WASM runtime (shares the compiled module, isolates session state). */
export async function createCiteWasmInstance(wasmUrl?: string): Promise<CiteWasmInstance> {
	const mod = await getCompiledModule(wasmUrl);
	let exportsRef: CiteWasmExports | null = null;

	const importObj: WebAssembly.Imports = {};
	for (const imp of WebAssembly.Module.imports(mod)) {
		const ns = (importObj[imp.module] ??= {}) as Record<string, WebAssembly.ImportValue>;
		if (imp.kind !== "function") continue;
		if (imp.name.startsWith("__wbg_now_")) {
			ns[imp.name] = () => Date.now();
		} else if (imp.name.includes("throw")) {
			ns[imp.name] = (ptr: number, len: number) => {
				const msg = exportsRef ? dec.decode(new Uint8Array(exportsRef.memory.buffer, ptr, len)) : "citeproc-rs WASM error";
				throw new Error(msg);
			};
		} else {
			ns[imp.name] = () => 0;
		}
	}

	const inst = await WebAssembly.instantiate(mod, importObj);
	const ex = inst.exports as unknown as CiteWasmExports;
	exportsRef = ex;

	return {
		call(action, body) {
			const aBytes = enc.encode(action);
			const bBytes = enc.encode(JSON.stringify(body));
			const aPtr = ex.zn_cite_alloc(aBytes.length);
			const bPtr = ex.zn_cite_alloc(bBytes.length);
			try {
				if (aBytes.length) new Uint8Array(ex.memory.buffer, aPtr, aBytes.length).set(aBytes);
				if (bBytes.length) new Uint8Array(ex.memory.buffer, bPtr, bBytes.length).set(bBytes);
				const outLen = ex.zn_cite_document_api_call(aPtr, aBytes.length, bPtr, bBytes.length);
				const outPtr = ex.zn_cite_result_ptr();
				const raw = dec.decode(new Uint8Array(ex.memory.buffer, outPtr, outLen));
				return JSON.parse(raw) as { status: number; body: any };
			} finally {
				ex.zn_cite_dealloc(aPtr, aBytes.length);
				ex.zn_cite_dealloc(bPtr, bBytes.length);
			}
		},
	};
}

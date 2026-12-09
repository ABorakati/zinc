// An in-page stand-in for Zinc's document API (POST /api/cite/document*), for where no Zinc runs: the website's live demo
// of the sidebar, and the sidebar's tests. Backed by Zinc's own pure-Rust `citeproc-rs` WebAssembly build
// (`zn_cite_runtime.wasm`), answering the exact same requests and session semantics as
// gpui-rs/crates/zn-services/src/cite_document_api.rs with zero citeproc-js dependency.
// The add-ins never load it (they format through the app); only demo-host.ts and the tests import it.
import { type ResolvedStyle, effectiveLocale, resolveStyle } from "../../shared/src/cite/docformat";
import type { CiteTransport } from "./cite-client";
import { type CiteWasmInstance, createCiteWasmInstance } from "./citeproc-wasm";

export interface LocalCiteOptions {
	/** style id -> CSL XML (the styles this pretend app "has") */
	styleXml: (id: string) => Promise<string>;
	/** Kept for API compatibility; citeproc-rs embeds all official CSL locales in WASM. */
	localeXml?: (lang: string) => Promise<string | null>;
	/** Optional URL of `zn_cite_runtime.wasm` (browser demo). Omitted in Bun tests to auto-locate on disk. */
	wasmUrl?: string;
}

const json = (status: number, body: unknown) => ({ status, body });

export function createLocalCite(opts: LocalCiteOptions): CiteTransport {
	let wasmPromise: Promise<CiteWasmInstance> | null = null;
	const getWasm = () => {
		if (!wasmPromise) {
			wasmPromise = createCiteWasmInstance(opts.wasmUrl);
			wasmPromise.catch(() => {
				wasmPromise = null;
			});
		}
		return wasmPromise;
	};

	const styles = new Map<string, Promise<{ style: ResolvedStyle; lang: string }>>();
	const src = {
		styleXml: (id: string) => (id.trimStart().startsWith("<") ? Promise.resolve(id) : opts.styleXml(id)),
		localeXml: opts.localeXml ?? (async () => null),
	};

	function loadStyle(ref: string, locale: string | undefined) {
		const k = `${ref}\u001f${locale ?? ""}`;
		let p = styles.get(k);
		if (!p) {
			p = (async () => {
				const style = await resolveStyle(src, ref);
				const lang = effectiveLocale(locale, style);
				return { style, lang };
			})();
			p.catch(() => styles.delete(k));
			styles.set(k, p);
		}
		return p;
	}

	return async (action, body) => {
		try {
			const styleRef = String(body.style ?? "apa");
			const reqLocale = body.locale ? String(body.locale) : undefined;
			let resolved: { style: ResolvedStyle; lang: string };
			try {
				resolved = await loadStyle(styleRef, reqLocale);
			} catch (e) {
				if (action === "style") {
					return json(404, { error: e instanceof Error ? e.message : String(e), code: "unknown-style" });
				}
				return json(422, { error: e instanceof Error ? e.message : String(e) });
			}

			const wasm = await getWasm();
			const forwarded: Record<string, unknown> = {
				...body,
				style: resolved.style.xml,
				engine: "citeproc-rs",
			};
			if (!reqLocale && resolved.style.defaultLocale) {
				forwarded.locale = resolved.style.defaultLocale;
			}

			const res = wasm.call(action, forwarded);
			if (action === "style" && res.status === 200 && res.body && typeof res.body === "object") {
				// Preserve dependent style's title & effective locale resolved by the host.
				return json(200, {
					...res.body,
					title: resolved.style.title || res.body.title,
					defaultLocale: resolved.style.defaultLocale ?? res.body.defaultLocale ?? null,
					locale: resolved.lang,
				});
			}
			return res;
		} catch (e) {
			return json(422, { error: e instanceof Error ? e.message : String(e) });
		}
	};
}

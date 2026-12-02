// An in-page stand-in for Zinc's document API (POST /api/cite/document*), for where no Zinc runs: the website's live demo
// of the sidebar, and the sidebar's tests. It answers the same requests with the same shapes as
// gpui-rs/crates/zn-services/src/cite_document_api.rs (citeproc-js sessions keyed by document, style, locale and output
// format; 409 for a session it does not have), but formats the whole document on every call: it is a test double, not an
// engine. The add-ins never load it (they format through the app); only demo-host.ts and the tests import it.
import CSL from "citeproc";
import { type ResolvedStyle, effectiveLocale, resolveStyle } from "../../../core/src/cite/docformat";
import type { CiteTransport } from "./cite-client";
import { trailingSpaces } from "./fields";

export interface LocalCiteOptions {
	/** style id -> CSL XML (the styles this pretend app "has") */
	styleXml: (id: string) => Promise<string>;
	localeXml: (lang: string) => Promise<string | null>;
}

interface Cluster {
	id: string;
	items: Record<string, unknown>[];
	noteIndex: number;
	unsorted: boolean;
}
interface Session {
	engine: InstanceType<typeof CSL.Engine>;
	styleRef: string;
	note: boolean;
	items: Record<string, Record<string, unknown>>;
	order: Cluster[];
	uncited: string[];
	texts: Map<string, string>;
}

const json = (status: number, body: unknown) => ({ status, body });

export function createLocalCite(opts: LocalCiteOptions): CiteTransport {
	const sessions = new Map<string, Session>();
	const styles = new Map<string, Promise<{ style: ResolvedStyle; lang: string; locales: Map<string, string> }>>();

	const src = {
		styleXml: (id: string) => (id.trimStart().startsWith("<") ? Promise.resolve(id) : opts.styleXml(id)),
		localeXml: opts.localeXml,
	};
	function loadStyle(ref: string, locale: string | undefined) {
		const k = `${ref}\u001f${locale ?? ""}`;
		let p = styles.get(k);
		if (!p) {
			p = (async () => {
				const style = await resolveStyle(src, ref);
				const lang = effectiveLocale(locale, style);
				const locales = new Map<string, string>();
				for (const l of new Set(["en-US", lang, style.defaultLocale].filter(Boolean) as string[])) {
					const t = await opts.localeXml(l);
					if (t) locales.set(l, t);
				}
				return { style, lang, locales };
			})();
			p.catch(() => styles.delete(k));
			styles.set(k, p);
		}
		return p;
	}

	const keyOf = (b: Record<string, any>) => [b.docId, b.style ?? "apa", b.locale ?? "", b.format ?? "html"].join("\u001f");

	function normCluster(raw: any, i: number): Cluster {
		const items = (Array.isArray(raw) ? raw.map((id: unknown) => ({ id })) : (raw?.items ?? [])).map((ci: any) => {
			const out: Record<string, unknown> = {};
			for (const [k, v] of Object.entries(ci ?? {})) if (v !== null && v !== undefined && v !== "" && v !== false) out[k] = v;
			out.id = String(ci?.id ?? "");
			return out;
		});
		const ni = Number(raw?.noteIndex);
		return { id: String(raw?.id ?? `c${i}`), items, noteIndex: Number.isFinite(ni) && ni > 0 ? ni : 0, unsorted: !!raw?.unsorted };
	}

	function fullPass(s: Session) {
		s.engine.updateUncitedItems([]);
		s.engine.restoreProcessorState([]);
		s.texts = new Map();
		const pre: [string, number][] = [];
		let auto = 0;
		for (const c of s.order) {
			const valid = c.items.filter((i) => s.items[String(i.id)]);
			if (!valid.length) continue;
			auto++;
			const ni = s.note ? c.noteIndex || auto : 0;
			const props: Record<string, unknown> = { noteIndex: ni };
			if (c.unsorted) props.unsorted = true;
			const [, changed] = s.engine.processCitationCluster({ citationID: c.id, citationItems: valid, properties: props } as never, pre.slice(), []);
			for (const [, text, cid] of changed) s.texts.set(cid, String(text ?? "").trim());
			pre.push([c.id, ni]);
		}
		if (s.uncited.length) s.engine.updateUncitedItems(s.uncited.filter((id) => s.items[id]));
	}

	/** The spaces each entry ends with, from the engine's own plain-text output (the HTML cannot tell them from layout whitespace). */
	function entryTrailing(engine: InstanceType<typeof CSL.Engine>, entries: string[]): string[] {
		if (engine.opt.mode === "text") return entries.map(trailingSpaces);
		engine.setOutputFormat("text");
		try {
			const bib = engine.makeBibliography();
			return bib ? bib[1].map(trailingSpaces) : [];
		} finally {
			engine.setOutputFormat("html");
		}
	}

	function bibliography(s: Session) {
		const cited = s.order.some((c) => c.items.some((i) => s.items[String(i.id)]));
		if (!cited && !s.uncited.length) return { text: "", detail: { entries: [], params: {} } };
		const bib = s.engine.makeBibliography();
		if (!bib) return { text: "", detail: null };
		const [params, entries] = bib as [Record<string, any>, string[]];
		const trailing = entryTrailing(s.engine, entries);
		const ids: unknown[][] = Array.isArray(params.entry_ids) ? params.entry_ids : [];
		return {
			text: ((params.bibstart ?? "") + entries.join("") + (params.bibend ?? "")).trim(),
			detail: {
				entries: entries.map((html, i) => ({ ids: (ids[i] ?? []).map(String), html: String(html), trailing: trailing[i] ?? "" })),
				params: {
					hangingindent: !!params.hangingindent,
					"second-field-align": params["second-field-align"] || false,
					linespacing: params.linespacing,
					entryspacing: params.entryspacing,
					maxoffset: params.maxoffset,
				},
			},
		};
	}

	function answer(s: Session, before: Map<string, string>, removed: string[], want: boolean, all = false) {
		const changes: { index: number; id: string; text: string }[] = [];
		s.order.forEach((c, index) => {
			const text = s.texts.get(c.id) ?? "";
			if (all || before.get(c.id) !== text) changes.push({ index, id: c.id, text });
		});
		const out: Record<string, unknown> = { engine: "citeproc-js", changes, removed, rebuilt: true, citationCount: s.order.length };
		if (all) out.citations = s.order.map((c) => s.texts.get(c.id) ?? "");
		if (want) {
			const b = bibliography(s);
			out.bibliography = b.text;
			out.bibliographyDetail = b.detail;
		}
		return out;
	}

	const mergeItems = (s: Session, list: unknown) => {
		for (const it of Array.isArray(list) ? list : []) if (it && typeof it === "object" && (it as any).id != null) s.items[String((it as any).id)] = it as any;
	};

	return async (action, body) => {
		try {
			if (action === "style") {
				let st;
				try {
					st = await loadStyle(String(body.style ?? "apa"), body.locale ? String(body.locale) : undefined);
				} catch (e) {
					return json(404, { error: e instanceof Error ? e.message : String(e), code: "unknown-style" });
				}
				return json(200, {
					class: st.style.xclass,
					title: st.style.title,
					hasBibliography: st.style.hasBibliography,
					numbered: /\bcitation-number\b/.test(st.style.xml),
					defaultLocale: st.style.defaultLocale ?? null,
					locale: st.lang,
				});
			}
			const key = keyOf(body);
			if (action === "") {
				const st = await loadStyle(String(body.style ?? "apa"), body.locale ? String(body.locale) : undefined);
				const old = body.docId ? sessions.get(key) : undefined;
				const engine =
					old?.engine ??
					new CSL.Engine(
						{
							retrieveLocale: (l: string) => st.locales.get(l) ?? st.locales.get(l.split("-")[0]!) ?? st.locales.get("en-US") ?? false,
							retrieveItem: (id: string) => s.items[String(id)],
						} as never,
						st.style.xml,
						st.lang,
						false,
					);
				// Zotero.Style.getCiteProc: names are split by itemToCsl (parseParticles), so citeproc-js must not parse them again
				if (!old?.engine) engine.opt.development_extensions.parse_names = false;
				const s: Session = {
					engine,
					styleRef: String(body.style),
					note: st.style.xclass === "note",
					items: {},
					order: (Array.isArray(body.clusters) ? body.clusters : []).map(normCluster),
					uncited: (Array.isArray(body.uncited) ? body.uncited : []).map(String),
					texts: new Map(),
				};
				// a kept engine reads the items of the session it was made for: point it at this one
				if (old) (engine as any).sys.retrieveItem = (id: string) => s.items[String(id)];
				else engine.setOutputFormat(body.format === "text" ? "text" : "html");
				mergeItems(s, body.items);
				fullPass(s);
				if (body.docId) sessions.set(key, s);
				return json(200, { ...answer(s, new Map(), [], body.wantBibliography !== false, true), session: !!body.docId });
			}
			if (action === "close") return json(200, { closed: sessions.delete(key) });
			const s = sessions.get(key);
			if (!s) return json(409, { error: "no citation session for this document", code: "session-missing" });
			const before = new Map(s.order.map((c) => [c.id, s.texts.get(c.id) ?? ""]));
			const byId = new Map(s.order.map((c) => [c.id, c]));
			const fromCtx = (list: unknown): Cluster[] | null => {
				const out: Cluster[] = [];
				for (const e of Array.isArray(list) ? list : []) {
					const id = String(Array.isArray(e) ? e[0] : e);
					const c = byId.get(id);
					if (!c) return null;
					const ni = Array.isArray(e) ? Number(e[1]) : 0;
					out.push(ni > 0 ? { ...c, noteIndex: ni } : c);
				}
				return out;
			};
			const stale = (id?: string) => {
				sessions.delete(key);
				return json(409, { error: `the request names citation ${id ?? "?"} the session does not know`, code: "session-stale" });
			};
			if (action === "update") {
				const c = normCluster(body.cluster, 0);
				const pre = fromCtx(body.pre);
				const post = fromCtx(body.post);
				if (!pre || !post) return stale();
				const order = [...pre, c, ...post];
				const keep = new Set(order.map((x) => x.id));
				const removed = s.order.filter((x) => !keep.has(x.id)).map((x) => x.id);
				mergeItems(s, body.items);
				s.order = order;
				fullPass(s);
				return json(200, answer(s, before, removed, !!body.wantBibliography));
			}
			if (action === "remove") {
				const ids = new Set((Array.isArray(body.ids) ? body.ids : []).map(String));
				const order = body.order == null ? s.order.filter((c) => !ids.has(c.id)) : fromCtx(body.order);
				if (!order) return stale();
				const keep = new Set(order.map((x) => x.id));
				const removed = s.order.filter((x) => !keep.has(x.id)).map((x) => x.id);
				s.order = order;
				fullPass(s);
				return json(200, answer(s, before, removed, !!body.wantBibliography));
			}
			if (action === "bibliography") {
				const b = bibliography(s);
				return json(200, { bibliography: b.text, bibliographyDetail: b.detail });
			}
			return json(404, { error: "not found" });
		} catch (e) {
			return json(422, { error: e instanceof Error ? e.message : String(e) });
		}
	};
}

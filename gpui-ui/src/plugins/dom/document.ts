// createPluginDocument / createPluginWindow / parsePluginMarkup, the fake Zotero main window (known anchors) and the globals a
// window carries (HTMLElement, MozXULElement, Event classes, customElements, DOMParser, timers, ...).
import {
	HTML_NS,
	XUL_NS,
	type CreatePluginDocument,
	type CreatePluginWindow,
	type ParsePluginMarkup,
	type PluginDocument,
	type PluginElement,
	type PluginNode,
	type PluginWindow,
} from "../contract";
import { domHooks } from "./hooks";
import { createDocumentL10n, documentHostL10n } from "./l10n";
import {
	CommentImpl,
	DocumentImpl,
	DomEvent,
	ElementImpl,
	EventTargetBase,
	FragmentImpl,
	HTMLElementImpl,
	NodeImpl,
	TextImpl,
	XULElementImpl,
	serialize,
} from "./nodes";
import { parseMarkup } from "./parser";

// ------------------------------------------------------------------------------------------------ main window skeleton

/** An element of Zotero's main window that plugins look up by id, and where it sits (parent id; null = body). */
interface AnchorSpec {
	id: string;
	tag: string;
	parent: string | null;
	/** what a plugin is expected to put there, for the integration step (menu entries, toolbar buttons, panes) */
	role: "menu" | "toolbar" | "pane" | "container";
}
/** The ids the corpus (and common Zotero plugins) query in the main window. Anything not listed returns null from getElementById. */
export const MAIN_WINDOW_ANCHORS: readonly AnchorSpec[] = [
	{ id: "main-menubar", tag: "menubar", parent: null, role: "container" },
	{ id: "menu_File", tag: "menu", parent: "main-menubar", role: "container" },
	{ id: "menu_FilePopup", tag: "menupopup", parent: "menu_File", role: "menu" },
	{ id: "menu_Edit", tag: "menu", parent: "main-menubar", role: "container" },
	{ id: "menu_EditPopup", tag: "menupopup", parent: "menu_Edit", role: "menu" },
	{ id: "menu_View", tag: "menu", parent: "main-menubar", role: "container" },
	{ id: "menu_viewPopup", tag: "menupopup", parent: "menu_View", role: "menu" },
	{ id: "menu_Tools", tag: "menu", parent: "main-menubar", role: "container" },
	{ id: "menu_ToolsPopup", tag: "menupopup", parent: "menu_Tools", role: "menu" },
	{ id: "menu_Help", tag: "menu", parent: "main-menubar", role: "container" },
	{ id: "menu_HelpPopup", tag: "menupopup", parent: "menu_Help", role: "menu" },
	{ id: "zotero-pane", tag: "vbox", parent: null, role: "container" },
	{ id: "zotero-collections-pane", tag: "vbox", parent: "zotero-pane", role: "pane" },
	{ id: "zotero-collections-toolbar", tag: "hbox", parent: "zotero-collections-pane", role: "toolbar" },
	{ id: "zotero-collections-tree", tag: "div", parent: "zotero-collections-pane", role: "pane" },
	{ id: "zotero-items-pane", tag: "vbox", parent: "zotero-pane", role: "pane" },
	{ id: "zotero-items-toolbar", tag: "hbox", parent: "zotero-items-pane", role: "toolbar" },
	{ id: "zotero-tb-add-note", tag: "toolbarbutton", parent: "zotero-items-toolbar", role: "toolbar" },
	{ id: "zotero-tb-attachment-add", tag: "toolbarbutton", parent: "zotero-items-toolbar", role: "toolbar" },
	{ id: "zotero-tb-search", tag: "hbox", parent: "zotero-items-toolbar", role: "toolbar" },
	{ id: "zotero-items-tree", tag: "div", parent: "zotero-items-pane", role: "pane" },
	{ id: "zotero-item-pane", tag: "vbox", parent: "zotero-pane", role: "pane" },
	{ id: "zotero-view-item", tag: "item-details", parent: "zotero-item-pane", role: "pane" }, // body.closest("item-details") finds it
	{ id: "zotero-context-pane", tag: "vbox", parent: "zotero-pane", role: "pane" },
	{ id: "zotero-itemmenu", tag: "menupopup", parent: "zotero-pane", role: "menu" },
	{ id: "zotero-collectionmenu", tag: "menupopup", parent: "zotero-pane", role: "menu" },
	{ id: "zotero-tabs-menu-panel", tag: "menupopup", parent: "zotero-pane", role: "menu" },
	{ id: "tabs-deck", tag: "deck", parent: "zotero-pane", role: "container" },
];

export interface MainWindowAnchors {
	/** the ids of all known anchors */
	ids(): string[];
	has(id: string): boolean;
	role(id: string): AnchorSpec["role"] | null;
	/** what plugins added under the anchor (elements that were not part of the skeleton), in order */
	injections(id: string): PluginElement[];
	/** every anchor that has injections */
	all(): { id: string; role: AnchorSpec["role"]; nodes: PluginElement[] }[];
	/** called (with the anchor id) whenever the children of a known anchor change; returns an unsubscribe function */
	onChange(cb: (anchorId: string) => void): () => void;
}
const anchorsOf = new WeakMap<object, MainWindowAnchors>();

function buildMainWindow(doc: DocumentImpl): MainWindowAnchors {
	const byId = new Map<string, ElementImpl>();
	const specs = new Map(MAIN_WINDOW_ANCHORS.map((s) => [s.id, s]));
	for (const s of MAIN_WINDOW_ANCHORS) {
		const el = s.tag === "div" ? doc.createElementNS(HTML_NS, "div") : doc.createXULElement(s.tag);
		el.setAttribute("id", s.id);
		byId.set(s.id, el);
		(s.parent ? byId.get(s.parent)! : doc.body!).appendChild(el);
	}
	const builtin = new WeakSet<object>();
	const mark = (n: NodeImpl) => {
		builtin.add(n);
		n._kids.forEach(mark);
	};
	mark(doc.documentElement);
	const injections = (id: string): PluginElement[] => (byId.get(id)?.children ?? []).filter((c) => !builtin.has(c));
	const api: MainWindowAnchors = {
		ids: () => [...byId.keys()],
		has: (id) => byId.has(id),
		role: (id) => specs.get(id)?.role ?? null,
		injections,
		all: () =>
			[...byId.keys()].map((id) => ({ id, role: specs.get(id)!.role, nodes: injections(id) })).filter((a) => a.nodes.length > 0),
		onChange(cb) {
			const ids = new Map<object, string>([...byId].map(([id, el]) => [el, id]));
			return doc.onMutation((target, kind) => {
				const id = ids.get(target);
				if (id && kind === "children") cb(id);
			});
		},
	};
	return api;
}

/** The anchors of a "xul" document made by createPluginDocument; null for any other document. */
export const mainWindowAnchors = (doc: PluginDocument): MainWindowAnchors | null => anchorsOf.get(doc) ?? null;

// ------------------------------------------------------------------------------------------------ document

export const createPluginDocument: CreatePluginDocument = (opts) => {
	const doc = new DocumentImpl(opts.kind, opts.url ?? (opts.kind === "xul" ? "chrome://zotero/content/zotero.xhtml" : "about:blank"));
	doc._l10n = createDocumentL10n(doc, opts.l10n);
	if (opts.kind === "xul") anchorsOf.set(doc, buildMainWindow(doc));
	return doc;
};

export const parsePluginMarkup: ParsePluginMarkup = (doc, markup, kind) => parseMarkup(doc, markup, kind);

// ------------------------------------------------------------------------------------------------ window

const NODE_CONSTANTS = {
	ELEMENT_NODE: 1,
	TEXT_NODE: 3,
	COMMENT_NODE: 8,
	DOCUMENT_NODE: 9,
	DOCUMENT_FRAGMENT_NODE: 11,
};
Object.assign(NodeImpl, NODE_CONSTANTS);
Object.assign(NodeImpl.prototype, NODE_CONSTANTS);

/** `instanceof window.HTMLInputElement` etc.: matches by local name. */
function tagClass(...tags: string[]): unknown {
	return class {
		static [Symbol.hasInstance](o: unknown): boolean {
			return o instanceof ElementImpl && o.namespaceURI === HTML_NS && (tags.length === 0 || tags.includes(o.localName));
		}
	};
}

const platform =
	typeof process !== "undefined"
		? process.platform === "win32"
			? "Win32"
			: process.platform === "darwin"
				? "MacIntel"
				: "Linux x86_64"
		: "Win32";

class WindowImpl extends EventTargetBase {
	closed = false;
	[global: string]: unknown;
	constructor(readonly document: DocumentImpl) {
		super();
	}
}

export const createPluginWindow: CreatePluginWindow = (docIn, extra) => {
	const doc = docIn as unknown as DocumentImpl;
	const win = new WindowImpl(doc);
	const timers = new Set<ReturnType<typeof setTimeout>>();
	const intervals = new Set<ReturnType<typeof setInterval>>();

	class WinHTMLElement extends HTMLElementImpl {}
	class WinXULElement extends XULElementImpl {
		static insertFTLIfNeeded(file: string): void {
			// Firefox adds <link rel="localization" href="file"> to the document, and plugins look it up again to remove it on shutdown
			if (!doc.querySelector(`link[rel="localization"][href="${file.replace(/"/g, '\\"')}"]`)) {
				const link = doc.createElementNS(HTML_NS, "link");
				link.setAttribute("rel", "localization");
				link.setAttribute("href", file);
				(doc.head ?? doc.documentElement).appendChild(link);
			}
			domHooks().insertFTL?.(file);
		}
		static parseXULToFragment(xul: string, entities: Record<string, string> | string[] = {}): PluginNode {
			const map = Array.isArray(entities) ? {} : entities;
			const src = Object.keys(map).length ? xul.replace(/&([\w.-]+);/g, (m, n: string) => map[n] ?? m) : xul;
			return parseMarkup(doc, src, "xhtml", true);
		}
		static implementCustomInterface(): void {}
		static get inheritedAttributes(): Record<string, string> {
			return {};
		}
	}
	doc._classes = { html: WinHTMLElement, xul: WinXULElement };

	/** Zotero's base class of its custom elements (elements/base.js), which plugins extend too: `get content()` is copied in on first
	 *  connect, then init(); disconnect empties the element and calls destroy(). */
	class XULElementBase extends WinXULElement {
		initialized = false;
		get content(): PluginNode | null {
			return null;
		}
		// an accessor pair, not a field: a subclass may override the getter (Zotero's elements) or assign it (better-notes)
		// (a plain backing property: a #private field throws when `this` is the sandbox membrane's proxy)
		_useShadowRoot = false;
		get useShadowRoot(): boolean {
			return this._useShadowRoot;
		}
		set useShadowRoot(v: boolean) {
			this._useShadowRoot = !!v;
		}
		init(): void {}
		destroy(): void {}
		_handleWindowUnload = (): void => this.destroy();
		connectedCallback(): void {
			if (this.initialized) return; // moved within the document: Zinc keeps the content (Zotero rebuilds it)
			const content = this.content;
			if (content) this.append(doc.importNode(content, true));
			WinXULElement.insertFTLIfNeeded("zotero.ftl");
			this.initialized = true;
			this.init();
		}
		disconnectedCallback(): void {
			this.replaceChildren();
			this.destroy();
			this.initialized = false;
		}
	}

	/** MutationObserver over the document's mutation feed. Records carry type and target only: the feed does not say which nodes
	 *  were added or removed or which attribute changed (addedNodes / removedNodes are empty, attributeName is null). */
	class MutationObserver {
		private subs: { target: NodeImpl; opts: Record<string, boolean | undefined> }[] = [];
		private queue: Record<string, unknown>[] = [];
		private off: (() => void) | null = null;
		constructor(private cb: (records: Record<string, unknown>[], obs: MutationObserver) => void) {}
		observe(target: NodeImpl, opts: Record<string, boolean | undefined> = {}): void {
			this.subs.push({ target, opts });
			this.off ??= doc.onMutation((t, kind) => this.record(t as NodeImpl, kind));
		}
		private record(t: NodeImpl, kind: "attr" | "children" | "text"): void {
			const type = kind === "attr" ? "attributes" : kind === "text" ? "characterData" : "childList";
			const want = this.subs.some(
				({ target, opts }) =>
					(t === target || (opts.subtree && target.contains(t))) &&
					(type === "attributes"
						? opts.attributes || opts.attributeFilter
						: type === "characterData"
							? opts.characterData
							: opts.childList),
			);
			if (!want) return;
			if (!this.queue.length)
				queueMicrotask(() => {
					const records = this.takeRecords();
					if (records.length) {
						try {
							this.cb(records, this);
						} catch (e) {
							console.error("[plugin] MutationObserver callback:", e);
						}
					}
				});
			this.queue.push({ type, target: t, addedNodes: [], removedNodes: [], attributeName: null, oldValue: null });
		}
		takeRecords(): Record<string, unknown>[] {
			return this.queue.splice(0);
		}
		disconnect(): void {
			this.off?.();
			this.off = null;
			this.subs = [];
			this.queue = [];
		}
	}

	const NativeEvent = class extends DomEvent {};
	const parserCtor = class DOMParser {
		parseFromString(str: string, type: string): PluginDocument {
			const xml = /xml/i.test(type);
			const d = new DocumentImpl(xml ? "xul" : "html");
			d._l10n = createDocumentL10n(d, documentHostL10n(doc));
			d._classes = doc._classes;
			const frag = parseMarkup(d, str, xml ? "xhtml" : "html");
			const html = (frag.childNodes as NodeImpl[]).find((n) => n instanceof ElementImpl && n.localName === "html");
			if (html) {
				d.replaceChild(html, d.documentElement);
				d.documentElement = html as ElementImpl;
			} else if (xml && frag.childNodes.filter((n) => n.nodeType === 1).length === 1) {
				const root = frag.childNodes.find((n) => n.nodeType === 1) as ElementImpl;
				d.replaceChild(root, d.documentElement);
				d.documentElement = root;
			} else d.body?.append(...frag.childNodes);
			return d;
		}
	};

	const globals: Record<string, unknown> = {
		window: win,
		self: win,
		top: win,
		parent: win,
		frames: win,
		HTMLElement: WinHTMLElement,
		XULElement: WinXULElement,
		MozXULElement: WinXULElement,
		XULElementBase,
		MutationObserver,
		HTMLCollection: Array,
		NodeList: Array,
		NodeFilter: { SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1, SHOW_TEXT: 4, FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3 },
		Element: ElementImpl,
		Node: NodeImpl,
		Text: TextImpl,
		Comment: CommentImpl,
		DocumentFragment: FragmentImpl,
		Document: DocumentImpl,
		HTMLDocument: DocumentImpl,
		Event: NativeEvent,
		CustomEvent: class CustomEvent extends DomEvent {},
		MouseEvent: class MouseEvent extends DomEvent {},
		KeyboardEvent: class KeyboardEvent extends DomEvent {},
		InputEvent: class InputEvent extends DomEvent {},
		FocusEvent: class FocusEvent extends DomEvent {},
		UIEvent: class UIEvent extends DomEvent {},
		HTMLInputElement: tagClass("input"),
		HTMLButtonElement: tagClass("button"),
		HTMLTextAreaElement: tagClass("textarea"),
		HTMLSelectElement: tagClass("select"),
		HTMLOptionElement: tagClass("option"),
		HTMLAnchorElement: tagClass("a"),
		HTMLImageElement: tagClass("img"),
		HTMLDivElement: tagClass("div"),
		HTMLSpanElement: tagClass("span"),
		HTMLLabelElement: tagClass("label"),
		HTMLIFrameElement: tagClass("iframe"),
		HTMLCanvasElement: tagClass("canvas"),
		HTMLLinkElement: tagClass("link"),
		HTMLStyleElement: tagClass("style"),
		HTMLScriptElement: tagClass("script"),
		HTMLTableElement: tagClass("table"),
		customElements: doc.customElements,
		DOMParser: parserCtor,
		XMLSerializer: class XMLSerializer {
			serializeToString(n: PluginNode): string {
				return serialize(n as unknown as NodeImpl);
			}
		},
		setTimeout: (fn: (...a: unknown[]) => void, ms?: number, ...a: unknown[]) => {
			const t = setTimeout(() => {
				timers.delete(t);
				fn(...a);
			}, ms);
			timers.add(t);
			return t;
		},
		clearTimeout: (t: ReturnType<typeof setTimeout>) => {
			timers.delete(t);
			clearTimeout(t);
		},
		setInterval: (fn: (...a: unknown[]) => void, ms?: number, ...a: unknown[]) => {
			const t = setInterval(() => fn(...a), ms);
			intervals.add(t);
			return t;
		},
		clearInterval: (t: ReturnType<typeof setInterval>) => {
			intervals.delete(t);
			clearInterval(t);
		},
		requestAnimationFrame: (fn: (t: number) => void) => {
			const t = setTimeout(() => {
				timers.delete(t);
				fn(Date.now());
			}, 16);
			timers.add(t);
			return t;
		},
		cancelAnimationFrame: (t: ReturnType<typeof setTimeout>) => {
			timers.delete(t);
			clearTimeout(t);
		},
		requestIdleCallback: (fn: (d: { timeRemaining(): number; didTimeout: boolean }) => void) => {
			const t = setTimeout(() => {
				timers.delete(t);
				fn({ timeRemaining: () => 10, didTimeout: false });
			}, 1);
			timers.add(t);
			return t;
		},
		cancelIdleCallback: (t: ReturnType<typeof setTimeout>) => clearTimeout(t),
		getComputedStyle: (el: ElementImpl) => el.style,
		matchMedia: (q: string) => ({
			matches: false,
			media: q,
			addEventListener() {},
			removeEventListener() {},
			addListener() {},
			removeListener() {},
		}),
		getSelection: () => ({ rangeCount: 0, isCollapsed: true, toString: () => "", removeAllRanges() {}, addRange() {} }),
		alert: () => {},
		confirm: () => false,
		prompt: () => null,
		focus: () => {},
		blur: () => {},
		scrollTo: () => {},
		innerWidth: 1280,
		innerHeight: 800,
		outerWidth: 1280,
		outerHeight: 800,
		devicePixelRatio: 1,
		location: { href: doc.url, protocol: new URL(doc.url, "about:blank").protocol, hash: "", search: "" },
		navigator: {
			language: "en-US",
			languages: ["en-US"],
			userAgent: `Mozilla/5.0 (Zinc) Gecko/20100101 Firefox/140.0`,
			platform,
			appVersion: "5.0",
			onLine: true,
		},
		URL,
		URLSearchParams,
		TextEncoder,
		TextDecoder,
		AbortController,
		Blob,
		btoa: (s: string) => btoa(s),
		atob: (s: string) => atob(s),
		performance: { now: () => performance.now() },
		close() {
			win.closed = true;
			for (const t of timers) clearTimeout(t);
			for (const t of intervals) clearInterval(t);
			timers.clear();
			intervals.clear();
			win.dispatchEvent(new DomEvent("unload"));
		},
	};
	Object.assign(win, globals, extra);
	doc.defaultView = win as unknown as PluginWindow;
	return win as unknown as PluginWindow;
};

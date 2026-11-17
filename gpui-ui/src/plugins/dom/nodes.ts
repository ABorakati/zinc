// The DOM tree: Node / Element / Text / Comment / DocumentFragment / Document with events, attributes, classList, style,
// innerHTML and selectors. No rendering here: every change calls DocumentImpl._emit(target, kind) and the renderer (render.tsx)
// listens through document.onMutation. Only what plugins (and the corpus) actually touch is implemented.
import {
	HTML_NS,
	XUL_NS,
	type PluginDocument,
	type PluginElement,
	type PluginEvent,
	type PluginListener,
	type PluginNode,
} from "../contract";
import { parseDeclarations } from "./cssparse";
import { domHooks } from "./hooks";
import { parseMarkup } from "./parser";
import { queryAll, matches as selMatches, type SelNode } from "./selector";

export type MutationKind = "attr" | "children" | "text";

// ------------------------------------------------------------------------------------------------ events

export class DomEvent implements PluginEvent {
	type: string;
	target: PluginNode | null = null;
	currentTarget: PluginNode | null = null;
	bubbles: boolean;
	cancelable: boolean;
	composed = false;
	defaultPrevented = false;
	detail?: unknown;
	eventPhase = 0;
	isTrusted = false;
	timeStamp = Date.now();
	/** @internal */ _stop = false;
	/** @internal */ _stopImmediate = false;
	/** @internal */ _path: EventTargetBase[] = [];
	[extra: string]: unknown;
	constructor(type: string, init: Record<string, unknown> = {}) {
		this.type = type;
		this.bubbles = !!init.bubbles;
		this.cancelable = !!init.cancelable;
		// MouseEvent / KeyboardEvent / InputEvent / CustomEvent fields (key, clientX, detail, ...) ride along
		for (const [k, v] of Object.entries(init)) if (!(k in this) || k === "detail") this[k] = v;
	}
	preventDefault(): void {
		this.defaultPrevented = true;
	}
	stopPropagation(): void {
		this._stop = true;
	}
	stopImmediatePropagation(): void {
		this._stop = true;
		this._stopImmediate = true;
	}
	composedPath(): PluginNode[] {
		return this._path.filter((p): p is NodeImpl => p instanceof NodeImpl);
	}
	/** document.createEvent(...).initEvent(type, bubbles, cancelable) */
	initEvent(type: string, bubbles = false, cancelable = false): void {
		this.type = type;
		this.bubbles = bubbles;
		this.cancelable = cancelable;
	}
	initCustomEvent(type: string, bubbles = false, cancelable = false, detail?: unknown): void {
		this.initEvent(type, bubbles, cancelable);
		this.detail = detail;
	}
}

interface ListenerRec {
	fn: PluginListener;
	capture: boolean;
	once: boolean;
}

/** addEventListener / dispatchEvent with capture, target and bubble phases; shared by nodes and the window. */
export class EventTargetBase {
	private _ls = new Map<string, ListenerRec[]>();
	/** the next target up the event path (parent node; document -> window) */
	protected _eventParent(): EventTargetBase | null {
		return null;
	}
	addEventListener(type: string, fn: PluginListener, opts?: boolean | { capture?: boolean; once?: boolean }): void {
		if (!fn) return;
		const capture = typeof opts === "boolean" ? opts : !!opts?.capture;
		const once = typeof opts === "object" && !!opts?.once;
		const list = this._ls.get(type) ?? [];
		if (list.some((l) => l.fn === fn && l.capture === capture)) return;
		list.push({ fn, capture, once });
		this._ls.set(type, list);
		this._listenersChanged();
	}
	/** Does anything listen for `type` here (addEventListener or an `on<type>` handler)? The renderer wires only elements that do. */
	hasListener(type: string): boolean {
		return (this._ls.get(type)?.length ?? 0) > 0 || typeof (this as unknown as Record<string, unknown>)["on" + type] === "function";
	}
	/** @internal elements tell the renderer to re-read hasListener */
	protected _listenersChanged(): void {}
	removeEventListener(type: string, fn: PluginListener, opts?: boolean | { capture?: boolean }): void {
		const capture = typeof opts === "boolean" ? opts : !!opts?.capture;
		const list = this._ls.get(type);
		if (!list) return;
		const i = list.findIndex((l) => l.fn === fn && l.capture === capture);
		if (i >= 0) {
			list.splice(i, 1);
			this._listenersChanged();
		}
	}
	/** @internal */
	_invoke(e: DomEvent, phase: "capture" | "bubble" | "target"): void {
		if (phase !== "capture") {
			const h = (this as unknown as Record<string, unknown>)["on" + e.type];
			if (typeof h === "function") this._call(h as (ev: PluginEvent) => void, e);
		}
		const list = this._ls.get(e.type);
		if (!list) return;
		for (const l of [...list]) {
			if (e._stopImmediate) return;
			if (phase === "capture" && !l.capture) continue;
			if (phase === "bubble" && l.capture) continue;
			if (l.once) this.removeEventListener(e.type, l.fn, l.capture);
			this._call(l.fn, e);
		}
	}
	private _call(fn: PluginListener | ((ev: PluginEvent) => void), e: DomEvent): void {
		e.currentTarget = this as unknown as PluginNode;
		try {
			if (typeof fn === "function") fn.call(this, e);
			else fn.handleEvent(e);
		} catch (err) {
			// a throwing plugin listener must not break the renderer or the other listeners; surface it like the browser does
			console.error(`[plugin dom] ${e.type} listener threw:`, err);
		}
	}
	dispatchEvent(e: PluginEvent): boolean {
		const ev = e as DomEvent;
		const path: EventTargetBase[] = [];
		for (let n: EventTargetBase | null = this; n; n = n._eventParent()) path.push(n);
		ev._path = path;
		ev.target = this as unknown as PluginNode;
		ev._stop = ev._stopImmediate = false;
		ev.eventPhase = 1;
		for (let i = path.length - 1; i >= 1 && !ev._stop; i--) path[i]._invoke(ev, "capture");
		if (!ev._stop) {
			ev.eventPhase = 2;
			path[0]._invoke(ev, "target");
		}
		if (ev.bubbles) {
			ev.eventPhase = 3;
			for (let i = 1; i < path.length && !ev._stop; i++) path[i]._invoke(ev, "bubble");
		}
		ev.eventPhase = 0;
		ev.currentTarget = null;
		return !ev.defaultPrevented;
	}
}

// ------------------------------------------------------------------------------------------------ helpers

const camelToKebab = (s: string) => (/^(webkit|moz|ms)[A-Z]/.test(s) ? "-" : "") + s.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
const kebabToCamel = (s: string) => s.replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());

const VOID = new Set(["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"]);
const escText = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const escAttr = (s: string) => s.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");

/** Serialize a node the way innerHTML/outerHTML do (HTML void elements without end tag). */
export function serialize(n: NodeImpl): string {
	if (n instanceof TextImpl) return escText(n.data);
	if (n instanceof CommentImpl) return `<!--${n.data}-->`;
	if (n instanceof ElementImpl) {
		const tag = n.localName;
		let s = `<${tag}`;
		for (const name of n.getAttributeNames()) s += ` ${name}="${escAttr(n.getAttribute(name) ?? "")}"`;
		if (VOID.has(tag) && n.namespaceURI === HTML_NS) return s + ">";
		return s + ">" + n._kids.map(serialize).join("") + `</${tag}>`;
	}
	return n._kids.map(serialize).join("");
}

// ------------------------------------------------------------------------------------------------ style + classList

/** el.style: camelCase properties, setProperty/getPropertyValue/removeProperty and cssText over a map. The map is canonical; the `style`
 *  attribute is derived from it (getAttribute) and parsed into it (setAttribute). */
export class StyleMap {
	readonly map = new Map<string, string>();
	constructor(private readonly owner: ElementImpl) {}
	get cssText(): string {
		return [...this.map].map(([k, v]) => `${k}: ${v};`).join(" ");
	}
	set cssText(text: string) {
		this.map.clear();
		for (const [k, v] of parseDeclarations(text)) this.map.set(k, v);
		this.owner._changed("attr");
	}
	setProperty(name: string, value: string): void {
		const k = name.startsWith("--") ? name : name.toLowerCase();
		if (value === "" || value == null) this.map.delete(k);
		else this.map.set(k, String(value).replace(/\s*!important\s*$/i, ""));
		this.owner._changed("attr");
	}
	getPropertyValue(name: string): string {
		return this.map.get(name.startsWith("--") ? name : name.toLowerCase()) ?? "";
	}
	removeProperty(name: string): string {
		const old = this.getPropertyValue(name);
		this.setProperty(name, "");
		return old;
	}
	item(i: number): string {
		return [...this.map.keys()][i] ?? "";
	}
	get length(): number {
		return this.map.size;
	}
}

function makeStyleProxy(store: StyleMap): PluginElement["style"] {
	return new Proxy(store as unknown as PluginElement["style"], {
		get(t, p) {
			if (typeof p !== "string") return undefined;
			if (p in store) {
				const v = (store as unknown as Record<string, unknown>)[p];
				return typeof v === "function" ? (v as (...a: unknown[]) => unknown).bind(store) : v;
			}
			return store.getPropertyValue(camelToKebab(p));
		},
		set(t, p, v) {
			if (typeof p !== "string") return false;
			if (p === "cssText") store.cssText = String(v);
			else store.setProperty(camelToKebab(p), v == null ? "" : String(v));
			return true;
		},
		has(t, p) {
			return typeof p === "string" && (p in store || store.map.has(camelToKebab(p)));
		},
		ownKeys() {
			return [...store.map.keys()].map(kebabToCamel);
		},
		getOwnPropertyDescriptor(t, p) {
			if (typeof p !== "string" || !store.map.has(camelToKebab(p))) return undefined;
			return { enumerable: true, configurable: true, value: store.map.get(camelToKebab(p)) };
		},
	});
}

class ClassList {
	constructor(private readonly el: ElementImpl) {}
	private get list(): string[] {
		return (this.el.getAttribute("class") ?? "").split(/\s+/).filter(Boolean);
	}
	private set(l: string[]) {
		const next = l.join(" ");
		if (next !== (this.el.getAttribute("class") ?? "")) this.el.setAttribute("class", next);
	}
	add(...c: string[]): void {
		const l = this.list;
		for (const x of c) if (x && !l.includes(x)) l.push(x);
		this.set(l);
	}
	remove(...c: string[]): void {
		this.set(this.list.filter((x) => !c.includes(x)));
	}
	toggle(c: string, on?: boolean): boolean {
		const has = this.contains(c);
		const want = on ?? !has;
		if (want && !has) this.add(c);
		else if (!want && has) this.remove(c);
		return want;
	}
	replace(a: string, b: string): boolean {
		if (!this.contains(a)) return false;
		this.set(this.list.map((x) => (x === a ? b : x)));
		return true;
	}
	contains(c: string): boolean {
		return this.list.includes(c);
	}
	item(i: number): string | null {
		return this.list[i] ?? null;
	}
	get length(): number {
		return this.list.length;
	}
	get value(): string {
		return this.el.getAttribute("class") ?? "";
	}
	toString(): string {
		return this.value;
	}
	forEach(fn: (c: string, i: number) => void): void {
		this.list.forEach(fn);
	}
	[Symbol.iterator](): Iterator<string> {
		return this.list[Symbol.iterator]();
	}
}

// ------------------------------------------------------------------------------------------------ nodes

export class NodeImpl extends EventTargetBase implements PluginNode {
	nodeType = 0;
	nodeName = "";
	parentNode: NodeImpl | null = null;
	/** @internal */ _kids: NodeImpl[] = [];
	/** @internal */ _doc: DocumentImpl | null = null;

	get childNodes(): NodeImpl[] {
		return this._kids;
	}
	get ownerDocument(): DocumentImpl | null {
		return this._doc;
	}
	/** Gecko's Node.ownerGlobal: the window of the owning document (what `event.target.ownerGlobal` in an onload handler is) */
	get ownerGlobal(): DocumentImpl["defaultView"] {
		return this._doc?.defaultView ?? null;
	}
	get parentElement(): ElementImpl | null {
		return this.parentNode instanceof ElementImpl ? this.parentNode : null;
	}
	get firstChild(): NodeImpl | null {
		return this._kids[0] ?? null;
	}
	get lastChild(): NodeImpl | null {
		return this._kids[this._kids.length - 1] ?? null;
	}
	get nextSibling(): NodeImpl | null {
		const p = this.parentNode;
		return p ? (p._kids[p._kids.indexOf(this) + 1] ?? null) : null;
	}
	get previousSibling(): NodeImpl | null {
		const p = this.parentNode;
		return p ? (p._kids[p._kids.indexOf(this) - 1] ?? null) : null;
	}
	get children(): ElementImpl[] {
		return this._kids.filter((k): k is ElementImpl => k instanceof ElementImpl);
	}
	get childElementCount(): number {
		return this.children.length;
	}
	get firstElementChild(): ElementImpl | null {
		return this.children[0] ?? null;
	}
	get lastElementChild(): ElementImpl | null {
		const c = this.children;
		return c[c.length - 1] ?? null;
	}
	get nextElementSibling(): ElementImpl | null {
		for (let n = this.nextSibling; n; n = n.nextSibling) if (n instanceof ElementImpl) return n;
		return null;
	}
	get previousElementSibling(): ElementImpl | null {
		for (let n = this.previousSibling; n; n = n.previousSibling) if (n instanceof ElementImpl) return n;
		return null;
	}
	get isConnected(): boolean {
		let n: NodeImpl = this;
		while (n.parentNode) n = n.parentNode;
		return n.nodeType === 9;
	}
	get textContent(): string | null {
		return this._kids.map((k) => (k instanceof CommentImpl ? "" : k.textContent)).join("");
	}
	set textContent(v: string | null) {
		this._replaceAll(v ? [this._doc!.createTextNode(String(v))] : []);
	}
	get nodeValue(): string | null {
		return null;
	}
	hasChildNodes(): boolean {
		return this._kids.length > 0;
	}
	contains(n: PluginNode | null): boolean {
		for (let x = n as NodeImpl | null; x; x = x.parentNode) if (x === this) return true;
		return false;
	}
	getRootNode(): NodeImpl {
		let n: NodeImpl = this;
		while (n.parentNode) n = n.parentNode;
		return n;
	}
	protected _eventParent(): EventTargetBase | null {
		return this.parentNode ?? (this instanceof DocumentImpl ? (this.defaultView as unknown as EventTargetBase | null) : null);
	}
	/** @internal tell the document something under this node changed */
	_changed(kind: MutationKind): void {
		this._doc?._emit(this, kind);
	}
	/** @internal give the subtree to `doc` (appendChild of a foreign node, importNode) */
	_adopt(doc: DocumentImpl | null): void {
		if (this._doc === doc) return;
		this._doc = doc;
		for (const k of this._kids) k._adopt(doc);
	}
	/** @internal custom-element lifecycle for a whole subtree entering/leaving a document */
	_setConnected(on: boolean): void {
		if (this instanceof ElementImpl) on ? this._connectedCallback() : this._disconnectedCallback();
		for (const k of [...this._kids]) k._setConnected(on);
	}
	private _checkInsert(child: NodeImpl): void {
		if (!(child instanceof NodeImpl)) throw new TypeError("not a Node");
		if (child.contains(this)) throw new DOMException("The new child contains the parent", "HierarchyRequestError");
	}
	insertBefore<T extends PluginNode>(child: T, ref: PluginNode | null): T {
		const c = child as unknown as NodeImpl;
		this._checkInsert(c);
		if (c === (ref as unknown)) return child;
		if (c instanceof FragmentImpl) {
			const kids = [...c._kids];
			for (const k of kids) this.insertBefore(k, ref);
			return child;
		}
		const wasConnected = c.isConnected;
		c.parentNode?._detach(c, false);
		let at = ref ? this._kids.indexOf(ref as unknown as NodeImpl) : this._kids.length;
		if (at < 0) throw new DOMException("The reference node is not a child of this node", "NotFoundError");
		this._kids.splice(at, 0, c);
		c.parentNode = this;
		c._adopt(this._doc ?? (this instanceof DocumentImpl ? this : null));
		this._changed("children");
		const nowConnected = this.isConnected;
		if (nowConnected && !wasConnected) c._setConnected(true);
		else if (!nowConnected && wasConnected) c._setConnected(false);
		return child;
	}
	appendChild<T extends PluginNode>(child: T): T {
		return this.insertBefore(child, null);
	}
	/** @internal remove `c` from this node's list without notifying connection changes unless `notify` */
	_detach(c: NodeImpl, notify: boolean): void {
		const i = this._kids.indexOf(c);
		if (i < 0) return;
		const wasConnected = c.isConnected;
		this._kids.splice(i, 1);
		c.parentNode = null;
		this._changed("children");
		if (notify && wasConnected) c._setConnected(false);
	}
	removeChild<T extends PluginNode>(child: T): T {
		const c = child as unknown as NodeImpl;
		if (c.parentNode !== this) throw new DOMException("The node to be removed is not a child of this node", "NotFoundError");
		this._detach(c, true);
		return child;
	}
	replaceChild<T extends PluginNode>(next: PluginNode, old: T): T {
		this.insertBefore(next, old);
		this.removeChild(old);
		return old;
	}
	remove(): void {
		this.parentNode?.removeChild(this);
	}
	/** @internal replace all children at once (one mutation notification) */
	_replaceAll(next: NodeImpl[]): void {
		const wasConnected = this.isConnected;
		const old = this._kids;
		for (const k of old) k.parentNode = null;
		this._kids = [];
		for (const n of next) {
			if (n instanceof FragmentImpl) {
				for (const k of [...n._kids]) {
					n._kids.splice(n._kids.indexOf(k), 1);
					k.parentNode = this;
					this._kids.push(k);
				}
				continue;
			}
			n.parentNode?._detach(n, false);
			n.parentNode = this;
			this._kids.push(n);
		}
		for (const k of this._kids) k._adopt(this._doc);
		this._changed("children");
		if (wasConnected) {
			for (const k of old) if (k.parentNode === null) k._setConnected(false);
			for (const k of this._kids) k._setConnected(true);
		}
	}
	replaceChildren(...nodes: (PluginNode | string)[]): void {
		this._replaceAll(nodes.map((n) => this._toNode(n)));
	}
	protected _toNode(n: PluginNode | string): NodeImpl {
		return typeof n === "string" ? this._doc!.createTextNode(n) : (n as unknown as NodeImpl);
	}
	append(...nodes: (PluginNode | string)[]): void {
		for (const n of nodes) this.appendChild(this._toNode(n));
	}
	prepend(...nodes: (PluginNode | string)[]): void {
		const first = this._kids[0] ?? null;
		for (const n of nodes) this.insertBefore(this._toNode(n), first);
	}
	before(...nodes: (PluginNode | string)[]): void {
		const p = this.parentNode;
		if (p) for (const n of nodes) p.insertBefore(this._toNode(n), this);
	}
	after(...nodes: (PluginNode | string)[]): void {
		const p = this.parentNode;
		if (!p) return;
		const next = this.nextSibling;
		for (const n of nodes) p.insertBefore(this._toNode(n), next);
	}
	replaceWith(...nodes: (PluginNode | string)[]): void {
		const p = this.parentNode;
		if (!p) return;
		const next = this.nextSibling;
		p.removeChild(this);
		for (const n of nodes) p.insertBefore(this._toNode(n), next);
	}
	querySelector(sel: string): ElementImpl | null {
		return (queryAll(this as unknown as SelNode, sel, true)[0] as unknown as ElementImpl) ?? null;
	}
	querySelectorAll(sel: string): ElementImpl[] {
		return queryAll(this as unknown as SelNode, sel) as unknown as ElementImpl[];
	}
	getElementsByTagName(tag: string): ElementImpl[] {
		const t = tag.toLowerCase();
		return this.querySelectorAll(t === "*" ? "*" : t);
	}
	getElementsByClassName(cls: string): ElementImpl[] {
		return this.querySelectorAll(
			cls
				.split(/\s+/)
				.filter(Boolean)
				.map((c) => "." + c)
				.join(""),
		);
	}
	cloneNode(deep = false): NodeImpl {
		const c = this._cloneShallow();
		if (deep) for (const k of this._kids) c.appendChild(k.cloneNode(true));
		return c;
	}
	protected _cloneShallow(): NodeImpl {
		throw new Error("abstract");
	}
	isEqualNode(o: PluginNode | null): boolean {
		return !!o && serialize(this) === serialize(o as unknown as NodeImpl);
	}
	isSameNode(o: PluginNode | null): boolean {
		return this === (o as unknown);
	}
}

export class TextImpl extends NodeImpl {
	nodeType = 3;
	nodeName = "#text";
	private _data: string;
	constructor(doc: DocumentImpl, data: string) {
		super();
		this._doc = doc;
		this._data = data;
	}
	get data(): string {
		return this._data;
	}
	set data(v: string) {
		this._data = v == null ? "" : String(v);
		this._changed("text");
	}
	get textContent(): string | null {
		return this._data;
	}
	set textContent(v: string | null) {
		this.data = v as string;
	}
	get nodeValue(): string | null {
		return this.data;
	}
	set nodeValue(v: string | null) {
		this.textContent = v;
	}
	get length(): number {
		return this.data.length;
	}
	get wholeText(): string {
		return this.data;
	}
	protected _cloneShallow(): NodeImpl {
		return new TextImpl(this._doc!, this.data);
	}
}

export class CommentImpl extends NodeImpl {
	nodeType = 8;
	nodeName = "#comment";
	constructor(
		doc: DocumentImpl,
		public data: string,
	) {
		super();
		this._doc = doc;
	}
	get textContent(): string | null {
		return this.data;
	}
	set textContent(v: string | null) {
		this.data = v == null ? "" : String(v);
	}
	get nodeValue(): string | null {
		return this.data;
	}
	protected _cloneShallow(): NodeImpl {
		return new CommentImpl(this._doc!, this.data);
	}
}

export class FragmentImpl extends NodeImpl {
	nodeType = 11;
	nodeName = "#document-fragment";
	constructor(doc: DocumentImpl) {
		super();
		this._doc = doc;
	}
	getElementById(id: string): ElementImpl | null {
		return this.querySelector(`[id="${id.replace(/"/g, '\\"')}"]`);
	}
	protected _cloneShallow(): NodeImpl {
		return new FragmentImpl(this._doc!);
	}
}

// ------------------------------------------------------------------------------------------------ elements

interface ElementCtx {
	doc: DocumentImpl;
	ns: string | null;
	local: string;
}
/** set by createElement while it runs a custom element's constructor (the class calls super() with no arguments) */
let pendingCtx: ElementCtx | null = null;
/** registries to look up a constructor's tag for a plain `new MyElement()` */
const registries = new Set<CustomElementRegistry>();

const BOOL_ATTRS = ["hidden", "disabled", "checked", "selected", "readonly", "open", "multiple", "required", "autofocus"] as const;

export class ElementImpl extends NodeImpl implements PluginElement {
	nodeType = 1;
	readonly namespaceURI: string | null;
	readonly localName: string;
	/** @internal */ _attrs = new Map<string, string>();
	/** @internal */ _styleStore: StyleMap;
	private _styleProxy: PluginElement["style"];
	private _classList = new ClassList(this);
	private _dataset: Record<string, string> | null = null;
	/** @internal l10n translated (data-l10n-id resolved) */
	_l10nDone = false;
	[prop: string]: unknown;
	// boolean attribute reflections, defined on the prototype below (declared here for typing only)
	declare hidden: boolean;
	declare disabled: boolean;
	declare checked: boolean;
	declare selected: boolean;
	declare open: boolean;
	declare readOnly: boolean;
	declare multiple: boolean;
	declare required: boolean;
	declare autofocus: boolean;

	constructor(doc?: DocumentImpl, ns?: string | null, local?: string) {
		super();
		let ctx: ElementCtx | null = doc ? { doc, ns: ns ?? null, local: local! } : pendingCtx;
		pendingCtx = null;
		if (!ctx) {
			for (const r of registries) {
				const tag = r.tagOf(new.target);
				if (tag) {
					ctx = {
						doc: r.doc,
						ns: r.doc.kind === "xul" && new.target.prototype instanceof XULElementImpl ? XUL_NS : HTML_NS,
						local: tag,
					};
					break;
				}
			}
		}
		if (!ctx) throw new TypeError("Illegal constructor");
		this._doc = ctx.doc;
		this.namespaceURI = ctx.ns;
		this.localName = ctx.local;
		this._styleStore = new StyleMap(this);
		this._styleProxy = makeStyleProxy(this._styleStore);
		this.nodeName = this.tagName;
	}

	get tagName(): string {
		return this.namespaceURI === HTML_NS && this._doc?.kind === "html" ? this.localName.toUpperCase() : this.localName;
	}
	get style(): PluginElement["style"] {
		return this._styleProxy;
	}
	get classList(): ClassList {
		return this._classList;
	}
	get dataset(): Record<string, string> {
		return (this._dataset ??= new Proxy({} as Record<string, string>, {
			get: (_t, p) => (typeof p === "string" ? (this.getAttribute("data-" + camelToKebab(p)) ?? undefined) : undefined),
			set: (_t, p, v) => (typeof p === "string" ? (this.setAttribute("data-" + camelToKebab(p), String(v)), true) : false),
			deleteProperty: (_t, p) => (typeof p === "string" ? (this.removeAttribute("data-" + camelToKebab(p)), true) : false),
			has: (_t, p) => typeof p === "string" && this.hasAttribute("data-" + camelToKebab(p)),
			ownKeys: () =>
				this.getAttributeNames()
					.filter((n) => n.startsWith("data-"))
					.map((n) => kebabToCamel(n.slice(5))),
			getOwnPropertyDescriptor: (_t, p) =>
				typeof p === "string" && this.hasAttribute("data-" + camelToKebab(p))
					? { enumerable: true, configurable: true, value: this.getAttribute("data-" + camelToKebab(p)) }
					: undefined,
		}));
	}

	private _key(name: string): string {
		return this.namespaceURI === HTML_NS || this._doc?.kind === "html" ? name.toLowerCase() : name;
	}
	getAttribute(name: string): string | null {
		const k = this._key(name);
		if (k === "style") return this._styleStore.map.size ? this._styleStore.cssText : null;
		return this._attrs.get(k) ?? null;
	}
	hasAttribute(name: string): boolean {
		return this.getAttribute(name) !== null;
	}
	getAttributeNames(): string[] {
		const names = [...this._attrs.keys()];
		if (this._styleStore.map.size) names.push("style");
		return names;
	}
	setAttribute(name: string, value: string): void {
		const k = this._key(name);
		const v = String(value);
		if (k === "style") {
			this._styleStore.cssText = v;
			return;
		}
		const old = this._attrs.get(k) ?? null;
		this._attrs.set(k, v);
		if (old !== v) {
			this._changed("attr");
			this._attrChanged(k, old, v);
		}
	}
	setAttributeNS(_ns: string | null, name: string, value: string): void {
		this.setAttribute(name.includes(":") ? name.slice(name.indexOf(":") + 1) : name, value);
	}
	getAttributeNS(_ns: string | null, name: string): string | null {
		return this.getAttribute(name);
	}
	removeAttribute(name: string): void {
		const k = this._key(name);
		if (k === "style") {
			if (this._styleStore.map.size) this._styleStore.cssText = "";
			return;
		}
		const old = this._attrs.get(k);
		if (this._attrs.delete(k)) {
			this._changed("attr");
			this._attrChanged(k, old ?? null, null);
		}
	}
	toggleAttribute(name: string, force?: boolean): boolean {
		const has = this.hasAttribute(name);
		const want = force ?? !has;
		if (want && !has) this.setAttribute(name, "");
		else if (!want && has) this.removeAttribute(name);
		return want;
	}
	private _attrChanged(name: string, old: string | null, value: string | null): void {
		if (name === "data-l10n-id" || name === "data-l10n-args") {
			this._l10nDone = false;
			this._doc?._translate(this);
		}
		const observed = (this.constructor as unknown as { observedAttributes?: string[] }).observedAttributes;
		const cb = this["attributeChangedCallback"];
		if (observed?.includes(name) && typeof cb === "function")
			(cb as (n: string, o: string | null, v: string | null) => void).call(this, name, old, value);
	}
	protected _listenersChanged(): void {
		this._changed("attr");
	}
	/** @internal */ _connectedCallback(): void {
		const f = this["connectedCallback"];
		if (typeof f === "function") (f as () => void).call(this);
	}
	/** @internal */ _disconnectedCallback(): void {
		const f = this["disconnectedCallback"];
		if (typeof f === "function") (f as () => void).call(this);
	}

	get id(): string {
		return this._attrs.get("id") ?? "";
	}
	set id(v: string) {
		this.setAttribute("id", v);
	}
	get className(): string {
		return this._attrs.get("class") ?? "";
	}
	set className(v: string) {
		this.setAttribute("class", v);
	}
	// value-like reflected properties: the attribute is the single source of truth (XUL does the same)
	get value(): string {
		const own = this._attrs.get("value");
		if (own !== undefined) return own;
		if (this.localName === "select" || this.localName === "menulist")
			return this.selectedItem?.getAttribute("value") ?? this.selectedItem?.textContent ?? "";
		return "";
	}
	set value(v: string) {
		// choosing by value replaces an earlier choice (an option's `selected` would otherwise keep winning in selectedIndex)
		if (this.localName === "select" || this.localName === "menulist") for (const o of this.options) if (o.selected) o.selected = false;
		this.setAttribute("value", v == null ? "" : String(v));
	}
	get label(): string {
		const own = this._attrs.get("label");
		if (own !== undefined) return own;
		if (this.localName === "menulist") return this.selectedItem?.getAttribute("label") ?? (this.selectedItem?.textContent ?? "").trim();
		return "";
	}
	set label(v: string) {
		this.setAttribute("label", v);
	}
	get title(): string {
		return this._attrs.get("title") ?? "";
	}
	set title(v: string) {
		this.setAttribute("title", v);
	}
	get src(): string {
		return this._attrs.get("src") ?? "";
	}
	set src(v: string) {
		this.setAttribute("src", v);
	}
	get href(): string {
		return this._attrs.get("href") ?? "";
	}
	set href(v: string) {
		this.setAttribute("href", v);
	}
	get type(): string {
		return this._attrs.get("type") ?? "";
	}
	set type(v: string) {
		this.setAttribute("type", v);
	}
	get name(): string {
		return this._attrs.get("name") ?? "";
	}
	set name(v: string) {
		this.setAttribute("name", v);
	}
	get placeholder(): string {
		return this._attrs.get("placeholder") ?? "";
	}
	set placeholder(v: string) {
		this.setAttribute("placeholder", v);
	}
	get tooltipText(): string {
		return this._attrs.get("tooltiptext") ?? "";
	}
	set tooltipText(v: string) {
		this.setAttribute("tooltiptext", v);
	}
	get innerText(): string {
		return this.textContent ?? "";
	}
	set innerText(v: string) {
		this.textContent = v;
	}
	/** options of a select / menulist, in order */
	get options(): ElementImpl[] {
		return this.querySelectorAll("option, menuitem");
	}
	get selectedIndex(): number {
		const o = this.options;
		const i = o.findIndex((x) => x.selected);
		if (i >= 0) return i;
		const v = this._attrs.get("value");
		if (v !== undefined) {
			const j = o.findIndex((x) => (x.getAttribute("value") ?? x.textContent) === v);
			if (j >= 0) return j;
		}
		return o.length ? 0 : -1;
	}
	set selectedIndex(i: number) {
		const o = this.options;
		o.forEach((x, k) => (x.selected = k === i));
		const sel = o[i];
		if (sel) this.setAttribute("value", sel.getAttribute("value") ?? sel.textContent ?? "");
	}
	// XUL menulist / menupopup list API (plugins fill a menulist from script: menulist.appendItem(label, value), removeAllItems())
	get itemCount(): number {
		return this.options.length;
	}
	getItemAtIndex(i: number): ElementImpl | null {
		return this.options[i] ?? null;
	}
	/** the <menupopup> items live in: the menulist's own, made on first use */
	private _itemPopup(): ElementImpl {
		if (this.localName === "menupopup") return this;
		let p = this._kids.find((k): k is ElementImpl => k instanceof ElementImpl && k.localName === "menupopup");
		if (!p) {
			p = this._doc!.createElementNS(XUL_NS, "menupopup") as ElementImpl;
			this.appendChild(p);
		}
		return p;
	}
	appendItem(label: string, value?: string): ElementImpl {
		return this.insertItemAt(this.options.length, label, value);
	}
	insertItemAt(index: number, label: string, value?: string): ElementImpl {
		const item = this._doc!.createElementNS(XUL_NS, "menuitem") as ElementImpl;
		item.setAttribute("label", String(label ?? ""));
		if (value !== undefined) item.setAttribute("value", String(value));
		const popup = this._itemPopup();
		const at = this.options[index];
		if (at && at.parentNode) at.parentNode.insertBefore(item, at);
		else popup.appendChild(item);
		return item;
	}
	removeItemAt(index: number): ElementImpl | null {
		const o = this.options[index];
		o?.parentNode?.removeChild(o);
		return o ?? null;
	}
	removeAllItems(): void {
		for (const o of this.options) o.parentNode?.removeChild(o);
		this._attrs.has("value") && this.localName === "menulist" && this.removeAttribute("value");
	}
	/** popups are drawn by the renderer when a menulist / select is clicked: opening and closing one from script does nothing */
	openPopup(): void {}
	showPopup(): void {}
	hidePopup(): void {}
	get selectedItem(): ElementImpl | null {
		return this.options[this.selectedIndex] ?? null;
	}
	set selectedItem(el: ElementImpl | null) {
		this.selectedIndex = el ? this.options.indexOf(el) : -1;
	}

	/** `parseXULToFragment`-style markup of this element's children */
	get innerHTML(): string {
		return this._kids.map(serialize).join("");
	}
	set innerHTML(markup: string) {
		const doc = this._doc!;
		const frag = parseMarkup(doc, String(markup ?? ""), doc.kind === "xul" ? "xhtml" : "html");
		this._replaceAll([...frag.childNodes] as NodeImpl[]);
	}
	get outerHTML(): string {
		return serialize(this);
	}
	insertAdjacentElement(where: string, el: PluginNode): PluginNode | null {
		switch (where.toLowerCase()) {
			case "beforebegin":
				this.parentNode?.insertBefore(el, this);
				break;
			case "afterbegin":
				this.insertBefore(el, this._kids[0] ?? null);
				break;
			case "beforeend":
				this.appendChild(el);
				break;
			case "afterend":
				this.parentNode?.insertBefore(el, this.nextSibling);
				break;
			default:
				return null;
		}
		return el;
	}
	insertAdjacentHTML(where: string, markup: string): void {
		const doc = this._doc!;
		const frag = parseMarkup(doc, markup, doc.kind === "xul" ? "xhtml" : "html");
		for (const k of [...frag.childNodes]) this.insertAdjacentElement(where, k);
	}
	closest(sel: string): ElementImpl | null {
		for (let n: NodeImpl | null = this; n instanceof ElementImpl; n = n.parentNode)
			if (selMatches(n as unknown as SelNode, sel)) return n;
		return null;
	}
	matches(sel: string): boolean {
		return selMatches(this as unknown as SelNode, sel);
	}
	focus(): void {
		const d = this._doc;
		if (!d || d.activeElement === this) return;
		d._active = this;
		this.dispatchEvent(new DomEvent("focus", { bubbles: false }));
	}
	blur(): void {
		const d = this._doc;
		if (d?._active !== this) return;
		d._active = null;
		this.dispatchEvent(new DomEvent("blur", { bubbles: false }));
	}
	click(): void {
		activate(this);
	}
	scrollIntoView(): void {}
	getBoundingClientRect(): {
		x: number;
		y: number;
		width: number;
		height: number;
		top: number;
		left: number;
		right: number;
		bottom: number;
	} {
		return { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
	}
	getClientRects(): never[] {
		return [];
	}
	attachShadow(): ElementImpl {
		// no shadow trees: the "shadow root" is a plain child container so its content still draws
		const host = this._doc!.createElementNS(HTML_NS, "div") as ElementImpl;
		this.appendChild(host);
		return host;
	}
	protected _cloneShallow(): NodeImpl {
		const c = this._doc!.createElementNS(this.namespaceURI, this.localName) as ElementImpl;
		for (const n of this.getAttributeNames()) c.setAttribute(n, this.getAttribute(n)!);
		return c;
	}
}

for (const b of BOOL_ATTRS) {
	const prop = b === "readonly" ? "readOnly" : b;
	Object.defineProperty(ElementImpl.prototype, prop, {
		get(this: ElementImpl) {
			const v = this._attrs.get(b);
			return v !== undefined && v !== "false";
		},
		set(this: ElementImpl, on: boolean) {
			if (on) this.setAttribute(b, b === "hidden" || b === "checked" || b === "selected" || b === "disabled" ? "true" : "");
			else this.removeAttribute(b);
		},
		configurable: true,
	});
}

// `el.onclick = fn` style handlers: accessors (not plain fields) so the renderer learns that the element now listens
for (const type of [
	"click",
	"dblclick",
	"mousedown",
	"mouseup",
	"mouseover",
	"mouseenter",
	"mouseleave",
	"contextmenu",
	"keydown",
	"keyup",
	"input",
	"change",
	"command",
	"focus",
	"blur",
]) {
	const slot = Symbol("on" + type);
	Object.defineProperty(ElementImpl.prototype, "on" + type, {
		get(this: Record<symbol, unknown>) {
			return this[slot] ?? null;
		},
		set(this: ElementImpl & Record<symbol, unknown>, fn: unknown) {
			this[slot] = typeof fn === "function" ? fn : null;
			this._changed("attr");
		},
		configurable: true,
	});
}

/** Base of `class X extends HTMLElement` (and of every HTML-namespace element). */
export class HTMLElementImpl extends ElementImpl {}
/** Base of `class X extends MozXULElement` / XULElement (and of every XUL-namespace element). */
export class XULElementImpl extends ElementImpl {}

const ACTIVATABLE = new Set(["button", "toolbarbutton", "menuitem", "checkbox", "radio", "menulist", "tab"]);

/** The default action of a click on `el`: checkbox/radio toggle, then "click", then XUL "command" / DOM "change", links open. */
export function activate(el: ElementImpl, init: Record<string, unknown> = {}): void {
	if (el.disabled) return;
	const type = el.type.toLowerCase();
	const tag = el.localName;
	const isCheck =
		tag === "checkbox" ||
		(tag === "input" && (type === "checkbox" || type === "radio")) ||
		(tag === "menuitem" && (type === "checkbox" || type === "radio")); // XUL checkbox menu entries flip before "command"
	const before = el.checked;
	if (isCheck) el.checked = type === "radio" ? true : !before;
	const ev = new DomEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1, ...init });
	el.dispatchEvent(ev);
	if (ev.defaultPrevented) {
		if (isCheck) el.checked = before;
		return;
	}
	if (isCheck) {
		el.dispatchEvent(new DomEvent("input", { bubbles: true }));
		el.dispatchEvent(new DomEvent("change", { bubbles: true }));
	}
	if (isCheck || ACTIVATABLE.has(tag) || (tag === "input" && (type === "button" || type === "submit"))) {
		el.dispatchEvent(new DomEvent("command", { bubbles: true, cancelable: true }));
	}
	if (tag === "a" && el.href) domHooks().openUrl?.(el.href);
}

// ------------------------------------------------------------------------------------------------ custom elements

type CustomCtor = new () => ElementImpl;
export class CustomElementRegistry {
	private defs = new Map<string, CustomCtor>();
	private waiters = new Map<string, ((c: CustomCtor) => void)[]>();
	constructor(readonly doc: DocumentImpl) {
		registries.add(this);
	}
	define(name: string, ctor: CustomCtor): void {
		if (this.defs.has(name)) throw new DOMException(`'${name}' has already been defined as a custom element`, "NotSupportedError");
		this.defs.set(name, ctor);
		this.upgrade(this.doc, name);
		for (const w of this.waiters.get(name) ?? []) w(ctor);
		this.waiters.delete(name);
	}
	get(name: string): CustomCtor | undefined {
		return this.defs.get(name);
	}
	whenDefined(name: string): Promise<CustomCtor> {
		const c = this.defs.get(name);
		if (c) return Promise.resolve(c);
		return new Promise((res) => this.waiters.set(name, [...(this.waiters.get(name) ?? []), res]));
	}
	/**
	 * Upgrade elements created before their definition (a plugin's markup parsed before its customElements.js ran). A real upgrade
	 * re-runs the constructor on the same object; here a fresh instance is built and its prototype and own fields are moved onto the
	 * existing element (fields it already has stay), then connectedCallback runs if it is in the document. Arrow-function fields keep
	 * `this` bound to the fresh instance.
	 */
	upgrade(root: NodeImpl = this.doc, only?: string): void {
		const walk = (n: NodeImpl) => {
			for (const k of [...n._kids]) {
				if (k instanceof ElementImpl && (!only || k.localName === only)) {
					const ctor = this.defs.get(k.localName);
					if (ctor && !(k instanceof ctor)) this.upgradeOne(k, ctor);
				}
				walk(k);
			}
		};
		walk(root);
	}
	private upgradeOne(el: ElementImpl, ctor: CustomCtor): void {
		let fresh: ElementImpl | null = null;
		pendingCtx = { doc: this.doc, ns: el.namespaceURI, local: el.localName };
		try {
			fresh = new ctor();
		} catch {
			return; // a constructor that throws leaves the element as it was
		} finally {
			pendingCtx = null;
		}
		Object.setPrototypeOf(el, Object.getPrototypeOf(fresh));
		for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(fresh)))
			if (!Object.hasOwn(el, k)) Object.defineProperty(el, k, d);
		if (el.isConnected) el._connectedCallback();
	}
	/** @internal */ tagOf(ctor: unknown): string | undefined {
		for (const [k, v] of this.defs) if (v === ctor) return k;
		return undefined;
	}
	/** @internal run `new Ctor()` for `tag` with the element identity pre-seeded */
	construct(tag: string, ns: string | null): ElementImpl | null {
		const ctor = this.defs.get(tag);
		if (!ctor) return null;
		pendingCtx = { doc: this.doc, ns, local: tag };
		try {
			return new ctor();
		} finally {
			pendingCtx = null;
		}
	}
}

// ------------------------------------------------------------------------------------------------ document

export class DocumentImpl extends NodeImpl implements PluginDocument {
	nodeType = 9;
	nodeName = "#document";
	readonly kind: "html" | "xul";
	documentElement!: ElementImpl;
	url: string;
	defaultView: import("../contract").PluginWindow | null = null;
	readonly customElements = new CustomElementRegistry(this);
	/** @internal */ _active: ElementImpl | null = null;
	/** @internal element classes, replaced per window so `instanceof window.HTMLElement` holds */
	_classes: { html: typeof HTMLElementImpl; xul: typeof XULElementImpl } = { html: HTMLElementImpl, xul: XULElementImpl };
	/** @internal */ _l10n: unknown = null;
	/** @internal resolves data-l10n-id for one element; set by l10n.ts */
	_translator: ((el: ElementImpl) => void) | null = null;
	private subs = new Set<(target: PluginNode, kind: MutationKind) => void>();

	constructor(kind: "html" | "xul", url = "about:blank") {
		super();
		this.kind = kind;
		this.url = url;
		this._doc = null;
		const html = this.createElementNS(HTML_NS, "html");
		this.appendChild(html);
		html.appendChild(this.createElementNS(HTML_NS, "head"));
		html.appendChild(this.createElementNS(HTML_NS, "body"));
		this.documentElement = html;
	}
	get ownerDocument(): DocumentImpl | null {
		return null;
	}
	get head(): ElementImpl | null {
		return this.documentElement.querySelector("head");
	}
	get body(): ElementImpl | null {
		return this.documentElement.querySelector("body");
	}
	get l10n(): unknown {
		return this._l10n;
	}
	get activeElement(): ElementImpl | null {
		return this._active ?? this.body;
	}
	get URL(): string {
		return this.url;
	}
	get documentURI(): string {
		return this.url;
	}
	get location(): { href: string } {
		return { href: this.url };
	}
	get readyState(): string {
		return "complete";
	}
	get contentType(): string {
		return this.kind === "html" ? "text/html" : "application/xhtml+xml";
	}
	get title(): string {
		return this.querySelector("title")?.textContent ?? "";
	}
	get textContent(): string | null {
		return null;
	}
	set textContent(_v: string | null) {}
	hasFocus(): boolean {
		return true;
	}
	createElement(tag: string): ElementImpl {
		const local = tag.includes(":") ? tag.slice(tag.indexOf(":") + 1) : tag;
		return this.createElementNS(HTML_NS, this.kind === "html" ? local.toLowerCase() : local);
	}
	createElementNS(ns: string | null, tag: string): ElementImpl {
		const local = tag.includes(":") ? tag.slice(tag.indexOf(":") + 1) : tag;
		const custom = this.customElements.construct(local, ns);
		if (custom) return custom;
		const Cls = ns === XUL_NS ? this._classes.xul : ns === HTML_NS ? this._classes.html : ElementImpl;
		return new Cls(this, ns, local);
	}
	createXULElement(tag: string): ElementImpl {
		return this.createElementNS(XUL_NS, tag);
	}
	createTextNode(text: string): TextImpl {
		return new TextImpl(this, String(text));
	}
	createComment(text: string): CommentImpl {
		return new CommentImpl(this, String(text));
	}
	createDocumentFragment(): FragmentImpl {
		return new FragmentImpl(this);
	}
	createEvent(_iface: string): DomEvent {
		return new DomEvent("");
	}
	importNode(n: PluginNode, deep = false): NodeImpl {
		const c = (n as unknown as NodeImpl).cloneNode(deep);
		c._adopt(this);
		return c;
	}
	adoptNode<T extends PluginNode>(n: T): T {
		(n as unknown as NodeImpl).remove();
		(n as unknown as NodeImpl)._adopt(this);
		return n;
	}
	getElementById(id: string): ElementImpl | null {
		const walk = (n: NodeImpl): ElementImpl | null => {
			for (const k of n._kids) {
				if (k instanceof ElementImpl) {
					if (k._attrs.get("id") === id) return k;
					const r = walk(k);
					if (r) return r;
				}
			}
			return null;
		};
		return walk(this);
	}
	elementFromPoint(): null {
		return null;
	}
	protected _cloneShallow(): NodeImpl {
		return new DocumentImpl(this.kind, this.url);
	}
	/** @internal */
	_emit(target: NodeImpl, kind: MutationKind): void {
		for (const cb of [...this.subs]) cb(target, kind);
	}
	/** @internal resolve data-l10n-id for `el` now (document.l10n translates on connect; we translate on set / on parse) */
	_translate(el: ElementImpl): void {
		this._translator?.(el);
	}
	onMutation(cb: (target: PluginNode, kind: MutationKind) => void): () => void {
		this.subs.add(cb);
		return () => {
			this.subs.delete(cb);
		};
	}
}

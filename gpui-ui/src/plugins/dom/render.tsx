// renderPluginDom: a Solid component mirroring a plugin DOM tree onto GPUIX host elements and keeping it in sync.
// Every DOM node gets two signals (attributes/style, children) that DocumentImpl mutations bump (batched into one microtask), so a
// change re-runs only the memos of the node it touched; <For> keeps the views of untouched siblings. Element -> GPUIX mapping:
// XUL/HTML containers -> div (flex), text-only elements -> text, input/textarea -> the native input, checkbox -> ui Checkbox,
// menulist/select -> a trigger + openMenu, img/image -> img, button/toolbarbutton -> a pressable div. Popups (menupopup, panel,
// tooltip), svg, canvas, iframe/browser, script/style/link are not drawn.
import { batch, createMemo, createSignal, For, onCleanup, Show, type Accessor, type JSX } from "solid-js";
import type { EventPayload, HostElement } from "@gpuix/solid";
import type { Mode, Style } from "../../contracts";
import { Checkbox } from "../../ui/controls";
import { boundsOf, mode as appMode, t as twT, tok } from "../../ui/core";
import { openMenu } from "../../ui/menu";
import { textStyle, tw } from "../../theme";
import type { RenderPluginDom } from "../contract";
import { readFileSync } from "node:fs";
import { convertDeclarations, type Converted, type TextProps } from "./css";
import { parseDeclarations, parseStylesheet, type CssRule } from "./cssparse";
import { documentHostL10n, translateTree } from "./l10n";
import { activate, DomEvent, ElementImpl, NodeImpl, TextImpl, type DocumentImpl, type MutationKind } from "./nodes";
import { domHooks } from "./hooks";
import { matchSpecificity, type SelNode } from "./selector";

// ------------------------------------------------------------------------------------------------ mutation bridge

interface Entry {
	bumpA(): void;
	bumpK(): void;
}
/** One per document: fans DocumentImpl mutations out to the views that registered for the node, once per microtask. */
class Bridge {
	private entries = new Map<NodeImpl, Set<Entry>>();
	private pending = new Map<NodeImpl, Set<MutationKind>>();
	private off: (() => void) | null = null;
	private scheduled = false;
	readonly sheetRev: Accessor<number>;
	private bumpSheet: () => void;
	/** roots whose stylesheets have rules: attribute changes then restyle everything (selectors may depend on classes/ids) */
	readonly ruleCounters = new Set<Accessor<number>>();
	constructor(private readonly doc: DocumentImpl) {
		const [rev, setRev] = createSignal(0);
		this.sheetRev = rev;
		this.bumpSheet = () => setRev((n) => n + 1);
	}
	register(node: NodeImpl, e: Entry): () => void {
		let set = this.entries.get(node);
		if (!set) this.entries.set(node, (set = new Set()));
		set.add(e);
		if (!this.off) this.off = this.doc.onMutation((target, kind) => this.queue(target as NodeImpl, kind));
		return () => {
			set.delete(e);
			if (!set.size) this.entries.delete(node);
			if (!this.entries.size && this.off) {
				this.off();
				this.off = null;
			}
		};
	}
	private queue(target: NodeImpl, kind: MutationKind): void {
		if (!this.entries.size) return;
		const k = this.pending.get(target) ?? new Set();
		k.add(kind);
		this.pending.set(target, k);
		if (!this.scheduled) {
			this.scheduled = true;
			queueMicrotask(() => this.flush());
		}
	}
	/** Apply the queued mutations now (tests and the integration step call flushPluginDom instead of awaiting a microtask). */
	flush(): void {
		this.scheduled = false;
		const pending = this.pending;
		this.pending = new Map();
		batch(() => {
			let sheets = false;
			const rules = [...this.ruleCounters].some((c) => c() > 0);
			for (const [node, kinds] of pending) {
				const own = this.entries.get(node);
				if (kinds.has("attr") || kinds.has("text")) for (const e of own ?? []) e.bumpA();
				if (kinds.has("children")) for (const e of own ?? []) e.bumpK();
				// a text node changed: its element (which may render the joined text) re-derives
				if (kinds.has("text") && node.parentNode) for (const e of this.entries.get(node.parentNode) ?? []) e.bumpK();
				const el = node instanceof ElementImpl ? node : node.parentNode;
				if (el instanceof ElementImpl && (el.localName === "style" || el.localName === "link")) sheets = true;
				else if (rules && kinds.has("attr")) sheets = true;
			}
			if (sheets) this.bumpSheet();
		});
	}
}
const bridges = new WeakMap<DocumentImpl, Bridge>();
const bridgeOf = (doc: DocumentImpl): Bridge => {
	let b = bridges.get(doc);
	if (!b) bridges.set(doc, (b = new Bridge(doc)));
	return b;
};

/** Run any queued DOM mutations into the rendered tree now. */
export function flushPluginDom(doc: object): void {
	bridges.get(doc as DocumentImpl)?.flush();
}

/** Signals for one node, bumped when it changes; unregistered with the owning component. */
function useNode(node: NodeImpl): { a: Accessor<number>; k: Accessor<number> } {
	const [a, setA] = createSignal(0, { equals: false });
	const [k, setK] = createSignal(0, { equals: false });
	const doc = node.ownerDocument ?? (node as unknown as DocumentImpl);
	const off = bridgeOf(doc).register(node, { bumpA: () => setA(0), bumpK: () => setK(0) });
	onCleanup(off);
	return { a, k };
}

// ------------------------------------------------------------------------------------------------ styling

interface Ctx {
	mode: () => Mode;
	sheetRev: Accessor<number>;
	rules: Accessor<CssRule[]>;
}
interface Inherit {
	text: TextProps;
	vars: Record<string, string>;
}

const linkCache = new Map<string, CssRule[]>();
/** Rules of every <style> and <link rel=stylesheet> in the document and in the rendered subtree (detached item-pane bodies). */
function collectRules(root: ElementImpl): CssRule[] {
	const doc = root.ownerDocument;
	const rules: CssRule[] = [];
	const seen = new Set<ElementImpl>();
	const scan = (from: NodeImpl) => {
		for (const s of from.querySelectorAll("style, link")) {
			if (seen.has(s)) continue;
			seen.add(s);
			if (s.localName === "style") rules.push(...parseStylesheet(s.textContent ?? ""));
			else if (/stylesheet/i.test(s.getAttribute("rel") ?? "")) {
				const href = s.getAttribute("href") ?? "";
				let r = linkCache.get(href);
				if (!r) {
					const css = href ? domHooks().loadStylesheet?.(href) : null;
					r = css ? parseStylesheet(css) : [];
					if (css) linkCache.set(href, r);
				}
				rules.push(...r);
			}
		}
	};
	if (doc) scan(doc);
	scan(root);
	return rules.map((r, i) => ({ ...r, order: i }));
}

/** User-agent defaults per tag, as CSS (what the tag looks like with no author style). */
const UA: Record<string, string> = {
	h1: "font-size: 20px; font-weight: 700; margin: 6px 0",
	h2: "font-size: 17px; font-weight: 700; margin: 5px 0",
	h3: "font-size: 15px; font-weight: 700; margin: 4px 0",
	h4: "font-size: 14px; font-weight: 700; margin: 4px 0",
	h5: "font-size: 13px; font-weight: 700; margin: 3px 0",
	h6: "font-size: 12px; font-weight: 700; margin: 3px 0",
	p: "margin: 4px 0",
	b: "font-weight: 700",
	strong: "font-weight: 700",
	th: "font-weight: 700; padding: 3px 6px",
	td: "padding: 3px 6px",
	a: "color: var(--accent-blue); text-decoration: underline; cursor: pointer",
	u: "text-decoration: underline",
	s: "text-decoration: line-through",
	del: "text-decoration: line-through",
	strike: "text-decoration: line-through",
	code: "font-family: monospace",
	kbd: "font-family: monospace",
	samp: "font-family: monospace",
	pre: "font-family: monospace; white-space: pre; margin: 4px 0",
	small: "font-size: 85%",
	ul: "padding-left: 16px; margin: 4px 0",
	ol: "padding-left: 16px; margin: 4px 0",
	blockquote: "padding-left: 10px; border-left: 2px solid var(--fill-tertiary); margin: 4px 0",
	table: "display: flex; flex-direction: column",
	tr: "display: flex; flex-direction: row",
	// XUL boxes lay out in a row unless vbox / orient="vertical"
	hbox: "display: flex; flex-direction: row",
	box: "display: flex; flex-direction: row",
	vbox: "display: flex; flex-direction: column",
	stack: "display: flex; flex-direction: column",
	toolbar: "display: flex; flex-direction: row; align-items: center",
	spacer: "flex-grow: 1",
	description: "white-space: normal",
	toolbarbutton: "",
};

const XUL_ALIGN: Record<string, string> = {
	start: "flex-start",
	center: "center",
	end: "flex-end",
	stretch: "stretch",
	baseline: "baseline",
};
const XUL_PACK: Record<string, string> = { start: "flex-start", center: "center", end: "flex-end" };

/** XUL layout attributes and HTML width/height attributes as declarations. */
function attrDecls(el: ElementImpl): [string, string][] {
	const out: [string, string][] = [];
	const g = (n: string) => el.getAttribute(n);
	if (g("hidden") !== null && g("hidden") !== "false") out.push(["display", "none"]);
	if (g("collapsed") === "true") out.push(["display", "none"]);
	const orient = g("orient");
	if (orient === "vertical") out.push(["flex-direction", "column"]);
	else if (orient === "horizontal") out.push(["flex-direction", "row"]);
	const flex = g("flex");
	if (flex && /^\d+$/.test(flex)) out.push(["flex", `${flex} 1 0`], ["min-width", "0"]);
	const align = g("align");
	if (align && XUL_ALIGN[align]) out.push(["align-items", XUL_ALIGN[align]]);
	const pack = g("pack");
	if (pack && XUL_PACK[pack]) out.push(["justify-content", XUL_PACK[pack]]);
	for (const [a, p] of [
		["width", "width"],
		["height", "height"],
		["minwidth", "min-width"],
		["minheight", "min-height"],
		["maxwidth", "max-width"],
		["maxheight", "max-height"],
	] as const) {
		const v = g(a);
		if (v && /^\d+(\.\d+)?(px)?$/.test(v)) out.push([p, v.endsWith("px") ? v : v + "px"]);
		else if (v && /^\d+%$/.test(v) && (a === "width" || a === "height")) out.push([p, v]);
	}
	return out;
}

function declsFor(el: ElementImpl, rules: CssRule[]): [string, string][] {
	const decls: [string, string][] = [];
	const ua = UA[el.localName];
	if (ua) decls.push(...parseDeclarations(ua));
	decls.push(...attrDecls(el));
	const matched: { spec: number; order: number; decls: [string, string][] }[] = [];
	for (const r of rules) {
		const spec = matchSpecificity(el as unknown as SelNode, r.selector);
		if (spec >= 0) matched.push({ spec, order: r.order, decls: r.decls });
	}
	matched.sort((a, b) => a.spec - b.spec || a.order - b.order);
	for (const m of matched) decls.push(...m.decls);
	decls.push(...el._styleStore.map);
	return decls;
}

function computeCss(el: ElementImpl, inh: Inherit, ctx: Ctx): Converted {
	const m = ctx.mode();
	return convertDeclarations(declsFor(el, ctx.rules()), {
		mode: m,
		fontSize: inh.text.fontSize ?? 13,
		color: inh.text.color ?? tok("foreground"),
		vars: inh.vars,
	});
}

/** Style of a GPUIX <text>: the app's text defaults + the inherited/own text properties, then box props. */
function textHostStyle(text: TextProps, box: Style, m: Mode): Style {
	const base = textStyle("", m);
	const fs = text.fontSize ?? (base.fontSize as number);
	const s: Style = {
		...base,
		fontSize: fs,
		lineHeight: text.lineHeight ?? (text.fontSize ? +(fs * 1.375).toFixed(2) : base.lineHeight),
	};
	for (const k of ["color", "fontWeight", "fontFamily", "textAlign", "whiteSpace", "textDecoration"] as const)
		if (text[k] !== undefined) s[k] = text[k];
	return { ...s, ...box };
}

// ------------------------------------------------------------------------------------------------ classification

const INLINE = new Set([
	"span",
	"a",
	"b",
	"strong",
	"i",
	"em",
	"u",
	"s",
	"del",
	"small",
	"sub",
	"sup",
	"code",
	"kbd",
	"mark",
	"abbr",
	"cite",
	"q",
	"time",
	"var",
	"samp",
	"font",
	"label",
	"description",
	"br",
	"img",
	"image",
	"button",
	"toolbarbutton",
	"input",
	"select",
	"textarea",
	"checkbox",
	"radio",
	"menulist",
	"editable-text",
]);
/** Never drawn. */
const SKIP = new Set([
	"script",
	"style",
	"link",
	"meta",
	"title",
	"head",
	"template",
	"noscript",
	"svg",
	"canvas",
	"menupopup",
	"menu",
	"menubar",
	"menuitem",
	"menuseparator",
	"panel",
	"tooltip",
	"popupset",
	"keyset",
	"key",
	"command",
	"commandset",
	"broadcaster",
	"option",
	"optgroup",
	"datalist",
	"toolbarseparator",
	"toolbarspring",
]);
const EMBEDDED = new Set(["iframe", "browser", "webview", "embed", "object", "note-editor"]);
const TEXT_INPUT_TYPES = new Set([
	"",
	"text",
	"search",
	"number",
	"email",
	"url",
	"password",
	"tel",
	"date",
	"time",
	"datetime-local",
	"month",
	"week",
	"color",
	"range",
	"file",
]);

const isText = (n: NodeImpl): n is TextImpl => n instanceof TextImpl;
const isBr = (n: NodeImpl) => n instanceof ElementImpl && n.localName === "br";

/** Children that draw: no comments; whitespace-only text is dropped when elements are present. */
function visibleKids(el: ElementImpl): NodeImpl[] {
	const kids = el.childNodes.filter((k) => k.nodeType === 1 || k.nodeType === 3);
	const hasEl = kids.some((k) => k.nodeType === 1);
	return kids.filter((k) => (isText(k) ? (hasEl ? k.data.trim() !== "" : k.data !== "") : !SKIP.has((k as ElementImpl).localName)));
}
const collapse = (s: string, pre: boolean) => (pre ? s : s.replace(/\s+/g, " "));

/** All children are text (and <br>): the element is one run of text. */
const textOnly = (kids: NodeImpl[]) => kids.every((k) => isText(k) || isBr(k));
const textOf = (el: ElementImpl, pre: boolean): string => {
	let s = "";
	for (const k of el.childNodes) {
		if (isText(k)) s += k.data;
		else if (isBr(k)) s += "\n";
	}
	s = collapse(s, pre);
	return pre ? s : s.trim();
};

// ------------------------------------------------------------------------------------------------ events

let lastVisit = "";
/** GPUIX calls the handlers of nested elements for one pointer/key event; the DOM event must be dispatched once (it bubbles through the
 *  DOM tree itself). Events of one native event share keystrokeId, or event type + position + button, within one tick. */
const firstVisit = (e: EventPayload): boolean => {
	const key =
		e.keystrokeId !== undefined ? `k${e.keystrokeId}|${e.eventType}` : `${e.eventType}|${e.x}|${e.y}|${e.button}|${e.clickCount}`;
	if (key === lastVisit) return false;
	lastVisit = key;
	queueMicrotask(() => {
		if (lastVisit === key) lastVisit = "";
	});
	return true;
};

const mouseInit = (e: EventPayload): Record<string, unknown> => ({
	clientX: e.x ?? 0,
	clientY: e.y ?? 0,
	screenX: e.x ?? 0,
	screenY: e.y ?? 0,
	button: e.button ?? 0,
	detail: e.clickCount ?? 1,
	ctrlKey: !!e.modifiers?.ctrl,
	shiftKey: !!e.modifiers?.shift,
	altKey: !!e.modifiers?.alt,
	metaKey: !!e.modifiers?.cmd,
});

const KEY_NAMES: Record<string, string> = {
	enter: "Enter",
	escape: "Escape",
	tab: "Tab",
	space: " ",
	backspace: "Backspace",
	delete: "Delete",
	up: "ArrowUp",
	down: "ArrowDown",
	left: "ArrowLeft",
	right: "ArrowRight",
	home: "Home",
	end: "End",
	pageup: "PageUp",
	pagedown: "PageDown",
};
export const domKey = (e: EventPayload): string => KEY_NAMES[(e.key ?? "").toLowerCase()] ?? e.keyChar ?? e.key ?? "";

/** Pointer / keyboard / focus handlers for `el`: always for controls, otherwise only for what a plugin listens to. */
function handlersFor(el: ElementImpl, control: boolean): Record<string, unknown> {
	if (el.disabled) return {};
	const o: Record<string, unknown> = {};
	const on = (t: string) => el.hasListener(t);
	if (control || on("click") || on("command") || on("dblclick")) {
		o.onClick = (e: EventPayload) => {
			if (!firstVisit(e)) return;
			if ((e.clickCount ?? 1) === 2) el.dispatchEvent(new DomEvent("dblclick", { bubbles: true, cancelable: true, ...mouseInit(e) }));
			activate(el, mouseInit(e));
		};
	}
	if (on("mousedown"))
		o.onMouseDown = (e: EventPayload) =>
			firstVisit(e) && el.dispatchEvent(new DomEvent("mousedown", { bubbles: true, cancelable: true, ...mouseInit(e) }));
	if (on("mouseup"))
		o.onMouseUp = (e: EventPayload) =>
			firstVisit(e) && el.dispatchEvent(new DomEvent("mouseup", { bubbles: true, cancelable: true, ...mouseInit(e) }));
	if (on("mouseenter") || on("mouseover")) {
		o.onMouseEnter = (e: EventPayload) => {
			el.dispatchEvent(new DomEvent("mouseenter", { bubbles: false, ...mouseInit(e) }));
			el.dispatchEvent(new DomEvent("mouseover", { bubbles: true, ...mouseInit(e) }));
		};
	}
	if (on("mouseleave"))
		o.onMouseLeave = (e: EventPayload) => el.dispatchEvent(new DomEvent("mouseleave", { bubbles: false, ...mouseInit(e) }));
	if (on("contextmenu")) {
		o.onAuxClick = (e: EventPayload) => {
			if (e.isRightClick && firstVisit(e))
				el.dispatchEvent(new DomEvent("contextmenu", { bubbles: true, cancelable: true, ...mouseInit(e) }));
		};
	}
	if (on("keydown") || on("keyup")) {
		const key = (type: string) => (e: EventPayload & { preventDefault?: () => void; stopPropagation?: () => void }) => {
			if (!firstVisit(e)) return;
			const ev = new DomEvent(type, {
				bubbles: true,
				cancelable: true,
				key: domKey(e),
				code: e.key ?? "",
				repeat: !!e.isHeld,
				ctrlKey: !!e.modifiers?.ctrl,
				shiftKey: !!e.modifiers?.shift,
				altKey: !!e.modifiers?.alt,
				metaKey: !!e.modifiers?.cmd,
			});
			el.dispatchEvent(ev);
			if (ev.defaultPrevented) e.preventDefault?.();
		};
		if (on("keydown")) o.onKeyDown = key("keydown");
		if (on("keyup")) o.onKeyUp = key("keyup");
	}
	if (on("focus")) o.onFocus = () => el.dispatchEvent(new DomEvent("focus", { bubbles: false }));
	if (on("blur")) o.onBlur = () => el.dispatchEvent(new DomEvent("blur", { bubbles: false }));
	return o;
}

// ------------------------------------------------------------------------------------------------ image sources

/** file path / data URL for an <img>; chrome:// and resource:// go through the host. http(s) is refused: network is Zotero.HTTP only. */
export function imageSource(src: string): string | undefined {
	if (!src) return undefined;
	if (src.startsWith("data:")) return src;
	if (src.startsWith("file:")) {
		try {
			return decodeURIComponent(new URL(src).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
		} catch {
			return undefined;
		}
	}
	if (/^(chrome|resource|moz-extension):/.test(src)) return domHooks().resolveURI?.(src) ?? undefined;
	if (/^https?:/i.test(src)) return undefined;
	return /^[A-Za-z]:[\\/]/.test(src) || src.startsWith("/") ? src : undefined;
}

/** Decoded markup of a `data:image/svg+xml` URL (base64 or percent-encoded / raw), or undefined for anything else. */
export function svgDataMarkup(url: string): string | undefined {
	const m = /^data:image\/svg\+xml([^,]*),([\s\S]*)$/i.exec(url.trim());
	if (!m) return undefined;
	try {
		if (/;base64/i.test(m[1])) return new TextDecoder().decode(Uint8Array.from(atob(m[2].replace(/\s+/g, "")), (c) => c.charCodeAt(0)));
		try {
			return decodeURIComponent(m[2]);
		} catch {
			return m[2];
		}
	} catch {
		return undefined;
	}
}

/** SVG markup behind an image URL: an inline data URL, or a resolved .svg file (chrome:// / resource:// / file:// go through imageSource). */
function svgMarkup(url: string): string | undefined {
	const d = svgDataMarkup(url);
	if (d !== undefined) return d;
	const p = imageSource(url);
	if (p && !p.startsWith("data:") && /\.svg$/i.test(p)) {
		try {
			return readFileSync(p, "utf8");
		} catch {
			return undefined;
		}
	}
	return undefined;
}

/** Firefox context paint: context-fill / context-stroke (and their -opacity) become currentColor, which the host svg takes from its style color. */
export function tintSvg(markup: string, stroke?: string): string {
	return markup
		.replace(/context-(fill|stroke)-opacity/g, "1")
		.replace(/context-fill/g, "currentColor")
		.replace(/context-stroke/g, stroke ?? "currentColor");
}

type IconSpec = { src: string } | { svg: string; color: string };

/**
 * What to draw for an element's image URL. SVGs that use context-fill / context-stroke (or whose element sets
 * -moz-context-properties) are drawn as a host <svg> tinted with the computed fill (else stroke, else the text colour).
 * TODO(host): chrome:// / resource:// only resolve when the integration configured domHooks().resolveURI.
 */
export function iconSpec(url: string | null | undefined, c: Converted, fg: string): IconSpec | undefined {
	if (!url) return undefined;
	const markup = svgMarkup(url);
	if (markup !== undefined && (c.contextProps || /context-(fill|stroke)/.test(markup))) {
		const color = c.fill ?? c.stroke ?? fg;
		return { svg: tintSvg(markup, c.stroke && c.stroke !== color ? c.stroke : undefined), color };
	}
	const src = imageSource(url);
	return src ? { src } : undefined;
}

function Icon(p: {
	spec: Accessor<IconSpec | undefined>;
	size: Accessor<Style>;
	style?: Accessor<Style>;
	alt?: string;
	/** event wiring */
	hs?: Accessor<object>;
}): JSX.Element {
	return (
		<Show when={p.spec()}>
			{(s) => {
				const v = s() as IconSpec;
				return "svg" in v ? (
					<svg source={v.svg} style={{ flexShrink: 0, ...p.size(), color: v.color, ...p.style?.() }} {...p.hs?.()} />
				) : (
					<img
						src={v.src}
						alt={p.alt ?? ""}
						objectFit="contain"
						style={{ flexShrink: 0, ...p.size(), ...p.style?.() }}
						{...p.hs?.()}
					/>
				);
			}}
		</Show>
	);
}

// ------------------------------------------------------------------------------------------------ views

interface ViewProps {
	node: NodeImpl;
	inh: Accessor<Inherit>;
	ctx: Ctx;
}

function NodeView(p: ViewProps): JSX.Element {
	return p.node instanceof ElementImpl ? <ElementView {...p} el={p.node} /> : <TextView {...p} />;
}

function TextView(p: ViewProps): JSX.Element {
	const node = p.node as TextImpl;
	const sig = useNode(node);
	const pre = () => /pre/.test(p.inh().text.whiteSpace ?? "");
	const str = createMemo(() => {
		sig.a();
		return collapse(node.data, pre()).replace(/^\s+|\s+$/g, (m) => (pre() ? m : ""));
	});
	return <text style={textHostStyle(p.inh().text, {}, p.ctx.mode())}>{str()}</text>;
}

function Kids(p: { kids: Accessor<NodeImpl[]>; inh: Accessor<Inherit>; ctx: Ctx }): JSX.Element {
	return <For each={p.kids()}>{(k) => <NodeView node={k} inh={p.inh} ctx={p.ctx} />}</For>;
}

function ElementView(p: ViewProps & { el: ElementImpl }): JSX.Element {
	const el = p.el;
	const tag = el.localName;
	const sig = useNode(el);
	const css = createMemo(() => {
		sig.a();
		p.ctx.sheetRev();
		return computeCss(el, p.inh(), p.ctx);
	});
	const inh = createMemo<Inherit>(() => ({ text: { ...p.inh().text, ...css().text }, vars: { ...p.inh().vars, ...css().vars } }));
	const kids = createMemo(() => {
		sig.k();
		return visibleKids(el);
	});
	// a pending data-l10n-id (the .ftl arrived after the markup was built) is retried whenever the element is restyled
	createMemo(() => {
		sig.a();
		if (!el._l10nDone && el.hasAttribute("data-l10n-id")) queueMicrotask(() => translateTree(documentHostL10n(el.ownerDocument!), el));
	});
	const body = (): JSX.Element => {
		if (SKIP.has(tag)) return null;
		const a = { el, sig, css, inh, kids, ctx: p.ctx };
		switch (tag) {
			case "input":
				return inputView(a);
			case "textarea":
			case "editable-text":
				return inputView(a, true);
			case "checkbox":
			case "radio":
				return <CheckView {...a} />;
			case "button":
			case "toolbarbutton":
				return <ButtonView {...a} />;
			case "select":
			case "menulist":
				return <SelectView {...a} />;
			case "img":
			case "image":
				return <ImageView {...a} />;
			case "hr":
			case "separator":
				return <RuleView {...a} />;
			case "li":
				return <ListItemView {...a} />;
			case "label":
			case "description":
				return <LabelView {...a} />;
			default:
				if (EMBEDDED.has(tag)) return <EmbeddedView {...a} />;
				return <BoxView {...a} />;
		}
	};
	return <Show when={!css().hidden}>{body()}</Show>;
}

interface ElProps {
	el: ElementImpl;
	sig: { a: Accessor<number>; k: Accessor<number> };
	css: Accessor<Converted>;
	inh: Accessor<Inherit>;
	kids: Accessor<NodeImpl[]>;
	ctx: Ctx;
}

const wired = (a: ElProps, control = false) => createMemo(() => (a.sig.a(), handlersFor(a.el, control)));
const disabledStyle = (el: ElementImpl): Style => (el.disabled ? { opacity: 0.5, cursor: "default" } : {});

/** div / span / p / vbox / hbox / table / ...: a text run, an inline run, or a flex container of the children. */
function BoxView(a: ElProps): JSX.Element {
	const hs = wired(a);
	const m = a.ctx.mode;
	const pre = () => /pre/.test(a.inh().text.whiteSpace ?? "");
	const str = () => (a.kids(), textOf(a.el, pre()));
	const inline = INLINE.has(a.el.localName);
	const own = createMemo(() => a.css().box);
	const mode = () =>
		textOnly(a.kids())
			? "text"
			: a.kids().every((k) => isText(k) || (k instanceof ElementImpl && INLINE.has(k.localName)))
				? "run"
				: "column";
	const dir = () => (a.css().box.flexDirection as string | undefined) ?? (XUL_ROW.has(a.el.localName) ? "row" : "column");
	return (
		<>
			{mode() === "text" ? (
				inline ? (
					<text style={{ ...textHostStyle(a.inh().text, own(), m()), ...disabledStyle(a.el) }} {...hs()}>
						{str()}
					</text>
				) : (
					<div style={{ display: "flex", flexDirection: "column", ...own(), ...disabledStyle(a.el) }} {...hs()}>
						<Show when={a.kids().length > 0}>
							<text style={textHostStyle(a.inh().text, { flexShrink: 1 }, m())}>{str()}</text>
						</Show>
					</div>
				)
			) : mode() === "run" ? (
				<div
					style={{
						display: "flex",
						flexDirection: "row",
						flexWrap: "wrap",
						alignItems: "baseline",
						columnGap: 3,
						...own(),
						...disabledStyle(a.el),
					}}
					{...hs()}
				>
					<Kids kids={a.kids} inh={a.inh} ctx={a.ctx} />
				</div>
			) : (
				<div style={{ display: "flex", flexDirection: dir(), ...own(), ...disabledStyle(a.el) }} {...hs()}>
					<Kids kids={a.kids} inh={a.inh} ctx={a.ctx} />
				</div>
			)}
		</>
	);
}
const XUL_ROW = new Set(["hbox", "box", "toolbar", "tr"]);

/** XUL <label value="..."> / <description>, HTML <label>: text from `value` or the children. */
function LabelView(a: ElProps): JSX.Element {
	const hs = wired(a);
	const pre = () => /pre/.test(a.inh().text.whiteSpace ?? "");
	const textual = () => textOnly(a.kids());
	const str = () => (a.sig.a(), a.kids(), a.el.hasAttribute("value") ? a.el.value : textOf(a.el, pre()));
	return (
		<>
			{textual() ? (
				<text style={{ ...textHostStyle(a.inh().text, a.css().box, a.ctx.mode()), ...disabledStyle(a.el) }} {...hs()}>
					{str()}
				</text>
			) : (
				<div
					style={{
						display: "flex",
						flexDirection: "row",
						flexWrap: "wrap",
						alignItems: "baseline",
						columnGap: 3,
						...a.css().box,
					}}
					{...hs()}
				>
					<Kids kids={a.kids} inh={a.inh} ctx={a.ctx} />
				</div>
			)}
		</>
	);
}

function ListItemView(a: ElProps): JSX.Element {
	const hs = wired(a);
	const parent = a.el.parentNode;
	const ordered = parent instanceof ElementImpl && parent.localName === "ol";
	const marker = () => (ordered ? `${(parent as ElementImpl).children.filter((c) => c.localName === "li").indexOf(a.el) + 1}.` : "•");
	return (
		<div style={{ display: "flex", flexDirection: "row", columnGap: 6, ...a.css().box }} {...hs()}>
			<text style={textHostStyle(a.inh().text, { flexShrink: 0 }, a.ctx.mode())}>{marker()}</text>
			<div style={{ display: "flex", flexDirection: "column", flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
				{textOnly(a.kids()) ? (
					<text style={textHostStyle(a.inh().text, {}, a.ctx.mode())}>{(a.kids(), textOf(a.el, false))}</text>
				) : (
					<Kids kids={a.kids} inh={a.inh} ctx={a.ctx} />
				)}
			</div>
		</div>
	);
}

function RuleView(a: ElProps): JSX.Element {
	const xul = a.el.localName === "separator";
	return (
		<div
			style={{
				...(xul ? { height: 8 } : { height: 1, backgroundColor: tok("border"), marginTop: 6, marginBottom: 6 }),
				alignSelf: "stretch",
				flexShrink: 0,
				...a.css().box,
			}}
		/>
	);
}

function EmbeddedView(a: ElProps): JSX.Element {
	return (
		<div
			style={{
				...twT("flex items-center justify-center rounded-md border border-dashed p-2"),
				borderColor: tok("border"),
				minHeight: 24,
				...a.css().box,
			}}
		>
			<text
				style={textHostStyle({ color: tok("muted-foreground"), fontSize: 11 }, {}, a.ctx.mode())}
			>{`<${a.el.localName}> is not supported`}</text>
		</div>
	);
}

function ImageView(a: ElProps): JSX.Element {
	const hs = wired(a);
	// src / image attribute, else CSS list-style-image (XUL <image> is styled that way)
	const spec = createMemo(() => {
		a.sig.a();
		const url = a.el.getAttribute("src") || a.el.getAttribute("image") || a.css().image;
		return iconSpec(url, a.css(), a.inh().text.color ?? tok("foreground"));
	});
	const sized = (): Style => {
		const box = a.css().box;
		return box.width !== undefined || box.height !== undefined ? {} : { width: 16, height: 16 };
	};
	return <Icon spec={spec} size={sized} style={() => a.css().box} alt={a.el.getAttribute("alt") ?? ""} hs={hs} />;
}

/** <button> / XUL button / toolbarbutton (and input type=button|submit): a pressable box with image, label and children. */
function ButtonView(a: ElProps & { labelAttr?: string }): JSX.Element {
	const hs = wired(a, true);
	const toolbar = a.el.localName === "toolbarbutton";
	const label = () => a.labelAttr ?? a.el.getAttribute("label") ?? a.el.getAttribute("value") ?? "";
	// CSS list-style-image wins over the XUL `image` attribute (it is what the attribute maps to in Firefox)
	const img = createMemo(() => {
		a.sig.a();
		const c = a.css();
		const url = c.image !== undefined ? c.image : a.el.getAttribute("image");
		return iconSpec(url, c, a.inh().text.color ?? tok("foreground"));
	});
	const m = a.ctx.mode;
	const base = (): Style => ({
		...tw(
			toolbar
				? "flex flex-none items-center justify-center gap-1.5 rounded-md h-7 px-2 hover:bg-accent"
				: "flex flex-none items-center justify-center gap-1.5 rounded-md h-7 px-3 bg-secondary hover:bg-secondary/80",
			m(),
		),
		cursor: "pointer",
		...disabledStyle(a.el),
		...a.css().box,
	});
	return (
		<div
			role="button"
			aria-label={a.el.getAttribute("aria-label") ?? a.el.getAttribute("tooltiptext") ?? label()}
			tabIndex={a.el.disabled ? undefined : 0}
			style={base()}
			{...hs()}
		>
			<Icon spec={img} size={() => ({ width: 16, height: 16 })} />
			<Show when={label() !== ""}>
				<text style={textHostStyle({ ...a.inh().text, fontWeight: a.inh().text.fontWeight ?? 500 }, { whiteSpace: "nowrap" }, m())}>
					{label()}
				</text>
			</Show>
			<Show when={label() === "" && a.kids().length > 0}>
				{textOnly(a.kids()) ? (
					<text
						style={textHostStyle(
							{ ...a.inh().text, fontWeight: a.inh().text.fontWeight ?? 500 },
							{ whiteSpace: "nowrap" },
							m(),
						)}
					>
						{(a.kids(), textOf(a.el, false))}
					</text>
				) : (
					<Kids kids={a.kids} inh={a.inh} ctx={a.ctx} />
				)}
			</Show>
		</div>
	);
}

function CheckView(a: ElProps): JSX.Element {
	return (
		<div style={{ ...disabledStyle(a.el), ...a.css().box }}>
			<Checkbox checked={(a.sig.a(), a.el.checked)} label={a.el.getAttribute("label") ?? undefined} onChange={() => activate(a.el)} />
		</div>
	);
}

/** <input> and <textarea>: the native input inside a bordered frame; edits write the `value` attribute and fire input / change. */
function inputView(a: ElProps, multiline = false): JSX.Element {
	const el = a.el;
	const type = () => (multiline ? "text" : el.type.toLowerCase());
	// non-text inputs reuse the other controls
	if (!multiline && type() === "hidden") return null;
	if (!multiline && (type() === "checkbox" || type() === "radio")) return <CheckView {...a} />;
	if (!multiline && (type() === "button" || type() === "submit" || type() === "reset")) return <ButtonView {...a} />;
	return <TextField {...a} multiline={multiline} />;
}

function TextField(a: ElProps & { multiline: boolean }): JSX.Element {
	const el = a.el;
	const m = a.ctx.mode;
	const [focused, setFocused] = createSignal(false);
	let atFocus = "";
	const value = createMemo(() => (a.sig.a(), el.value || (a.multiline && el.localName === "textarea" ? (el.textContent ?? "") : "")));
	const edit = (e: EventPayload) => {
		const v = (e as { value?: string }).value ?? "";
		if (v === value()) return;
		el.setAttribute("value", v);
		el.dispatchEvent(new DomEvent("input", { bubbles: true, inputType: "insertText", data: null }));
	};
	const commit = () => {
		if (value() !== atFocus) {
			atFocus = value();
			el.dispatchEvent(new DomEvent("change", { bubbles: true }));
		}
	};
	const frame = (): Style => ({
		...twT(
			a.multiline
				? "flex w-full min-w-0 rounded-md border border-input bg-transparent px-2 py-1"
				: "flex h-7 w-full min-w-0 items-center rounded-md border border-input bg-transparent px-2",
		),
		...(a.multiline ? { minHeight: 64 } : {}),
		...(focused() ? { borderColor: tok("ring") } : {}),
		...disabledStyle(el),
		...a.css().box,
	});
	const field: Style = { flexGrow: 1, minWidth: 0, fontSize: 13, fontFamily: "Inter", keyboardFocusDim: false, color: tok("foreground") };
	const theme = () => ({
		appearance: m(),
		bg: tok("background"),
		text: tok("foreground"),
		textMuted: tok("muted-foreground"),
		textFaint: tok("muted-foreground"),
		textDim: tok("muted-foreground"),
		accent: tok("primary"),
		caret: tok("primary"),
		fontSans: "Inter",
	});
	const keys = (e: EventPayload & { preventDefault?: () => void }) => {
		if (!el.hasListener("keydown")) return;
		const ev = new DomEvent("keydown", {
			bubbles: true,
			cancelable: true,
			key: domKey(e),
			ctrlKey: !!e.modifiers?.ctrl,
			shiftKey: !!e.modifiers?.shift,
			altKey: !!e.modifiers?.alt,
			metaKey: !!e.modifiers?.cmd,
		});
		el.dispatchEvent(ev);
		if (ev.defaultPrevented) e.preventDefault?.();
	};
	const common = {
		value: value(),
		placeholder: el.placeholder,
		readOnly: el.readOnly || el.disabled,
		onChange: edit,
		onFocus: () => {
			atFocus = value();
			setFocused(true);
			el.dispatchEvent(new DomEvent("focus", { bubbles: false }));
		},
		onBlur: () => {
			setFocused(false);
			commit();
			el.dispatchEvent(new DomEvent("blur", { bubbles: false }));
		},
		onKeyDown: keys,
		style: { ...field, ...(a.multiline ? {} : { height: 26 }) },
		theme: theme(),
	};
	return (
		<div style={frame()}>
			{a.multiline ? (
				<textarea {...common} minRows={3} />
			) : (
				<input
					{...common}
					onSubmit={() => {
						commit();
						el.dispatchEvent(new DomEvent("keydown", { bubbles: true, cancelable: true, key: "Enter" }));
					}}
				/>
			)}
		</div>
	);
}

/** <select> / XUL <menulist>: a trigger showing the selected option; a click opens the option list as a menu. */
function SelectView(a: ElProps): JSX.Element {
	const el = a.el;
	let host: HostElement | undefined;
	const hs = wired(a, true);
	const label = (o: ElementImpl) => o.getAttribute("label") ?? (o.textContent ?? "").trim();
	const current = createMemo(() => {
		a.sig.a();
		a.sig.k();
		const i = el.selectedIndex;
		return i >= 0 ? label(el.options[i]) : (el.getAttribute("label") ?? "");
	});
	const open = (e: EventPayload) => {
		if (el.disabled || !firstVisit(e)) return;
		const opts = el.options;
		const sel = el.selectedIndex;
		const b = boundsOf(host);
		openMenu(
			b ? { rect: b } : { x: e.x ?? 0, y: e.y ?? 0 },
			opts.map((o, i) => ({
				label: label(o),
				checked: i === sel,
				disabled: o.disabled,
				onSelect: () => {
					el.selectedIndex = i;
					el.dispatchEvent(new DomEvent("command", { bubbles: true }));
					el.dispatchEvent(new DomEvent("input", { bubbles: true }));
					el.dispatchEvent(new DomEvent("change", { bubbles: true }));
				},
			})),
			{ minWidth: b?.width },
		);
	};
	return (
		<div
			ref={(x: HostElement) => {
				host = x;
			}}
			role="combobox"
			tabIndex={el.disabled ? undefined : 0}
			style={{
				...twT("flex h-7 min-w-24 items-center justify-between gap-2 rounded-md border border-input bg-transparent px-2"),
				cursor: "pointer",
				...disabledStyle(el),
				...a.css().box,
			}}
			{...hs()}
			onClick={open}
		>
			<text style={textHostStyle(a.inh().text, { whiteSpace: "nowrap" }, a.ctx.mode())}>{current()}</text>
			<text style={textHostStyle({ color: tok("muted-foreground"), fontSize: 10 }, {}, a.ctx.mode())}>{"▾"}</text>
		</div>
	);
}

// ------------------------------------------------------------------------------------------------ entry

function PluginDomRoot(p: { root: ElementImpl }): JSX.Element {
	const doc = p.root.ownerDocument!;
	const bridge = bridgeOf(doc);
	const rules = createMemo(() => (bridge.sheetRev(), collectRules(p.root)));
	const counter = () => rules().length;
	bridge.ruleCounters.add(counter);
	onCleanup(() => bridge.ruleCounters.delete(counter));
	// resolve data-l10n-id strings registered since the markup was built
	translateTree(documentHostL10n(doc), p.root);
	const ctx: Ctx = { mode: appMode, sheetRev: bridge.sheetRev, rules };
	const inh = (): Inherit => ({ text: {}, vars: {} });
	return <NodeView node={p.root} inh={inh} ctx={ctx} />;
}

/** Draw `root` (any element a plugin built, usually detached) as GPUIX elements, reactively. */
export const renderPluginDom: RenderPluginDom = (root) => <PluginDomRoot root={root as unknown as ElementImpl} />;

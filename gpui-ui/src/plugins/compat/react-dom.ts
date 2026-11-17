// Stand-in for Zotero's bundled `react-dom`: mounts descriptors from ./react into plugin DOM containers, once. Host elements become plugin
// DOM elements, function components are called, class components are instantiated; a class that has `zinMount` (VirtualizedTable) builds and
// repaints its own DOM. Re-rendering into a container tears the previous tree down first (no diffing). No hooks, portals or context.
import type { PluginDocument, PluginElement, PluginListener, PluginNode } from "../contract";
import { Fragment, isValidElement, type ReactElement } from "./react";

/** A class component that draws itself (instead of returning descriptors from render()). */
export interface SelfMounting {
	zinMount(parent: PluginNode, before: PluginNode | null, doc: PluginDocument): PluginNode[];
	componentDidMount?(): void;
	componentWillUnmount?(): void;
}

interface Mounted {
	nodes: PluginNode[];
	cleanups: (() => void)[];
}

type Instance = {
	props: unknown;
	render?: () => unknown;
	zinMount?: SelfMounting["zinMount"];
	componentDidMount?: () => void;
	componentWillUnmount?: () => void;
	_repaint?: () => void;
};

const UNITLESS = new Set(["opacity", "flex", "flexGrow", "flexShrink", "zIndex", "lineHeight", "fontWeight", "order"]);
const EVENT_NAMES: Record<string, string> = { onDoubleClick: "dblclick", onChange: "change", onInput: "input" };

function setRef(ref: unknown, value: unknown): void {
	if (typeof ref === "function") ref(value);
	else if (ref && typeof ref === "object") (ref as { current: unknown }).current = value;
}

function applyProps(el: PluginElement, props: Record<string, unknown>, cleanups: Mounted["cleanups"]): void {
	for (const [k, v] of Object.entries(props)) {
		if (k === "children" || v == null || v === false) continue;
		if (k === "className") el.className = String(v);
		else if (k === "htmlFor") el.setAttribute("for", String(v));
		else if (k === "style" && typeof v === "object") {
			for (const [sk, sv] of Object.entries(v as Record<string, unknown>)) {
				if (sv == null) continue;
				(el.style as Record<string, string>)[sk] = typeof sv === "number" && !UNITLESS.has(sk) ? `${sv}px` : String(sv);
			}
		} else if (k === "dangerouslySetInnerHTML") el.innerHTML = String((v as { __html?: string }).__html ?? "");
		else if (/^on[A-Z]/.test(k) && typeof v === "function") {
			const type = EVENT_NAMES[k] ?? k.slice(2).toLowerCase();
			el.addEventListener(type, v as PluginListener);
			cleanups.push(() => el.removeEventListener(type, v as PluginListener));
		} else if (k === "value" || k === "checked") (el as unknown as Record<string, unknown>)[k] = v;
		else if (v === true) el.setAttribute(k, "");
		else el.setAttribute(k, String(v));
	}
}

/** Mount `node` (a descriptor, string, number, array, null) under `parent` before `before`; returns the top-level DOM nodes created. */
function mount(node: unknown, parent: PluginNode, before: PluginNode | null, doc: PluginDocument, m: Mounted): PluginNode[] {
	if (node == null || typeof node === "boolean") return [];
	if (typeof node === "string" || typeof node === "number") {
		const t = doc.createTextNode(String(node));
		parent.insertBefore(t, before);
		return [t];
	}
	if (Array.isArray(node)) return node.flatMap((n) => mount(n, parent, before, doc, m));
	if (!isValidElement(node)) return [];
	const el = node as ReactElement;
	const { type, props } = el;
	if (type === Fragment) return mount(props.children, parent, before, doc, m);
	if (typeof type === "string") {
		const host = doc.createElement(type);
		applyProps(host, props, m.cleanups);
		parent.insertBefore(host, before);
		mount(props.children, host, null, doc, m);
		setRef(el.ref, host);
		m.cleanups.push(() => setRef(el.ref, null));
		return [host];
	}
	if (typeof type !== "function") return [];
	if ((type as { isReactComponent?: boolean }).isReactComponent || (type as { prototype?: { render?: unknown } }).prototype?.render) {
		const inst = new (type as new (p: unknown) => Instance)(props);
		inst.props = props;
		setRef(el.ref, inst);
		let nodes: PluginNode[] = [];
		if (inst.zinMount) nodes = inst.zinMount(parent, before, doc);
		else {
			nodes = mount(inst.render?.(), parent, before, doc, m);
			inst._repaint = () => {
				const first = nodes[0]?.parentNode;
				if (!first) return;
				const after = nodes.length ? (nodes[nodes.length - 1] as unknown as { nextSibling: PluginNode | null }).nextSibling : null;
				for (const n of nodes) n.parentNode?.removeChild(n);
				nodes = mount(inst.render?.(), first, after, doc, m);
			};
		}
		inst.componentDidMount?.();
		m.cleanups.push(() => {
			inst.componentWillUnmount?.();
			setRef(el.ref, null);
		});
		return nodes;
	}
	return mount((type as (p: unknown) => unknown)(props), parent, before, doc, m);
}

const roots = new WeakMap<PluginNode, Mounted>();

function docOf(container: PluginNode): PluginDocument {
	return container.ownerDocument ?? (container as unknown as PluginDocument);
}

function unmount(container: PluginNode): boolean {
	const m = roots.get(container);
	if (!m) return false;
	roots.delete(container);
	for (const c of m.cleanups.reverse()) {
		try {
			c();
		} catch (e) {
			console.error("[plugin react-dom] unmount threw:", e);
		}
	}
	for (const n of m.nodes) n.parentNode?.removeChild(n);
	return true;
}

function renderInto(element: unknown, container: PluginNode, callback?: () => void): void {
	unmount(container);
	const m: Mounted = { nodes: [], cleanups: [] };
	roots.set(container, m);
	m.nodes = mount(element, container, null, docOf(container), m);
	callback?.();
}

export const render = (element: unknown, container: PluginNode, callback?: () => void): void => renderInto(element, container, callback);
export const unmountComponentAtNode = (container: PluginNode): boolean => unmount(container);
export const createRoot = (container: PluginNode) => ({
	render: (element: unknown) => renderInto(element, container),
	unmount: () => void unmount(container),
});
export const hydrateRoot = (container: PluginNode, element: unknown) => {
	const root = createRoot(container);
	root.render(element);
	return root;
};
export const flushSync = <T>(fn: () => T): T => fn();

const ReactDOM = { render, unmountComponentAtNode, createRoot, hydrateRoot, flushSync, version: "18.0.0" };
export default ReactDOM;

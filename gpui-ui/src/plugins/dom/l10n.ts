// document.l10n and data-l10n-id resolution over PluginL10n (host Fluent store). Firefox's DOMLocalization translates when an element
// is connected and when the attributes change; here an element is translated when data-l10n-id is set (setAttribute, parser) and the
// renderer retries any element still untranslated when it draws it (the .ftl may be registered after the markup was built).
import type { PluginL10n } from "../contract";
import type { DocumentImpl, ElementImpl } from "./nodes";
import type { NodeImpl } from "./nodes";

type Args = Record<string, unknown> | undefined;

function readArgs(el: ElementImpl): Args {
	const raw = el.getAttribute("data-l10n-args");
	if (!raw) return undefined;
	try {
		return JSON.parse(raw) as Args;
	} catch {
		return undefined;
	}
}

/** Resolve one element's message now. Returns false when no .ftl defines it yet (retried later). */
export function translateElement(l10n: PluginL10n | undefined, el: ElementImpl): boolean {
	const id = el.getAttribute("data-l10n-id");
	if (!l10n || !id) return false;
	const msg = l10n.format(id, readArgs(el));
	if (!msg) return false;
	el._l10nDone = true;
	for (const [k, v] of Object.entries(msg.attributes)) if (!k.toLowerCase().startsWith("on")) el.setAttribute(k, v);
	if (msg.value !== null && msg.value !== undefined && el.textContent !== msg.value) el.textContent = msg.value;
	return true;
}

/** Translate every untranslated data-l10n-id element in a subtree (the renderer calls this before drawing a root). */
export function translateTree(l10n: PluginL10n | undefined, root: NodeImpl): void {
	if (!l10n) return;
	const walk = (n: NodeImpl) => {
		const el = n as ElementImpl;
		if (n.nodeType === 1 && !el._l10nDone && el.getAttribute("data-l10n-id")) translateElement(l10n, el);
		for (const k of [...n._kids]) walk(k);
	};
	walk(root);
}

const hostL10n = new WeakMap<object, PluginL10n | undefined>();
/** The host Fluent store a document was created with (the renderer uses it to retry untranslated elements). */
export const documentHostL10n = (doc: object): PluginL10n | undefined => hostL10n.get(doc);

/** The object behind `document.l10n`. */
export function createDocumentL10n(doc: DocumentImpl, l10n: PluginL10n | undefined) {
	hostL10n.set(doc, l10n);
	doc._translator = (el) => void translateElement(l10n, el);
	const fmt = (id: string, args?: Args) => l10n?.format(id, args) ?? null;
	const api = {
		ready: Promise.resolve(),
		setAttributes(el: ElementImpl, id: string, args?: Args): void {
			if (args) el.setAttribute("data-l10n-args", JSON.stringify(args));
			else el.removeAttribute("data-l10n-args");
			el.setAttribute("data-l10n-id", id);
		},
		setArgs(el: ElementImpl, args?: Args): void {
			if (args) el.setAttribute("data-l10n-args", JSON.stringify(args));
			else el.removeAttribute("data-l10n-args");
		},
		getAttributes(el: ElementImpl): { id: string | null; args: Args } {
			return { id: el.getAttribute("data-l10n-id"), args: readArgs(el) };
		},
		async formatValue(id: string, args?: Args): Promise<string | undefined> {
			return fmt(id, args)?.value ?? undefined;
		},
		async formatValues(keys: ({ id: string; args?: Args } | string)[]): Promise<(string | undefined)[]> {
			return keys.map((k) => (typeof k === "string" ? fmt(k) : fmt(k.id, k.args))?.value ?? undefined);
		},
		async formatMessages(keys: { id: string; args?: Args }[]) {
			return keys.map((k) => {
				const m = fmt(k.id, k.args);
				return m ? { value: m.value, attributes: Object.entries(m.attributes).map(([name, value]) => ({ name, value })) } : null;
			});
		},
		formatValueSync(id: string, args?: Args): string | undefined {
			return fmt(id, args)?.value ?? undefined;
		},
		async translateFragment(frag: NodeImpl): Promise<void> {
			translateTree(l10n, frag);
		},
		async translateElements(els: ElementImpl[]): Promise<void> {
			for (const e of els) translateElement(l10n, e);
		},
		async translateRoots(): Promise<void> {
			translateTree(l10n, doc);
		},
		connectRoot(): void {},
		disconnectRoot(): void {},
		addResourceIds(): number {
			return 1;
		},
		removeResourceIds(): number {
			return 1;
		},
		pauseObserving(): void {},
		resumeObserving(): void {},
		activate(): void {},
	};
	return api;
}

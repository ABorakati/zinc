// SPDX-License-Identifier: Apache-2.0

/**
 * Lightweight Google Docs & Word for the Web citation content script for Zinc.
 *
 * Scoped strictly to Google Docs documents and Word for the Web / Office Online
 * (`run_at: "document_idle"`). Renders an isolated shadow-DOM right-edge pull tab
 * and Citation Sidebar with zero CSS leakage into the host editor.
 */

import {
	BUILTIN_CITE_STYLES,
	extractCitationAnchorsFromHtml,
	htmlToPlainText,
	isGoogleDocsDocumentUrl,
	isSupportedWebEditorUrl,
	isWordOnlineDocumentUrl,
	refreshHtmlWithFormattedClusters,
	shouldMountInCurrentFrame,
	wrapCitationHtmlWithAnchor,
	type GdocsCiteItem,
} from "./gdocs_cite_core.ts";

export { isGoogleDocsDocumentUrl, isSupportedWebEditorUrl, isWordOnlineDocumentUrl };
import {
	CITE_ENGINE_CHOICES,
	DEFAULT_SETTINGS,
	STORAGE_KEY_GDOCS_DESKTOP_THEME,
	STORAGE_KEY_GDOCS_STYLE,
	STORAGE_KEY_SETTINGS,
	type CiteDocumentData,
	type CiteEngineChoice,
	type CiteRpcResponse,
	type CiteSearchData,
	type CiteSearchItem,
	type CiteStyleSummary,
	type CiteStylesData,
	type DesktopUiThemeData,
	type GdocsThemeMode,
	type TransportMode,
} from "./types.ts";

const HOST_ID = "zinc-gdocs-cite-host";
const INSTALL_FLAG = "__ZINC_GDOCS_CITE_INSTALLED__";
const DEFAULT_STYLE_ID = "apa";
const SEARCH_DEBOUNCE_MS = 180;

const FALLBACK_STYLES: CiteStyleSummary[] = BUILTIN_CITE_STYLES.map((s) => ({ ...s }));

const DESKTOP_THEME_TOKEN_MAP: ReadonlyArray<readonly [keyof DesktopUiThemeData, string]> = [
	["canvas", "--canvas"],
	["topbar", "--topbar"],
	["card", "--card"],
	["page", "--page"],
	["muted", "--muted"],
	["ink", "--ink"],
	["ink2", "--ink-2"],
	["ink3", "--ink-3"],
	["border", "--border"],
	["borderSoft", "--border-soft"],
	["input", "--input"],
	["secondary", "--secondary"],
	["secondaryHover", "--secondary-hover"],
	["secondaryInk", "--secondary-ink"],
	["primary", "--primary"],
	["primaryDeep", "--primary-deep"],
	["onPrimary", "--on-primary"],
	["primarySoft", "--primary-soft"],
	["primaryTint", "--primary-tint"],
	["primaryLine", "--primary-line"],
	["journal", "--journal"],
	["ruleTop", "--rule-top"],
	["errorSoft", "--error-soft"],
	["errorInk", "--error-ink"],
	["fontSans", "--font-sans"],
	["fontTitle", "--font-display"],
	["fontMono", "--font-mono"],
];

const LOCATOR_LABELS: Array<{ value: string; label: string }> = [
	{ value: "page", label: "Page" },
	{ value: "chapter", label: "Chapter" },
	{ value: "section", label: "Section" },
	{ value: "figure", label: "Figure" },
	{ value: "table", label: "Table" },
	{ value: "paragraph", label: "Paragraph" },
	{ value: "line", label: "Line" },
	{ value: "volume", label: "Volume" },
	{ value: "note", label: "Note" },
];

interface SelectedChip extends GdocsCiteItem {
	title: string;
	meta: string;
}

/** True when a keyboard event matches `Ctrl+Alt+C` or `Cmd+Shift+C`. */
export function isCiteShortcutEvent(ev: Pick<KeyboardEvent, "ctrlKey" | "altKey" | "metaKey" | "shiftKey" | "key">): boolean {
	if (ev.key.toLowerCase() !== "c") return false;
	const isCtrlAltC = ev.ctrlKey && ev.altKey && !ev.metaKey && !ev.shiftKey;
	const isCmdShiftC = ev.metaKey && ev.shiftKey && !ev.ctrlKey && !ev.altKey;
	return isCtrlAltC || isCmdShiftC;
}

async function sendRuntimeMessage<T>(message: unknown): Promise<CiteRpcResponse<T>> {
	const send = globalThis.chrome?.runtime?.sendMessage;
	if (typeof send !== "function") {
		return { ok: false, error: "Zinc extension messaging is unavailable." };
	}
	try {
		const reply = (await send(message)) as CiteRpcResponse<T> | undefined;
		if (!reply || typeof reply !== "object") {
			return { ok: false, error: "No response from Zinc background worker." };
		}
		return reply;
	} catch (err) {
		return {
			ok: false,
			error: err instanceof Error ? err.message : String(err),
		};
	}
}

async function loadSavedStyle(): Promise<string> {
	try {
		const storage = globalThis.chrome?.storage?.local;
		if (!storage) return DEFAULT_STYLE_ID;
		const res = await storage.get([STORAGE_KEY_SETTINGS, STORAGE_KEY_GDOCS_STYLE]);
		const rawSettings = res?.[STORAGE_KEY_SETTINGS];
		if (rawSettings && typeof rawSettings === "object") {
			const settingsStyle = (rawSettings as Record<string, unknown>).citeStyle;
			if (typeof settingsStyle === "string" && settingsStyle.trim().length > 0) {
				return settingsStyle.trim();
			}
		}
		const raw = res?.[STORAGE_KEY_GDOCS_STYLE];
		if (typeof raw === "string" && raw.trim().length > 0) {
			return raw.trim();
		}
	} catch {
		// fall back to default style
	}
	return DEFAULT_STYLE_ID;
}

async function saveStyle(styleId: string): Promise<void> {
	try {
		const storage = globalThis.chrome?.storage?.local;
		if (!storage) return;
		await storage.set({ [STORAGE_KEY_GDOCS_STYLE]: styleId });
	} catch {
		// non-fatal
	}
}

/**
 * Write both `text/html` and `text/plain` to the system clipboard with safe fallbacks.
 */
export async function writeRichClipboard(html: string, plainText: string): Promise<boolean> {
	const clipboard = globalThis.navigator?.clipboard;
	if (clipboard && typeof clipboard.write === "function" && typeof ClipboardItem !== "undefined") {
		try {
			const item = new ClipboardItem({
				"text/html": new Blob([html], { type: "text/html" }),
				"text/plain": new Blob([plainText], { type: "text/plain" }),
			});
			await clipboard.write([item]);
			return true;
		} catch {
			// Fall through to copy event / writeText fallback
		}
	}

	// Fallback 1: intercept a synthetic `copy` event to populate both text/html and text/plain.
	if (typeof document !== "undefined" && typeof document.execCommand === "function") {
		try {
			let copied = false;
			const onCopy = (e: ClipboardEvent) => {
				if (!e.clipboardData) return;
				e.preventDefault();
				e.clipboardData.setData("text/html", html);
				e.clipboardData.setData("text/plain", plainText);
				copied = true;
			};
			document.addEventListener("copy", onCopy, true);
			try {
				const ok = document.execCommand("copy");
				if (ok || copied) return true;
			} finally {
				document.removeEventListener("copy", onCopy, true);
			}
		} catch {
			// Fall through to writeText
		}
	}

	// Fallback 2: plain text clipboard write.
	if (clipboard && typeof clipboard.writeText === "function") {
		try {
			await clipboard.writeText(plainText);
			return true;
		} catch {
			return false;
		}
	}

	return false;
}

/**
 * Read `text/html` from the system clipboard (returns `null` if unavailable or empty).
 */
export async function readClipboardHtml(): Promise<string | null> {
	const clipboard = globalThis.navigator?.clipboard;
	if (!clipboard || typeof clipboard.read !== "function") {
		return null;
	}
	try {
		const items = await clipboard.read();
		for (const item of items) {
			if (item.types.includes("text/html")) {
				const blob = await item.getType("text/html");
				const text = await blob.text();
				if (text.trim().length > 0) return text;
			}
		}
	} catch {
		return null;
	}
	return null;
}

function findGoogleDocsPasteTarget(): {
	doc: Document;
	el: HTMLElement;
	win: Window | null;
} | null {
	if (typeof document === "undefined") return null;

	// Google Docs funnels typing and clipboard paste through `.docs-texteventtarget-iframe`.
	const iframe = document.querySelector<HTMLIFrameElement>(
		"iframe.docs-texteventtarget-iframe",
	);
	if (iframe) {
		try {
			const iDoc = iframe.contentDocument;
			const editable =
				iDoc?.querySelector<HTMLElement>("[contenteditable='true']") ?? iDoc?.body;
			if (iDoc && editable) {
				return { doc: iDoc, el: editable, win: iframe.contentWindow };
			}
		} catch {
			// cross-origin guard
		}
	}

	const active = document.activeElement;
	if (
		active instanceof HTMLElement &&
		(active.isContentEditable || active.tagName === "TEXTAREA" || active.tagName === "INPUT")
	) {
		return { doc: document, el: active, win: window };
	}

	return null;
}

function hasLikelyFullDocSelection(): boolean {
	try {
		// In Google Docs, Ctrl+A creates multiple selection overlay rectangles across the canvas
		// or selects the full texteventtarget body.
		const overlays = document.querySelectorAll(".kix-selection-overlay");
		if (overlays.length >= 2) return true;
		const target = findGoogleDocsPasteTarget();
		if (target) {
			const sel = target.win?.getSelection?.();
			if (sel && !sel.isCollapsed && sel.toString().length > 0) {
				return true;
			}
		}
	} catch {
		// ignore
	}
	return false;
}

/**
 * Attempt an in-page paste into the focused Google Docs editor target.
 * Returns `true` only when the browser reports a successful paste execution.
 */
function attemptInPagePaste(html: string, plainText: string): boolean {
	const target = findGoogleDocsPasteTarget();
	if (!target) return false;

	try {
		target.win?.focus?.();
		target.el.focus();
	} catch {
		// ignore focus errors
	}

	// 1. Dispatch a ClipboardEvent with DataTransfer when supported.
	try {
		if (typeof DataTransfer !== "undefined" && typeof ClipboardEvent !== "undefined") {
			const dt = new DataTransfer();
			dt.setData("text/html", html);
			dt.setData("text/plain", plainText);
			const ev = new ClipboardEvent("paste", {
				bubbles: true,
				cancelable: true,
				clipboardData: dt,
			});
			target.el.dispatchEvent(ev);
		}
	} catch {
		// ignore synthetic ClipboardEvent restrictions
	}

	// 2. Try `execCommand("paste")` (only succeeds when browser grants paste command).
	try {
		if (typeof target.doc.execCommand === "function") {
			if (target.doc.execCommand("paste")) {
				return true;
			}
		}
	} catch {
		// blocked by browser security policy
	}

	return false;
}

const SVG_NS = "http://www.w3.org/2000/svg";
let brandIconSeq = 0;

function createZincBrandIcon(size = 20): SVGSVGElement {
	const gradId = `zn-edge-bg-${++brandIconSeq}`;
	const svg = document.createElementNS(SVG_NS, "svg");
	svg.setAttribute("viewBox", "0 0 256 256");
	svg.setAttribute("width", String(size));
	svg.setAttribute("height", String(size));
	svg.setAttribute("aria-hidden", "true");
	svg.style.display = "block";
	svg.style.flexShrink = "0";

	const defs = document.createElementNS(SVG_NS, "defs");
	const bgGrad = document.createElementNS(SVG_NS, "linearGradient");
	bgGrad.setAttribute("id", gradId);
	bgGrad.setAttribute("x1", "0");
	bgGrad.setAttribute("y1", "0");
	bgGrad.setAttribute("x2", "1");
	bgGrad.setAttribute("y2", "1");
	const s1 = document.createElementNS(SVG_NS, "stop");
	s1.setAttribute("offset", "0");
	s1.setAttribute("stop-color", "#E5484D");
	const s2 = document.createElementNS(SVG_NS, "stop");
	s2.setAttribute("offset", "1");
	s2.setAttribute("stop-color", "#B4232C");
	bgGrad.append(s1, s2);
	defs.appendChild(bgGrad);
	svg.appendChild(defs);

	const rect = document.createElementNS(SVG_NS, "rect");
	rect.setAttribute("x", "8");
	rect.setAttribute("y", "8");
	rect.setAttribute("width", "240");
	rect.setAttribute("height", "240");
	rect.setAttribute("rx", "56");
	rect.setAttribute("fill", `url(#${gradId})`);
	svg.appendChild(rect);

	const g = document.createElementNS(SVG_NS, "g");
	g.setAttribute("fill", "#FFFFFF");
	g.setAttribute("transform", "translate(-7 0)");
	const p1 = document.createElementNS(SVG_NS, "path");
	p1.setAttribute("d", "M38 66 H152 L70 172 H152 V194 H38 V172 L120 88 H38 Z");
	const p2 = document.createElementNS(SVG_NS, "path");
	p2.setAttribute(
		"d",
		"M164 194 V126 H184 V136 C190 128 199 124 209 124 C224 124 232 134 232 151 V194 H212 V155 C212 146 207 141 200 141 C191 141 184 148 184 157 V194 Z",
	);
	g.append(p1, p2);
	svg.appendChild(g);
	return svg;
}

type LucideName =
	| "quote"
	| "refresh-cw"
	| "chevron-right"
	| "search"
	| "pin"
	| "x"
	| "copy"
	| "circle-check"
	| "info"
	| "circle-alert"
	| "settings";

const LUCIDE_SHAPES: Record<
	LucideName,
	Array<{ tag: "path" | "circle" | "rect"; attrs: Record<string, string> }>
> = {
	quote: [
		{
			tag: "path",
			attrs: {
				d: "M16 3a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2 1 1 0 0 1 1 1v1a2 2 0 0 1-2 2 1 1 0 0 0-1 1v2a1 1 0 0 0 1 1 6 6 0 0 0 6-6V5a2 2 0 0 0-2-2z",
			},
		},
		{
			tag: "path",
			attrs: {
				d: "M5 3a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2 1 1 0 0 1 1 1v1a2 2 0 0 1-2 2 1 1 0 0 0-1 1v2a1 1 0 0 0 1 1 6 6 0 0 0 6-6V5a2 2 0 0 0-2-2z",
			},
		},
	],
	"refresh-cw": [
		{ tag: "path", attrs: { d: "M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8" } },
		{ tag: "path", attrs: { d: "M21 3v5h-5" } },
		{ tag: "path", attrs: { d: "M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16" } },
		{ tag: "path", attrs: { d: "M8 16H3v5" } },
	],
	"chevron-right": [{ tag: "path", attrs: { d: "m9 18 6-6-6-6" } }],
	search: [
		{ tag: "path", attrs: { d: "m21 21-4.34-4.34" } },
		{ tag: "circle", attrs: { cx: "11", cy: "11", r: "8" } },
	],
	pin: [
		{ tag: "path", attrs: { d: "M12 17v5" } },
		{
			tag: "path",
			attrs: {
				d: "M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z",
			},
		},
	],
	x: [
		{ tag: "path", attrs: { d: "M18 6 6 18" } },
		{ tag: "path", attrs: { d: "m6 6 12 12" } },
	],
	copy: [
		{ tag: "rect", attrs: { width: "14", height: "14", x: "8", y: "8", rx: "2", ry: "2" } },
		{ tag: "path", attrs: { d: "M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2" } },
	],
	"circle-check": [
		{ tag: "circle", attrs: { cx: "12", cy: "12", r: "10" } },
		{ tag: "path", attrs: { d: "m9 12 2 2 4-4" } },
	],
	info: [
		{ tag: "circle", attrs: { cx: "12", cy: "12", r: "10" } },
		{ tag: "path", attrs: { d: "M12 16v-4" } },
		{ tag: "path", attrs: { d: "M12 8h.01" } },
	],
	"circle-alert": [
		{ tag: "circle", attrs: { cx: "12", cy: "12", r: "10" } },
		{ tag: "path", attrs: { d: "M12 8v4" } },
		{ tag: "path", attrs: { d: "M12 16h.01" } },
	],
	settings: [
		{
			tag: "path",
			attrs: {
				d: "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z",
			},
		},
		{ tag: "circle", attrs: { cx: "12", cy: "12", r: "3" } },
	],
};

function createLucideIcon(name: LucideName, size = 14): SVGSVGElement {
	const svg = document.createElementNS(SVG_NS, "svg");
	svg.setAttribute("viewBox", "0 0 24 24");
	svg.setAttribute("width", String(size));
	svg.setAttribute("height", String(size));
	svg.setAttribute("fill", "none");
	svg.setAttribute("stroke", "currentColor");
	svg.setAttribute("stroke-width", "2");
	svg.setAttribute("stroke-linecap", "round");
	svg.setAttribute("stroke-linejoin", "round");
	svg.setAttribute("aria-hidden", "true");
	svg.style.display = "block";
	svg.style.flexShrink = "0";
	for (const shape of LUCIDE_SHAPES[name]) {
		const el = document.createElementNS(SVG_NS, shape.tag);
		for (const [k, v] of Object.entries(shape.attrs)) {
			el.setAttribute(k, v);
		}
		svg.appendChild(el);
	}
	return svg;
}

const QUIET_PAPER_LIGHT_VARS = `
  --canvas: #f7f6f3;
  --topbar: #f1efea;
  --card: #ffffff;
  --page: #fbfaf8;
  --muted: #f4f2ee;
  --ink: #23221f;
  --ink-2: #4a4740;
  --ink-3: #6b675f;
  --border: #e4e1da;
  --border-soft: #ece9e3;
  --input: #d2cec5;
  --secondary: #f1efea;
  --secondary-hover: #e7e4dc;
  --secondary-ink: #3b3934;
  --primary: #2b5fa8;
  --primary-deep: #1d467f;
  --on-primary: #ffffff;
  --primary-soft: #eef3fa;
  --primary-tint: #e3ecf9;
  --primary-line: #c9d7ec;
  --journal: #1f7a62;
  --rule-top: #c0532e;
  --error-soft: #fbe9e8;
  --error-ink: #b32a24;
  --shadow-edge: -4px 4px 20px rgba(35, 34, 31, 0.14);
  --shadow-sidebar: -8px 0 28px rgba(35, 34, 31, 0.13);
  --shadow-primary: 0 1px 2px rgba(43, 95, 168, 0.28), 0 3px 8px rgba(43, 95, 168, 0.18);
  --shadow-toast: 0 8px 24px rgba(35, 34, 31, 0.16);
`;

const QUIET_PAPER_DARK_VARS = `
  --canvas: #141413;
  --topbar: #1a1917;
  --card: #1e1d1b;
  --page: #1a1917;
  --muted: #272623;
  --ink: #edebe6;
  --ink-2: #cfcbc3;
  --ink-3: #a29e94;
  --border: #35332f;
  --border-soft: #2c2a27;
  --input: #47443e;
  --secondary: #2a2926;
  --secondary-hover: #35332f;
  --secondary-ink: #e4e1da;
  --primary: #7ba3e6;
  --primary-deep: #a9c4f0;
  --on-primary: #0e121c;
  --primary-soft: #1d2431;
  --primary-tint: #243350;
  --primary-line: #35507e;
  --journal: #55c2a0;
  --rule-top: #d9744f;
  --error-soft: #3e1d1b;
  --error-ink: #f0877e;
  --shadow-edge: -6px 6px 24px rgba(0, 0, 0, 0.45);
  --shadow-sidebar: -10px 0 36px rgba(0, 0, 0, 0.5);
  --shadow-primary: 0 1px 3px rgba(0, 0, 0, 0.45);
  --shadow-toast: 0 10px 28px rgba(0, 0, 0, 0.48);
`;

function buildStylesheet(): string {
	return `
:host {
  all: initial;
${QUIET_PAPER_LIGHT_VARS}
  --font-display: "Manrope", "Inter", "Segoe UI Variable Display", "Segoe UI", system-ui, -apple-system, sans-serif;
  --font-sans: "Inter", "Segoe UI Variable Text", "Segoe UI", system-ui, -apple-system, sans-serif;
  --font-mono: "JetBrains Mono", "Cascadia Mono", ui-monospace, SFMono-Regular, monospace;
  font-family: var(--font-sans);
  color: var(--ink);
  -webkit-font-smoothing: antialiased;
}

@media (prefers-color-scheme: dark) {
  :host {
${QUIET_PAPER_DARK_VARS}
  }
}

:host([data-zn-theme="light"]) {
${QUIET_PAPER_LIGHT_VARS}
}

:host([data-zn-theme="dark"]) {
${QUIET_PAPER_DARK_VARS}
}

*, *::before, *::after {
  box-sizing: border-box;
}

.zn-pill-wrap {
  position: fixed;
  right: 0;
  top: 50%;
  transform: translateY(-50%);
  z-index: 2147483640;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
  background: var(--card);
  border: 1px solid var(--border);
  border-right: none;
  border-top: 2px solid var(--rule-top);
  border-radius: 11px 0 0 11px;
  padding: 8px 5px;
  box-shadow: var(--shadow-edge);
  font-family: var(--font-sans);
  font-size: 11px;
  line-height: 1;
  transition: padding-right 140ms ease, box-shadow 140ms ease;
}

.zn-pill-wrap:hover {
  padding-right: 8px;
}

.zn-pill-wrap.sidebar-open {
  display: none;
}

.zn-pill-wrap.collapsed {
  padding: 8px 4px;
}

.zn-edge-grip {
  width: 3px;
  height: 18px;
  border-radius: 999px;
  background: var(--border);
  margin-bottom: 1px;
}

.zn-brand {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  border-radius: 6px;
  background: transparent;
  border: none;
  cursor: pointer;
  padding: 0;
  flex-shrink: 0;
  transition: transform 120ms ease;
}

.zn-brand:hover {
  transform: scale(1.05);
}

.zn-pill-btn {
  appearance: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  border: 1px solid var(--border);
  background: var(--card);
  color: var(--secondary-ink);
  border-radius: 7px;
  padding: 5px 10px;
  font-family: var(--font-sans);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: background 120ms ease, border-color 120ms ease, color 120ms ease;
}

.zn-pill-wrap .zn-pill-btn {
  flex-direction: column;
  gap: 5px;
  padding: 7px 4px;
  border-radius: 7px;
  min-width: 24px;
}

.zn-pill-wrap .zn-pill-btn span {
  writing-mode: vertical-rl;
  transform: rotate(180deg);
  font-family: var(--font-display);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.02em;
}

.zn-pill-btn:hover {
  background: var(--secondary);
  border-color: var(--input);
  color: var(--ink);
}

.zn-pill-btn.primary {
  background: var(--primary);
  border-color: var(--primary);
  color: var(--on-primary);
  box-shadow: var(--shadow-primary);
}

.zn-pill-btn.primary:hover {
  background: var(--primary-deep);
  border-color: var(--primary-deep);
  color: var(--on-primary);
}

.zn-pill-btn.pinned {
  background: var(--primary-soft);
  border-color: var(--primary-line);
  color: var(--primary-deep);
}

.zn-pill-btn:disabled {
  opacity: 0.5;
  cursor: default;
  box-shadow: none;
}

.zn-icon-btn {
  appearance: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ink-3);
  width: 26px;
  height: 26px;
  border-radius: 7px;
  cursor: pointer;
  padding: 0;
  transition: background 120ms ease, color 120ms ease, border-color 120ms ease;
}

.zn-icon-btn:hover {
  background: var(--secondary-hover);
  color: var(--ink);
}

.zn-icon-btn.pinned {
  background: var(--primary-soft);
  border-color: var(--primary-line);
  color: var(--primary-deep);
}

.zn-collapse-btn {
  appearance: none;
  border: none;
  background: transparent;
  color: var(--ink-3);
  width: 22px;
  height: 22px;
  border-radius: 6px;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0;
}

.zn-collapse-btn:hover {
  background: var(--secondary);
  color: var(--ink);
}

.zn-toast {
  position: fixed;
  right: 48px;
  bottom: 20px;
  z-index: 2147483643;
  max-width: 390px;
  display: inline-flex;
  align-items: center;
  gap: 9px;
  background: var(--card);
  color: var(--ink);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 10px 14px;
  font-family: var(--font-sans);
  font-size: 12.5px;
  font-weight: 500;
  line-height: 1.4;
  box-shadow: var(--shadow-toast);
  opacity: 0;
  transform: translateY(6px);
  pointer-events: none;
  transition: opacity 150ms ease, transform 150ms ease, right 150ms ease;
}

.zn-toast.sidebar-open {
  right: 396px;
}

.zn-toast.visible {
  opacity: 1;
  transform: translateY(0);
}

.zn-toast.error {
  border-color: var(--error-ink);
}

.zn-toast-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  color: var(--primary);
}

.zn-toast.success .zn-toast-icon {
  color: var(--journal);
}

.zn-toast.error .zn-toast-icon {
  color: var(--error-ink);
}

.zn-toast-msg {
  min-width: 0;
}

.zn-backdrop {
  position: fixed;
  inset: 0;
  z-index: 2147483642;
  background: transparent;
  pointer-events: none;
  display: none;
  align-items: stretch;
  justify-content: flex-end;
  padding: 0;
}

.zn-backdrop.open {
  display: flex;
}

.zn-modal {
  pointer-events: auto;
  width: 380px;
  max-width: 92vw;
  height: 100vh;
  max-height: 100vh;
  background: var(--canvas);
  border: none;
  border-left: 1px solid var(--border);
  border-top: 2px solid var(--rule-top);
  border-radius: 0;
  box-shadow: var(--shadow-sidebar);
  display: flex;
  flex-direction: column;
  overflow: hidden;
  font-family: var(--font-sans);
  color: var(--ink);
}

.zn-modal-header {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 10px 12px;
  border-bottom: 1px solid var(--border);
  background: var(--topbar);
}

.zn-modal-title-group {
  display: flex;
  align-items: center;
  gap: 7px;
  margin-right: auto;
  min-width: 0;
}

.zn-modal-title {
  font-family: var(--font-display);
  font-size: 14.5px;
  font-weight: 700;
  letter-spacing: -0.01em;
  color: var(--ink);
  white-space: nowrap;
}

.zn-backend-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 7px;
  border-radius: 999px;
  border: 1px solid var(--border);
  background: var(--card);
  color: var(--ink-2);
  font-family: var(--font-sans);
  font-size: 10.5px;
  font-weight: 600;
  letter-spacing: 0.01em;
  line-height: 1.3;
  white-space: nowrap;
  flex-shrink: 0;
}

.zn-backend-pill[hidden] {
  display: none;
}

.zn-backend-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--journal);
  flex-shrink: 0;
}

.zn-backend-pill[data-mode="native"] .zn-backend-dot,
.zn-backend-pill[data-mode="browser"] .zn-backend-dot {
  background: var(--primary);
}

.zn-backend-pill[data-mode="offline"] .zn-backend-dot {
  background: var(--ink-3);
}

.zn-style-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 12px;
  background: var(--page);
  border-bottom: 1px solid var(--border-soft);
}

.zn-style-label {
  font-size: 11.5px;
  font-weight: 500;
  color: var(--ink-3);
  white-space: nowrap;
}

.zn-style-select {
  flex: 1;
  max-width: 220px;
  border: 1px solid var(--border);
  border-radius: 7px;
  padding: 4px 8px;
  font-family: var(--font-sans);
  font-size: 12px;
  font-weight: 500;
  background: var(--card);
  color: var(--ink);
  outline: none;
}

.zn-style-select:focus {
  border-color: var(--primary);
  box-shadow: 0 0 0 2px var(--primary-tint);
}

.zn-close-btn {
  appearance: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  background: transparent;
  color: var(--ink-3);
  width: 26px;
  height: 26px;
  border-radius: 7px;
  cursor: pointer;
  padding: 0;
}

.zn-close-btn:hover {
  background: var(--secondary-hover);
  color: var(--ink);
}

.zn-modal-body {
  padding: 12px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  background: var(--canvas);
}

.zn-search-wrap {
  position: relative;
  display: flex;
  align-items: center;
}

.zn-search-icon {
  position: absolute;
  left: 10px;
  color: var(--ink-3);
  pointer-events: none;
  display: inline-flex;
}

.zn-search-input {
  width: 100%;
  border: 1px solid var(--input);
  border-radius: 8px;
  padding: 8px 11px 8px 32px;
  font-family: var(--font-sans);
  font-size: 12.5px;
  color: var(--ink);
  background: var(--card);
  outline: none;
  transition: border-color 120ms ease, box-shadow 120ms ease;
}

.zn-search-input::placeholder {
  color: var(--ink-3);
}

.zn-search-input:focus {
  border-color: var(--primary);
  box-shadow: 0 0 0 2px var(--primary-tint);
}

.zn-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.zn-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
  padding: 4px 8px 4px 10px;
  border-radius: 7px;
  border: 1px solid var(--border);
  background: var(--card);
  color: var(--ink);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

.zn-chip.active {
  border-color: var(--primary-line);
  background: var(--primary-soft);
  color: var(--primary-deep);
}

.zn-chip-label {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 240px;
}

.zn-chip-remove {
  appearance: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  background: transparent;
  color: var(--ink-3);
  width: 18px;
  height: 18px;
  border-radius: 5px;
  padding: 0;
  cursor: pointer;
}

.zn-chip-remove:hover {
  background: var(--error-soft);
  color: var(--error-ink);
}

.zn-item-opts {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
  padding: 10px;
  background: var(--card);
  border: 1px solid var(--border);
  border-radius: 8px;
}

.zn-field {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.zn-field label {
  font-size: 11px;
  color: var(--ink-3);
  font-weight: 500;
}

.zn-field input,
.zn-field select {
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 5px 8px;
  font-family: var(--font-sans);
  font-size: 12px;
  background: var(--page);
  color: var(--ink);
  outline: none;
}

.zn-field input:focus,
.zn-field select:focus {
  border-color: var(--primary);
  background: var(--card);
}

.zn-check-row {
  grid-column: 1 / -1;
  display: flex;
  align-items: center;
  gap: 14px;
  font-size: 12px;
  color: var(--ink-2);
  padding-top: 2px;
}

.zn-check-row label {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.zn-check-row input[type="checkbox"] {
  accent-color: var(--primary);
}

.zn-status-note {
  font-size: 12px;
  color: var(--ink-3);
  padding: 7px 10px;
  border-radius: 7px;
  border: 1px solid var(--border-soft);
  background: var(--muted);
}

.zn-status-note.error {
  color: var(--error-ink);
  border-color: transparent;
  background: var(--error-soft);
}

.zn-results {
  display: flex;
  flex-direction: column;
  gap: 4px;
  flex: 1;
  min-height: 120px;
  overflow-y: auto;
}

.zn-result-row {
  display: flex;
  flex-direction: column;
  gap: 3px;
  width: 100%;
  text-align: left;
  border: 1px solid transparent;
  border-radius: 8px;
  background: var(--card);
  padding: 9px 10px;
  cursor: pointer;
  transition: background 120ms ease, border-color 120ms ease;
}

.zn-result-row:hover,
.zn-result-row.highlighted {
  background: var(--primary-soft);
  border-color: var(--primary-line);
}

.zn-result-title {
  font-family: var(--font-display);
  font-size: 13px;
  font-weight: 600;
  color: var(--ink);
  line-height: 1.32;
}

.zn-result-meta {
  font-family: var(--font-sans);
  font-size: 11.5px;
  color: var(--ink-3);
  line-height: 1.35;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
}

.zn-result-venue {
  color: var(--journal);
  font-weight: 500;
}

.zn-modal-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 10px 12px;
  border-top: 1px solid var(--border);
  background: var(--topbar);
}

.zn-hint {
  font-family: var(--font-mono);
  font-size: 10.5px;
  color: var(--ink-3);
}

.zn-footer-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
`;
}

function formatItemMeta(item: CiteSearchItem): string {
	const parts: string[] = [];
	if (item.creators) parts.push(item.creators);
	if (item.year) parts.push(item.year);
	if (item.publication) parts.push(item.publication);
	return parts.join(" · ") || item.citekey || item.key;
}

function backendPillLabel(mode: TransportMode): { label: string; title: string } {
	switch (mode) {
		case "desktop":
			return { label: "Desktop", title: "Connected to Zinc Desktop" };
		case "native":
			return { label: "Host", title: "Connected to Zinc Background Host" };
		case "browser":
			return { label: "Web", title: "Connected to Zinc Web-Only Browser Library" };
		default:
			return { label: "Offline", title: "No Zinc backend reachable" };
	}
}

interface GdocsSidebarPreferences {
	gdocsSidebarEnabled: boolean;
	gdocsTheme: GdocsThemeMode;
	citeStyle: string;
	citeEngine: CiteEngineChoice;
	hasExplicitCiteStyle: boolean;
}

function parseSidebarPreferences(raw: unknown): GdocsSidebarPreferences {
	const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
	const gdocsSidebarEnabled =
		typeof obj.gdocsSidebarEnabled === "boolean"
			? obj.gdocsSidebarEnabled
			: DEFAULT_SETTINGS.gdocsSidebarEnabled;
	const rawTheme = obj.gdocsTheme;
	const gdocsTheme: GdocsThemeMode =
		rawTheme === "auto" || rawTheme === "light" || rawTheme === "dark"
			? rawTheme
			: DEFAULT_SETTINGS.gdocsTheme;
	const hasExplicitCiteStyle =
		typeof obj.citeStyle === "string" && obj.citeStyle.trim().length > 0;
	const citeStyle = hasExplicitCiteStyle
		? (obj.citeStyle as string).trim()
		: DEFAULT_SETTINGS.citeStyle;
	const rawEngine = obj.citeEngine;
	const citeEngine: CiteEngineChoice =
		typeof rawEngine === "string" &&
		(CITE_ENGINE_CHOICES as readonly string[]).includes(rawEngine)
			? (rawEngine as CiteEngineChoice)
			: DEFAULT_SETTINGS.citeEngine;
	return { gdocsSidebarEnabled, gdocsTheme, citeStyle, citeEngine, hasExplicitCiteStyle };
}

function clearDesktopThemeVars(host: HTMLElement): void {
	for (const [, cssVar] of DESKTOP_THEME_TOKEN_MAP) {
		host.style.removeProperty(cssVar);
	}
}

function applyDesktopThemeToHost(host: HTMLElement, theme: DesktopUiThemeData): void {
	clearDesktopThemeVars(host);
	host.setAttribute("data-zn-theme", theme.dark ? "dark" : "light");
	for (const [tokenKey, cssVar] of DESKTOP_THEME_TOKEN_MAP) {
		const val = theme[tokenKey];
		if (typeof val === "string" && val.trim().length > 0) {
			host.style.setProperty(cssVar, val.trim());
		}
	}
}

export function initGdocsCite(): void {
	if (typeof window === "undefined" || typeof document === "undefined") return;
	let isTopFrame = false;
	try {
		isTopFrame = window.top === window;
	} catch {
		isTopFrame = false;
	}
	if (!shouldMountInCurrentFrame(window.location.href, isTopFrame, document.referrer || "")) {
		return;
	}

	const win = window as unknown as Record<string, unknown>;
	if (win[INSTALL_FLAG]) return;
	win[INSTALL_FLAG] = true;

	const mountRoot = () => {
		if (!document.body || document.getElementById(HOST_ID)) return;

		const host = document.createElement("div");
		host.id = HOST_ID;
		const shadow = host.attachShadow({ mode: "open" });

		const styleEl = document.createElement("style");
		styleEl.textContent = buildStylesheet();
		shadow.appendChild(styleEl);

		// State
		let collapsed = false;
		let modalOpen = false;
		let pinned = false;
		let stylesLoaded = false;
		let activeStyle = DEFAULT_STYLE_ID;
		let hasTabStyleOverride = false;
		let settingsCiteStyle = DEFAULT_SETTINGS.citeStyle;
		let settingsCiteEngine: CiteEngineChoice = DEFAULT_SETTINGS.citeEngine;
		let availableStyles: CiteStyleSummary[] = [...FALLBACK_STYLES];
		let searchResults: CiteSearchItem[] = [];
		let highlightedIndex = 0;
		let selectedChips: SelectedChip[] = [];
		let activeChipIndex = -1;
		let knownClusters: GdocsCiteItem[][] = [];
		let searchTimer: ReturnType<typeof setTimeout> | null = null;
		let searchSeq = 0;
		let toastTimer: ReturnType<typeof setTimeout> | null = null;
		let busy = false;
		let sidebarEnabled = DEFAULT_SETTINGS.gdocsSidebarEnabled;
		let themePref: GdocsThemeMode = DEFAULT_SETTINGS.gdocsTheme;
		let themeSyncSeq = 0;

		// Right-edge pull tab (Samsung Edge-Panel style, Quiet Paper theme)
		const pill = document.createElement("div");
		pill.className = "zn-pill-wrap";
		pill.setAttribute("role", "toolbar");
		pill.setAttribute("aria-label", "Zinc Citations");

		const edgeGrip = document.createElement("div");
		edgeGrip.className = "zn-edge-grip";
		edgeGrip.setAttribute("aria-hidden", "true");

		const brandBtn = document.createElement("button");
		brandBtn.type = "button";
		brandBtn.className = "zn-brand";
		brandBtn.appendChild(createZincBrandIcon(20));
		brandBtn.title = "Zinc Citations";
		brandBtn.setAttribute("aria-label", "Zinc Citations");

		const citeBtn = document.createElement("button");
		citeBtn.type = "button";
		citeBtn.className = "zn-pill-btn primary";
		const citeBtnLabel = document.createElement("span");
		citeBtnLabel.textContent = "Cite";
		citeBtn.append(createLucideIcon("quote", 12), citeBtnLabel);
		citeBtn.title = "Insert Zinc citation (Ctrl+Alt+C / Cmd+Shift+C)";

		const refreshBtn = document.createElement("button");
		refreshBtn.type = "button";
		refreshBtn.className = "zn-pill-btn";
		const refreshBtnLabel = document.createElement("span");
		refreshBtnLabel.textContent = "Refresh";
		refreshBtn.append(createLucideIcon("refresh-cw", 12), refreshBtnLabel);
		refreshBtn.title = "Refresh citations and bibliography from clipboard";

		const collapseBtn = document.createElement("button");
		collapseBtn.type = "button";
		collapseBtn.className = "zn-collapse-btn";
		collapseBtn.appendChild(createLucideIcon("chevron-right", 13));
		collapseBtn.title = "Collapse Zinc tab";
		collapseBtn.setAttribute("aria-label", "Collapse Zinc tab");

		pill.append(edgeGrip, brandBtn, citeBtn, refreshBtn, collapseBtn);

		// Status toast
		const toast = document.createElement("div");
		toast.className = "zn-toast";
		toast.setAttribute("role", "status");
		toast.setAttribute("aria-live", "polite");

		// Modal
		const backdrop = document.createElement("div");
		backdrop.className = "zn-backdrop";

		const modal = document.createElement("div");
		modal.className = "zn-modal";
		modal.setAttribute("role", "dialog");
		modal.setAttribute("aria-modal", "true");
		modal.setAttribute("aria-label", "Insert Zinc Citation");

		const header = document.createElement("div");
		header.className = "zn-modal-header";

		const closeBtn = document.createElement("button");
		closeBtn.type = "button";
		closeBtn.className = "zn-close-btn";
		closeBtn.appendChild(createLucideIcon("chevron-right", 15));
		closeBtn.title = "Collapse to right-edge tab";
		closeBtn.setAttribute("aria-label", "Close");

		const titleGroup = document.createElement("div");
		titleGroup.className = "zn-modal-title-group";
		const modalTitle = document.createElement("div");
		modalTitle.className = "zn-modal-title";
		modalTitle.textContent = "Zinc Cite";
		const backendPill = document.createElement("span");
		backendPill.className = "zn-backend-pill";
		backendPill.hidden = true;
		const backendDot = document.createElement("span");
		backendDot.className = "zn-backend-dot";
		backendDot.setAttribute("aria-hidden", "true");
		const backendText = document.createElement("span");
		backendText.className = "zn-backend-label";
		backendPill.append(backendDot, backendText);
		titleGroup.append(createZincBrandIcon(18), modalTitle, backendPill);

		const sidebarRefreshBtn = document.createElement("button");
		sidebarRefreshBtn.type = "button";
		sidebarRefreshBtn.className = "zn-pill-btn";
		const sidebarRefreshLabel = document.createElement("span");
		sidebarRefreshLabel.textContent = "Refresh";
		sidebarRefreshBtn.append(createLucideIcon("refresh-cw", 12), sidebarRefreshLabel);
		sidebarRefreshBtn.title = "Refresh citations and bibliography from clipboard";
		sidebarRefreshBtn.addEventListener("click", () => {
			void handleRefreshDocument();
		});

		const pinBtn = document.createElement("button");
		pinBtn.type = "button";
		pinBtn.className = "zn-icon-btn";
		pinBtn.appendChild(createLucideIcon("pin", 14));
		pinBtn.title = "Pin sidebar open after inserting citations";
		pinBtn.setAttribute("aria-label", "Pin sidebar");
		pinBtn.addEventListener("click", () => {
			pinned = !pinned;
			pinBtn.classList.toggle("pinned", pinned);
			pinBtn.title = pinned
				? "Pinned — sidebar stays open after insert"
				: "Pin sidebar open after inserting citations";
		});

		const settingsBtn = document.createElement("button");
		settingsBtn.type = "button";
		settingsBtn.className = "zn-icon-btn";
		settingsBtn.appendChild(createLucideIcon("settings", 14));
		settingsBtn.title = "Citation & sidebar settings";
		settingsBtn.setAttribute("aria-label", "Citation settings");
		settingsBtn.addEventListener("click", () => {
			void sendRuntimeMessage({ type: "zinc:gdocs:openOptions" });
		});

		header.append(closeBtn, titleGroup, sidebarRefreshBtn, pinBtn, settingsBtn);

		const styleBar = document.createElement("div");
		styleBar.className = "zn-style-bar";
		const styleLabel = document.createElement("span");
		styleLabel.className = "zn-style-label";
		styleLabel.textContent = "Citation style";
		const styleSelect = document.createElement("select");
		styleSelect.className = "zn-style-select";
		styleSelect.setAttribute("aria-label", "Citation style");
		styleBar.append(styleLabel, styleSelect);

		const body = document.createElement("div");
		body.className = "zn-modal-body";

		const searchWrap = document.createElement("div");
		searchWrap.className = "zn-search-wrap";
		const searchIconWrap = document.createElement("span");
		searchIconWrap.className = "zn-search-icon";
		searchIconWrap.appendChild(createLucideIcon("search", 14));
		const searchInput = document.createElement("input");
		searchInput.type = "search";
		searchInput.className = "zn-search-input";
		searchInput.placeholder = "Search library by title, author, year, or DOI…";
		searchInput.setAttribute("aria-label", "Search Zinc library");
		searchWrap.append(searchIconWrap, searchInput);

		const chipsWrap = document.createElement("div");
		chipsWrap.className = "zn-chips";
		chipsWrap.style.display = "none";

		const itemOptsWrap = document.createElement("div");
		itemOptsWrap.className = "zn-item-opts";
		itemOptsWrap.style.display = "none";

		const locatorField = document.createElement("div");
		locatorField.className = "zn-field";
		const locatorLabel = document.createElement("label");
		locatorLabel.textContent = "Page / Locator";
		const locatorInput = document.createElement("input");
		locatorInput.type = "text";
		locatorInput.placeholder = "e.g. 42 or 12-15";
		locatorField.append(locatorLabel, locatorInput);

		const labelField = document.createElement("div");
		labelField.className = "zn-field";
		const labelTitle = document.createElement("label");
		labelTitle.textContent = "Locator type";
		const labelSelect = document.createElement("select");
		for (const opt of LOCATOR_LABELS) {
			const o = document.createElement("option");
			o.value = opt.value;
			o.textContent = opt.label;
			labelSelect.appendChild(o);
		}
		labelField.append(labelTitle, labelSelect);

		const prefixField = document.createElement("div");
		prefixField.className = "zn-field";
		const prefixLabel = document.createElement("label");
		prefixLabel.textContent = "Prefix";
		const prefixInput = document.createElement("input");
		prefixInput.type = "text";
		prefixInput.placeholder = "e.g. see ";
		prefixField.append(prefixLabel, prefixInput);

		const suffixField = document.createElement("div");
		suffixField.className = "zn-field";
		const suffixLabel = document.createElement("label");
		suffixLabel.textContent = "Suffix";
		const suffixInput = document.createElement("input");
		suffixInput.type = "text";
		suffixInput.placeholder = "e.g. for details";
		suffixField.append(suffixLabel, suffixInput);

		const checkRow = document.createElement("div");
		checkRow.className = "zn-check-row";

		const saLabel = document.createElement("label");
		const saCheck = document.createElement("input");
		saCheck.type = "checkbox";
		saLabel.append(saCheck, document.createTextNode("Suppress author"));

		const aoLabel = document.createElement("label");
		const aoCheck = document.createElement("input");
		aoCheck.type = "checkbox";
		aoLabel.append(aoCheck, document.createTextNode("Author only"));

		checkRow.append(saLabel, aoLabel);
		itemOptsWrap.append(locatorField, labelField, prefixField, suffixField, checkRow);

		const statusNote = document.createElement("div");
		statusNote.className = "zn-status-note";
		statusNote.style.display = "none";

		const resultsWrap = document.createElement("div");
		resultsWrap.className = "zn-results";

		body.append(searchWrap, chipsWrap, itemOptsWrap, statusNote, resultsWrap);

		const footer = document.createElement("div");
		footer.className = "zn-modal-footer";

		const hint = document.createElement("span");
		hint.className = "zn-hint";
		hint.textContent = "Ctrl+Alt+C / Cmd+Shift+C";

		const footerActions = document.createElement("div");
		footerActions.className = "zn-footer-actions";

		const cancelBtn = document.createElement("button");
		cancelBtn.type = "button";
		cancelBtn.className = "zn-pill-btn";
		cancelBtn.textContent = "Cancel";

		const insertBtn = document.createElement("button");
		insertBtn.type = "button";
		insertBtn.className = "zn-pill-btn primary";
		insertBtn.textContent = "Insert Citation";
		insertBtn.disabled = true;

		footerActions.append(cancelBtn, insertBtn);
		footer.append(hint, footerActions);

		modal.append(header, styleBar, body, footer);
		backdrop.appendChild(modal);

		shadow.append(pill, toast, backdrop);
		document.body.appendChild(host);

		// Stop keyboard propagation out of modal so Google Docs does not hijack typing.
		for (const evtName of ["keydown", "keypress", "keyup"] as const) {
			modal.addEventListener(evtName, (e) => {
				e.stopPropagation();
			});
		}

		function updateBackendMode(mode?: TransportMode): void {
			if (!mode) return;
			const info = backendPillLabel(mode);
			backendPill.dataset.mode = mode;
			backendPill.title = info.title;
			backendText.textContent = info.label;
			backendPill.hidden = false;
		}

		function applySidebarEnabled(enabled: boolean): void {
			sidebarEnabled = enabled;
			host.style.display = enabled ? "" : "none";
			if (!enabled && modalOpen) {
				closeModal();
			}
		}

		async function syncThemeFromDesktop(): Promise<void> {
			const seq = ++themeSyncSeq;
			if (themePref === "light") {
				clearDesktopThemeVars(host);
				host.setAttribute("data-zn-theme", "light");
				return;
			}
			if (themePref === "dark") {
				clearDesktopThemeVars(host);
				host.setAttribute("data-zn-theme", "dark");
				return;
			}

			// "auto": zero-flash paint from cached Desktop theme, then live refresh via GET /api/ui/theme
			const storage = globalThis.chrome?.storage?.local;
			if (storage) {
				try {
					const stored = await storage.get(STORAGE_KEY_GDOCS_DESKTOP_THEME);
					if (seq !== themeSyncSeq || themePref !== "auto") return;
					const cached = stored?.[STORAGE_KEY_GDOCS_DESKTOP_THEME] as DesktopUiThemeData | undefined;
					if (cached && typeof cached === "object" && cached.available === true) {
						applyDesktopThemeToHost(host, cached);
					}
				} catch {
					// ignore cache read errors
				}
			}

			const res = await sendRuntimeMessage<DesktopUiThemeData>({ type: "zinc:gdocs:uiTheme" });
			if (seq !== themeSyncSeq || themePref !== "auto") return;

			if (res.ok && res.data && res.data.available === true) {
				applyDesktopThemeToHost(host, res.data);
				if (res.mode) updateBackendMode(res.mode);
				if (storage) {
					void storage.set({ [STORAGE_KEY_GDOCS_DESKTOP_THEME]: res.data }).catch(() => {});
				}
			} else {
				clearDesktopThemeVars(host);
				host.removeAttribute("data-zn-theme");
			}
		}

		async function loadAndApplyPreferences(): Promise<void> {
			const storage = globalThis.chrome?.storage?.local;
			if (storage) {
				try {
					const stored = await storage.get([STORAGE_KEY_SETTINGS, STORAGE_KEY_GDOCS_STYLE]);
					const prefs = parseSidebarPreferences(stored?.[STORAGE_KEY_SETTINGS]);
					themePref = prefs.gdocsTheme;
					settingsCiteStyle = prefs.citeStyle;
					settingsCiteEngine = prefs.citeEngine;
					host.dataset.citeEngine = settingsCiteEngine;
					if (!hasTabStyleOverride) {
						const legacyStyle = stored?.[STORAGE_KEY_GDOCS_STYLE];
						const nextStyle = prefs.hasExplicitCiteStyle
							? prefs.citeStyle
							: typeof legacyStyle === "string" && legacyStyle.trim().length > 0
								? legacyStyle.trim()
								: prefs.citeStyle;
						if (nextStyle !== activeStyle) {
							activeStyle = nextStyle;
							renderStyleOptions();
						}
					}
					host.dataset.citeStyle = activeStyle;
					applySidebarEnabled(prefs.gdocsSidebarEnabled);
				} catch {
					applySidebarEnabled(DEFAULT_SETTINGS.gdocsSidebarEnabled);
				}
			}
			await syncThemeFromDesktop();
		}

		function showToast(message: string, kind: "info" | "success" | "error" = "info", durationMs = 4200): void {
			if (toastTimer) clearTimeout(toastTimer);
			toast.textContent = "";
			const iconName: LucideName =
				kind === "success" ? "circle-check" : kind === "error" ? "circle-alert" : "info";
			const iconWrap = document.createElement("span");
			iconWrap.className = "zn-toast-icon";
			iconWrap.appendChild(createLucideIcon(iconName, 15));
			const msgSpan = document.createElement("span");
			msgSpan.className = "zn-toast-msg";
			msgSpan.textContent = message;
			toast.append(iconWrap, msgSpan);
			toast.className = `zn-toast visible${kind === "info" ? "" : ` ${kind}`}${modalOpen ? " sidebar-open" : ""}`;
			toastTimer = setTimeout(() => {
				toast.classList.remove("visible");
			}, durationMs);
		}

		function setStatusNote(text: string | null, isError = false): void {
			if (!text) {
				statusNote.style.display = "none";
				statusNote.textContent = "";
				statusNote.className = "zn-status-note";
				return;
			}
			statusNote.style.display = "block";
			statusNote.textContent = text;
			statusNote.className = isError ? "zn-status-note error" : "zn-status-note";
		}

		function renderPillState(): void {
			pill.classList.toggle("collapsed", collapsed);
			citeBtn.style.display = collapsed ? "none" : "";
			refreshBtn.style.display = collapsed ? "none" : "";
			collapseBtn.style.display = collapsed ? "none" : "";
			brandBtn.title = collapsed ? "Expand Zinc Citations" : "Zinc Citations";
		}

		function renderStyleOptions(): void {
			styleSelect.textContent = "";
			const hasActive = availableStyles.some((s) => s.id === activeStyle);
			const list = hasActive
				? availableStyles
				: [{ id: activeStyle, title: activeStyle }, ...availableStyles];
			for (const st of list) {
				const opt = document.createElement("option");
				opt.value = st.id;
				opt.textContent = st.title;
				if (st.id === activeStyle) opt.selected = true;
				styleSelect.appendChild(opt);
			}
		}

		function syncItemOptionFields(): void {
			const chip = selectedChips[activeChipIndex];
			if (!chip) {
				itemOptsWrap.style.display = "none";
				return;
			}
			itemOptsWrap.style.display = "grid";
			locatorInput.value = chip.locator ?? "";
			labelSelect.value = chip.label ?? "page";
			prefixInput.value = chip.prefix ?? "";
			suffixInput.value = chip.suffix ?? "";
			saCheck.checked = chip.suppressAuthor === true;
			aoCheck.checked = chip.authorOnly === true;
		}

		function renderChips(): void {
			chipsWrap.textContent = "";
			if (selectedChips.length === 0) {
				chipsWrap.style.display = "none";
				activeChipIndex = -1;
				insertBtn.disabled = true;
				syncItemOptionFields();
				return;
			}
			chipsWrap.style.display = "flex";
			if (activeChipIndex < 0 || activeChipIndex >= selectedChips.length) {
				activeChipIndex = selectedChips.length - 1;
			}
			insertBtn.disabled = busy;

			selectedChips.forEach((chip, idx) => {
				const el = document.createElement("div");
				el.className = `zn-chip${idx === activeChipIndex ? " active" : ""}`;
				el.addEventListener("click", () => {
					activeChipIndex = idx;
					renderChips();
				});

				const label = document.createElement("span");
				label.className = "zn-chip-label";
				const locSuffix = chip.locator ? `, ${chip.locator}` : "";
				label.textContent = `${chip.title}${locSuffix}`;

				const rm = document.createElement("button");
				rm.type = "button";
				rm.className = "zn-chip-remove";
				rm.appendChild(createLucideIcon("x", 12));
				rm.setAttribute("aria-label", `Remove ${chip.title}`);
				rm.addEventListener("click", (e) => {
					e.stopPropagation();
					selectedChips.splice(idx, 1);
					if (activeChipIndex >= selectedChips.length) {
						activeChipIndex = selectedChips.length - 1;
					}
					renderChips();
				});

				el.append(label, rm);
				chipsWrap.appendChild(el);
			});

			syncItemOptionFields();
		}

		function renderResults(): void {
			resultsWrap.textContent = "";
			if (searchResults.length === 0) {
				resultsWrap.style.display = "none";
				return;
			}
			resultsWrap.style.display = "block";
			if (highlightedIndex >= searchResults.length) highlightedIndex = 0;

			searchResults.forEach((item, idx) => {
				const row = document.createElement("button");
				row.type = "button";
				row.className = `zn-result-row${idx === highlightedIndex ? " highlighted" : ""}`;
				row.addEventListener("click", () => {
					addSearchItemToCluster(item);
				});
				row.addEventListener("mouseenter", () => {
					highlightedIndex = idx;
					updateHighlightClasses();
				});

				const titleEl = document.createElement("div");
				titleEl.className = "zn-result-title";
				titleEl.textContent = item.title;

				const metaEl = document.createElement("div");
				metaEl.className = "zn-result-meta";
				const primaryParts: string[] = [];
				if (item.creators) primaryParts.push(item.creators);
				if (item.year) primaryParts.push(item.year);
				if (primaryParts.length > 0) {
					const lead = document.createElement("span");
					lead.textContent = primaryParts.join(" · ");
					metaEl.appendChild(lead);
				}
				if (item.publication) {
					if (primaryParts.length > 0) {
						const dot = document.createElement("span");
						dot.textContent = "·";
						metaEl.appendChild(dot);
					}
					const venue = document.createElement("span");
					venue.className = "zn-result-venue";
					venue.textContent = item.publication;
					metaEl.appendChild(venue);
				}
				if (!primaryParts.length && !item.publication) {
					metaEl.textContent = formatItemMeta(item);
				}

				row.append(titleEl, metaEl);
				resultsWrap.appendChild(row);
			});
		}

		function updateHighlightClasses(): void {
			const rows = resultsWrap.querySelectorAll<HTMLButtonElement>(".zn-result-row");
			rows.forEach((row, idx) => {
				row.classList.toggle("highlighted", idx === highlightedIndex);
			});
		}

		function addSearchItemToCluster(item: CiteSearchItem): void {
			const existingIdx = selectedChips.findIndex((c) => c.key === item.key);
			if (existingIdx !== -1) {
				activeChipIndex = existingIdx;
				renderChips();
				return;
			}
			selectedChips.push({
				key: item.key,
				title: item.title,
				meta: formatItemMeta(item),
			});
			activeChipIndex = selectedChips.length - 1;
			renderChips();
			searchInput.value = "";
			searchInput.focus();
		}

		async function ensureStylesLoaded(): Promise<void> {
			if (stylesLoaded) return;
			if (!hasTabStyleOverride) {
				activeStyle = await loadSavedStyle();
				host.dataset.citeStyle = activeStyle;
			}
			renderStyleOptions();
			const res = await sendRuntimeMessage<CiteStylesData>({ type: "zinc:gdocs:citeStyles" });
			if (res.mode) updateBackendMode(res.mode);
			if (res.ok && res.data.styles.length > 0) {
				availableStyles = res.data.styles;
				stylesLoaded = true;
				renderStyleOptions();
			}
		}

		async function runSearch(query: string): Promise<void> {
			const seq = ++searchSeq;
			setStatusNote(query.trim() ? "Searching library…" : "Loading recent items…");
			const res = await sendRuntimeMessage<CiteSearchData>({
				type: "zinc:gdocs:citeSearch",
				query,
				limit: 20,
			});
			if (seq !== searchSeq) return;
			if (res.mode) updateBackendMode(res.mode);
			if (!res.ok) {
				searchResults = [];
				renderResults();
				setStatusNote(res.error || "Could not reach Zinc.", true);
				return;
			}
			searchResults = res.data.items;
			highlightedIndex = 0;
			renderResults();
			if (searchResults.length === 0) {
				setStatusNote(query.trim() ? "No matching items in Zinc." : "Your Zinc library is empty.");
			} else {
				setStatusNote(null);
			}
		}

		function openModal(): void {
			if (!sidebarEnabled) return;
			modalOpen = true;
			collapsed = false;
			renderPillState();
			pill.classList.add("sidebar-open");
			toast.classList.add("sidebar-open");
			selectedChips = [];
			activeChipIndex = -1;
			searchInput.value = "";
			renderChips();
			backdrop.classList.add("open");
			searchInput.focus();
			if (themePref === "auto") {
				void syncThemeFromDesktop();
			}
			void ensureStylesLoaded();
			void runSearch("");
		}

		function closeModal(): void {
			modalOpen = false;
			backdrop.classList.remove("open");
			pill.classList.remove("sidebar-open");
			toast.classList.remove("sidebar-open");
			if (searchTimer) {
				clearTimeout(searchTimer);
				searchTimer = null;
			}
		}

		async function handleInsertCitation(): Promise<void> {
			if (busy || selectedChips.length === 0) return;
			busy = true;
			insertBtn.disabled = true;
			insertBtn.textContent = "Formatting…";
			setStatusNote(null);

			try {
				const clusterItems: GdocsCiteItem[] = selectedChips.map((chip) => {
					const locator = chip.locator?.trim();
					return {
						key: chip.key,
						...(chip.id ? { id: chip.id } : {}),
						...(locator ? { locator } : {}),
						...(chip.label && chip.label !== "page" ? { label: chip.label } : {}),
						...(chip.prefix ? { prefix: chip.prefix } : {}),
						...(chip.suffix ? { suffix: chip.suffix } : {}),
						...(chip.suppressAuthor ? { suppressAuthor: true } : {}),
						...(chip.authorOnly ? { authorOnly: true } : {}),
					};
				});

				const allClusters = [...knownClusters, clusterItems];
				const res = await sendRuntimeMessage<CiteDocumentData>({
					type: "zinc:gdocs:citeDocument",
					style: activeStyle,
					format: "html",
					wantBibliography: true,
					citations: allClusters.map((items, idx) => ({ id: `c${idx}`, items })),
				});
				if (res.mode) updateBackendMode(res.mode);

				if (!res.ok) {
					setStatusNote(res.error || "Could not format citation.", true);
					return;
				}

				const formattedHtml = res.data.citations[res.data.citations.length - 1] ?? "";
				if (!formattedHtml) {
					setStatusNote("Zinc returned an empty citation.", true);
					return;
				}

				const anchorHtml = wrapCitationHtmlWithAnchor(formattedHtml, clusterItems);
				const plainText = htmlToPlainText(formattedHtml);
				const copied = await writeRichClipboard(anchorHtml, plainText);
				if (!copied) {
					setStatusNote("Could not write citation to clipboard.", true);
					return;
				}

				knownClusters.push(clusterItems);
				if (pinned) {
					selectedChips = [];
					activeChipIndex = -1;
					searchInput.value = "";
					renderChips();
				} else {
					closeModal();
				}

				const pasted = attemptInPagePaste(anchorHtml, plainText);
				showToast(
					pasted ? "Inserted citation" : "Citation copied — press Ctrl+V to paste",
					"success",
				);
			} finally {
				busy = false;
				insertBtn.textContent = "Insert Citation";
				insertBtn.disabled = selectedChips.length === 0;
			}
		}

		async function handleRefreshDocument(): Promise<void> {
			if (busy) return;
			busy = true;
			refreshBtn.disabled = true;
			sidebarRefreshBtn.disabled = true;
			const prevLabel = refreshBtnLabel.textContent;
			refreshBtnLabel.textContent = "Refreshing…";
			sidebarRefreshLabel.textContent = "Refreshing…";

			try {
				const clipboardHtml = await readClipboardHtml();
				const anchors = clipboardHtml ? extractCitationAnchorsFromHtml(clipboardHtml) : [];
				if (!clipboardHtml || anchors.length === 0) {
					showToast("Select all (Ctrl+A), copy (Ctrl+C), then click Refresh", "info", 5200);
					return;
				}

				if (!hasTabStyleOverride) {
					activeStyle = await loadSavedStyle();
					host.dataset.citeStyle = activeStyle;
					renderStyleOptions();
				}
				knownClusters = anchors.map((a) => a.items);

				const res = await sendRuntimeMessage<CiteDocumentData>({
					type: "zinc:gdocs:citeDocument",
					style: activeStyle,
					format: "html",
					wantBibliography: true,
					citations: anchors.map((a, idx) => ({ id: `c${idx}`, items: a.items })),
				});
				if (res.mode) updateBackendMode(res.mode);

				if (!res.ok) {
					showToast(res.error || "Could not refresh citations.", "error", 5200);
					return;
				}

				const refreshed = refreshHtmlWithFormattedClusters(
					clipboardHtml,
					res.data.citations,
					res.data.bibliography,
				);
				const plainText = htmlToPlainText(refreshed.html);
				const copied = await writeRichClipboard(refreshed.html, plainText);
				if (!copied) {
					showToast("Could not write refreshed document to clipboard.", "error", 5200);
					return;
				}

				const pasted = hasLikelyFullDocSelection()
					? attemptInPagePaste(refreshed.html, plainText)
					: false;
				const countLabel = `${refreshed.replacedCount} citation${refreshed.replacedCount === 1 ? "" : "s"}`;
				const bibSuffix = refreshed.updatedBibliography ? " + bibliography" : "";
				showToast(
					pasted
						? `Refreshed ${countLabel}${bibSuffix}`
						: `Refreshed ${countLabel}${bibSuffix} — press Ctrl+V to apply`,
					"success",
					5500,
				);
			} finally {
				busy = false;
				refreshBtn.disabled = false;
				sidebarRefreshBtn.disabled = false;
				refreshBtnLabel.textContent = prevLabel || "Refresh";
				sidebarRefreshLabel.textContent = "Refresh";
			}
		}

		// Wire UI events
		brandBtn.addEventListener("click", () => {
			if (collapsed) {
				collapsed = false;
				renderPillState();
			} else {
				openModal();
			}
		});
		collapseBtn.addEventListener("click", () => {
			collapsed = true;
			renderPillState();
		});
		citeBtn.addEventListener("click", () => openModal());
		refreshBtn.addEventListener("click", () => {
			void handleRefreshDocument();
		});
		closeBtn.addEventListener("click", () => closeModal());
		cancelBtn.addEventListener("click", () => closeModal());
		insertBtn.addEventListener("click", () => {
			void handleInsertCitation();
		});
		backdrop.addEventListener("click", (e) => {
			if (e.target === backdrop) closeModal();
		});

		styleSelect.addEventListener("change", () => {
			hasTabStyleOverride = true;
			activeStyle = styleSelect.value || settingsCiteStyle || DEFAULT_STYLE_ID;
			host.dataset.citeStyle = activeStyle;
			void saveStyle(activeStyle);
		});

		searchInput.addEventListener("input", () => {
			if (searchTimer) clearTimeout(searchTimer);
			const q = searchInput.value;
			searchTimer = setTimeout(() => {
				void runSearch(q);
			}, SEARCH_DEBOUNCE_MS);
		});

		searchInput.addEventListener("keydown", (e) => {
			if (e.key === "Escape") {
				e.preventDefault();
				closeModal();
				return;
			}
			if (e.key === "ArrowDown" && searchResults.length > 0) {
				e.preventDefault();
				highlightedIndex = (highlightedIndex + 1) % searchResults.length;
				updateHighlightClasses();
				return;
			}
			if (e.key === "ArrowUp" && searchResults.length > 0) {
				e.preventDefault();
				highlightedIndex = (highlightedIndex - 1 + searchResults.length) % searchResults.length;
				updateHighlightClasses();
				return;
			}
			if (e.key === "Enter") {
				e.preventDefault();
				if (searchResults.length > 0 && searchInput.value.trim().length > 0) {
					addSearchItemToCluster(searchResults[highlightedIndex]!);
				} else if (selectedChips.length > 0) {
					void handleInsertCitation();
				} else if (searchResults.length > 0) {
					addSearchItemToCluster(searchResults[highlightedIndex]!);
				}
			}
		});

		// Item-level option editors
		locatorInput.addEventListener("input", () => {
			const chip = selectedChips[activeChipIndex];
			if (!chip) return;
			chip.locator = locatorInput.value || undefined;
			const activeLabel = chipsWrap.querySelector<HTMLSpanElement>(".zn-chip.active .zn-chip-label");
			if (activeLabel) {
				const locSuffix = chip.locator?.trim() ? `, ${chip.locator.trim()}` : "";
				activeLabel.textContent = `${chip.title}${locSuffix}`;
			}
		});
		labelSelect.addEventListener("change", () => {
			const chip = selectedChips[activeChipIndex];
			if (!chip) return;
			chip.label = labelSelect.value === "page" ? undefined : labelSelect.value;
		});
		prefixInput.addEventListener("input", () => {
			const chip = selectedChips[activeChipIndex];
			if (!chip) return;
			chip.prefix = prefixInput.value || undefined;
		});
		suffixInput.addEventListener("input", () => {
			const chip = selectedChips[activeChipIndex];
			if (!chip) return;
			chip.suffix = suffixInput.value || undefined;
		});
		saCheck.addEventListener("change", () => {
			const chip = selectedChips[activeChipIndex];
			if (!chip) return;
			chip.suppressAuthor = saCheck.checked || undefined;
		});
		aoCheck.addEventListener("change", () => {
			const chip = selectedChips[activeChipIndex];
			if (!chip) return;
			chip.authorOnly = aoCheck.checked || undefined;
		});

		// Global shortcut listener (`Ctrl+Alt+C` / `Cmd+Shift+C`) + `Escape` when modal open
		window.addEventListener(
			"keydown",
			(e) => {
				if (modalOpen && e.key === "Escape") {
					e.preventDefault();
					e.stopPropagation();
					closeModal();
					return;
				}
				if (isCiteShortcutEvent(e)) {
					if (!sidebarEnabled) return;
					e.preventDefault();
					e.stopPropagation();
					if (modalOpen) {
						closeModal();
					} else {
						openModal();
					}
				}
			},
			true,
		);

		globalThis.chrome?.storage?.onChanged?.addListener((changes, areaName) => {
			if (areaName !== "local") return;
			const settingsChange = changes[STORAGE_KEY_SETTINGS];
			if (settingsChange) {
				const prefs = parseSidebarPreferences(settingsChange.newValue);
				const themeChanged = prefs.gdocsTheme !== themePref;
				const styleChanged = prefs.citeStyle !== settingsCiteStyle;
				const engineChanged = prefs.citeEngine !== settingsCiteEngine;
				themePref = prefs.gdocsTheme;
				settingsCiteStyle = prefs.citeStyle;
				settingsCiteEngine = prefs.citeEngine;
				host.dataset.citeEngine = settingsCiteEngine;
				applySidebarEnabled(prefs.gdocsSidebarEnabled);
				if (themeChanged) {
					void syncThemeFromDesktop();
				}
				if (styleChanged && !hasTabStyleOverride) {
					activeStyle = prefs.citeStyle;
					host.dataset.citeStyle = activeStyle;
					renderStyleOptions();
				}
				if (engineChanged && modalOpen) {
					host.dataset.citeEngine = settingsCiteEngine;
				}
			}
		});

		renderStyleOptions();
		renderPillState();
		void loadAndApplyPreferences();
	};

	if (document.body) {
		mountRoot();
	} else {
		document.addEventListener("DOMContentLoaded", mountRoot, { once: true });
	}
}

initGdocsCite();

// SPDX-License-Identifier: Apache-2.0

/**
 * Lightweight Google Docs citation content script for Zinc.
 *
 * Scoped strictly to `https://docs.google.com/document/*` (`run_at: "document_idle"`).
 * Renders an isolated shadow-DOM floating pill (Cite / Refresh) and inline Citation Picker
 * modal with zero CSS leakage into Google Docs.
 */

import {
	extractCitationAnchorsFromHtml,
	htmlToPlainText,
	isGoogleDocsDocumentUrl,
	refreshHtmlWithFormattedClusters,
	wrapCitationHtmlWithAnchor,
	type GdocsCiteItem,
} from "./gdocs_cite_core.ts";
import {
	STORAGE_KEY_GDOCS_STYLE,
	type CiteDocumentData,
	type CiteRpcResponse,
	type CiteSearchData,
	type CiteSearchItem,
	type CiteStyleSummary,
	type CiteStylesData,
} from "./types.ts";

const HOST_ID = "zinc-gdocs-cite-host";
const INSTALL_FLAG = "__ZINC_GDOCS_CITE_INSTALLED__";
const DEFAULT_STYLE_ID = "apa";
const SEARCH_DEBOUNCE_MS = 180;

const FALLBACK_STYLES: CiteStyleSummary[] = [
	{ id: "apa", title: "APA 7th edition" },
	{ id: "vancouver", title: "Vancouver" },
	{ id: "nature", title: "Nature" },
	{ id: "ieee", title: "IEEE" },
	{ id: "chicago-author-date", title: "Chicago (Author-Date)" },
	{ id: "modern-language-association", title: "MLA 9th edition" },
	{ id: "harvard-cite-them-right", title: "Harvard" },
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
		const res = await storage.get(STORAGE_KEY_GDOCS_STYLE);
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

function buildStylesheet(): string {
	return `
:host {
  all: initial;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Oxygen, sans-serif;
  color: #1f2328;
}

* {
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
  background: rgba(255, 255, 255, 0.96);
  backdrop-filter: blur(10px);
  border: 1px solid #d0d7de;
  border-right: none;
  border-radius: 12px 0 0 12px;
  padding: 9px 5px;
  box-shadow: -4px 4px 18px rgba(15, 23, 42, 0.14);
  font-size: 11px;
  line-height: 1;
  transition: padding-right 140ms ease, box-shadow 140ms ease, opacity 140ms ease;
}

.zn-pill-wrap:hover {
  padding-right: 8px;
  box-shadow: -6px 6px 22px rgba(15, 23, 42, 0.18);
}

.zn-pill-wrap.sidebar-open {
  display: none;
}

.zn-pill-wrap.collapsed {
  padding: 8px 4px;
}

.zn-brand {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: #1f5c4a;
  color: #ffffff;
  font-weight: 700;
  font-size: 12px;
  border: none;
  cursor: pointer;
  padding: 0;
  flex-shrink: 0;
}

.zn-brand:hover {
  background: #18493b;
}

.zn-pill-btn {
  appearance: none;
  border: 1px solid #d0d7de;
  background: #f6f8fa;
  color: #1f2328;
  border-radius: 7px;
  padding: 6px 8px;
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  transition: background 120ms ease, border-color 120ms ease;
}

.zn-pill-wrap .zn-pill-btn {
  writing-mode: vertical-rl;
  transform: rotate(180deg);
  padding: 8px 4px;
  letter-spacing: 0.03em;
  border-radius: 6px;
}

.zn-pill-btn:hover {
  background: #eaeef2;
  border-color: #afb8c1;
}

.zn-pill-btn.primary {
  background: #1f5c4a;
  border-color: #1f5c4a;
  color: #ffffff;
}

.zn-pill-btn.primary:hover {
  background: #18493b;
}

.zn-pill-btn:disabled {
  opacity: 0.55;
  cursor: default;
}

.zn-collapse-btn {
  appearance: none;
  border: none;
  background: transparent;
  color: #57606a;
  width: 20px;
  height: 20px;
  border-radius: 6px;
  cursor: pointer;
  font-size: 13px;
  line-height: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0;
}

.zn-collapse-btn:hover {
  background: #eaeef2;
  color: #1f2328;
}

.zn-toast {
  position: fixed;
  right: 48px;
  bottom: 20px;
  z-index: 2147483643;
  max-width: 380px;
  background: #1f2328;
  color: #ffffff;
  border-radius: 8px;
  padding: 9px 13px;
  font-size: 12.5px;
  line-height: 1.4;
  box-shadow: 0 8px 24px rgba(15, 23, 42, 0.22);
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
  background: #9f1239;
}

.zn-toast.success {
  background: #16523f;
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
  background: rgba(255, 255, 255, 0.98);
  backdrop-filter: blur(12px);
  border: none;
  border-left: 1px solid #d0d7de;
  border-radius: 0;
  box-shadow: -10px 0 32px rgba(15, 23, 42, 0.14);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.zn-modal-header {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 11px 12px;
  border-bottom: 1px solid #eaeef2;
  background: #f6f8fa;
}

.zn-modal-title {
  font-size: 13.5px;
  font-weight: 600;
  color: #1f2328;
  margin-right: auto;
  white-space: nowrap;
}

.zn-style-select {
  max-width: 150px;
  border: 1px solid #d0d7de;
  border-radius: 6px;
  padding: 4px 6px;
  font-size: 11.5px;
  background: #ffffff;
  color: #1f2328;
}

.zn-close-btn {
  appearance: none;
  border: none;
  background: transparent;
  color: #57606a;
  font-size: 17px;
  line-height: 1;
  width: 26px;
  height: 26px;
  border-radius: 6px;
  cursor: pointer;
}

.zn-close-btn:hover {
  background: #eaeef2;
  color: #1f2328;
}

.zn-modal-body {
  padding: 12px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

.zn-search-input {
  width: 100%;
  border: 1px solid #d0d7de;
  border-radius: 8px;
  padding: 8px 11px;
  font-size: 13px;
  color: #1f2328;
  background: #ffffff;
  outline: none;
}

.zn-search-input:focus {
  border-color: #1f5c4a;
  box-shadow: 0 0 0 2px rgba(31, 92, 74, 0.16);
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
  padding: 4px 8px;
  border-radius: 999px;
  border: 1px solid #cbd5e1;
  background: #f1f5f9;
  color: #1f2328;
  font-size: 12px;
  cursor: pointer;
}

.zn-chip.active {
  border-color: #1f5c4a;
  background: #e6f4ef;
  color: #143e31;
}

.zn-chip-label {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 220px;
}

.zn-chip-remove {
  appearance: none;
  border: none;
  background: transparent;
  color: #57606a;
  font-size: 13px;
  line-height: 1;
  padding: 0 2px;
  cursor: pointer;
}

.zn-chip-remove:hover {
  color: #b91c1c;
}

.zn-item-opts {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
  padding: 9px 10px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
}

.zn-field {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.zn-field label {
  font-size: 11px;
  color: #57606a;
  font-weight: 500;
}

.zn-field input,
.zn-field select {
  border: 1px solid #d0d7de;
  border-radius: 6px;
  padding: 5px 7px;
  font-size: 12px;
  background: #ffffff;
  color: #1f2328;
}

.zn-check-row {
  grid-column: 1 / -1;
  display: flex;
  align-items: center;
  gap: 14px;
  font-size: 12px;
  color: #334155;
}

.zn-check-row label {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.zn-status-note {
  font-size: 12px;
  color: #57606a;
  padding: 6px 8px;
  border-radius: 6px;
  background: #f6f8fa;
}

.zn-status-note.error {
  color: #9f1239;
  background: #fff1f2;
}

.zn-results {
  border: 1px solid #eaeef2;
  border-radius: 8px;
  max-height: 220px;
  overflow-y: auto;
  background: #ffffff;
}

.zn-result-row {
  display: flex;
  flex-direction: column;
  gap: 2px;
  width: 100%;
  text-align: left;
  border: none;
  border-bottom: 1px solid #f1f5f9;
  background: #ffffff;
  padding: 8px 10px;
  cursor: pointer;
}

.zn-result-row:last-child {
  border-bottom: none;
}

.zn-result-row:hover,
.zn-result-row.highlighted {
  background: #f0f9f5;
}

.zn-result-title {
  font-size: 12.5px;
  font-weight: 600;
  color: #1f2328;
  line-height: 1.3;
}

.zn-result-meta {
  font-size: 11.5px;
  color: #57606a;
  line-height: 1.3;
}

.zn-modal-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 10px 14px;
  border-top: 1px solid #eaeef2;
  background: #f8fafc;
}

.zn-hint {
  font-size: 11px;
  color: #64748b;
}

.zn-footer-actions {
  display: flex;
  align-items: center;
  gap: 8px;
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

export function initGdocsCite(): void {
	if (typeof window === "undefined" || typeof document === "undefined") return;
	if (!isGoogleDocsDocumentUrl(window.location.href)) return;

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
		let stylesLoaded = false;
		let activeStyle = DEFAULT_STYLE_ID;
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

		// Floating pill
		const pill = document.createElement("div");
		pill.className = "zn-pill-wrap";
		pill.setAttribute("role", "toolbar");
		pill.setAttribute("aria-label", "Zinc Citations");

		const brandBtn = document.createElement("button");
		brandBtn.type = "button";
		brandBtn.className = "zn-brand";
		brandBtn.textContent = "Z";
		brandBtn.title = "Zinc Citations";

		const citeBtn = document.createElement("button");
		citeBtn.type = "button";
		citeBtn.className = "zn-pill-btn primary";
		citeBtn.textContent = "Cite";
		citeBtn.title = "Insert Zinc citation (Ctrl+Alt+C / Cmd+Shift+C)";

		const refreshBtn = document.createElement("button");
		refreshBtn.type = "button";
		refreshBtn.className = "zn-pill-btn";
		refreshBtn.textContent = "Refresh";
		refreshBtn.title = "Refresh citations and bibliography from clipboard";

		const collapseBtn = document.createElement("button");
		collapseBtn.type = "button";
		collapseBtn.className = "zn-collapse-btn";
		collapseBtn.textContent = "−";
		collapseBtn.title = "Collapse Zinc toolbar";
		collapseBtn.setAttribute("aria-label", "Collapse Zinc toolbar");

		pill.append(brandBtn, citeBtn, refreshBtn, collapseBtn);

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

		const modalTitle = document.createElement("div");
		modalTitle.className = "zn-modal-title";
		modalTitle.textContent = "Zinc Citation";

		const styleSelect = document.createElement("select");
		styleSelect.className = "zn-style-select";
		styleSelect.setAttribute("aria-label", "Citation style");

		const sidebarRefreshBtn = document.createElement("button");
		sidebarRefreshBtn.type = "button";
		sidebarRefreshBtn.className = "zn-pill-btn";
		sidebarRefreshBtn.textContent = "Refresh";
		sidebarRefreshBtn.title = "Refresh citations and bibliography from clipboard";
		sidebarRefreshBtn.addEventListener("click", () => {
			void handleRefreshDocument();
		});

		const closeBtn = document.createElement("button");
		closeBtn.type = "button";
		closeBtn.className = "zn-close-btn";
		closeBtn.textContent = "›";
		closeBtn.title = "Collapse to right-edge tab";
		closeBtn.setAttribute("aria-label", "Close");

		header.append(modalTitle, styleSelect, sidebarRefreshBtn, closeBtn);

		const body = document.createElement("div");
		body.className = "zn-modal-body";

		const searchInput = document.createElement("input");
		searchInput.type = "search";
		searchInput.className = "zn-search-input";
		searchInput.placeholder = "Search your Zinc library by title, author, year, or DOI…";
		searchInput.setAttribute("aria-label", "Search Zinc library");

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

		body.append(searchInput, chipsWrap, itemOptsWrap, statusNote, resultsWrap);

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

		modal.append(header, body, footer);
		backdrop.appendChild(modal);

		shadow.append(pill, toast, backdrop);
		document.body.appendChild(host);

		// Stop keyboard propagation out of modal so Google Docs does not hijack typing.
		for (const evtName of ["keydown", "keypress", "keyup"] as const) {
			modal.addEventListener(evtName, (e) => {
				e.stopPropagation();
			});
		}

		function showToast(message: string, kind: "info" | "success" | "error" = "info", durationMs = 4200): void {
			if (toastTimer) clearTimeout(toastTimer);
			toast.textContent = message;
			toast.className = `zn-toast visible${kind === "info" ? "" : ` ${kind}`}`;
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
				rm.textContent = "×";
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
				metaEl.textContent = formatItemMeta(item);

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
			activeStyle = await loadSavedStyle();
			renderStyleOptions();
			const res = await sendRuntimeMessage<CiteStylesData>({ type: "zinc:gdocs:citeStyles" });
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
			if (!res.ok) {
				searchResults = [];
				renderResults();
				setStatusNote(res.error || "Could not reach Zinc Desktop.", true);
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
				closeModal();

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
			const prevLabel = refreshBtn.textContent;
			refreshBtn.textContent = "Refreshing…";

			try {
				const clipboardHtml = await readClipboardHtml();
				const anchors = clipboardHtml ? extractCitationAnchorsFromHtml(clipboardHtml) : [];
				if (!clipboardHtml || anchors.length === 0) {
					showToast("Select all (Ctrl+A), copy (Ctrl+C), then click Refresh", "info", 5200);
					return;
				}

				activeStyle = await loadSavedStyle();
				knownClusters = anchors.map((a) => a.items);

				const res = await sendRuntimeMessage<CiteDocumentData>({
					type: "zinc:gdocs:citeDocument",
					style: activeStyle,
					format: "html",
					wantBibliography: true,
					citations: anchors.map((a, idx) => ({ id: `c${idx}`, items: a.items })),
				});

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
				refreshBtn.textContent = prevLabel;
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
			activeStyle = styleSelect.value || DEFAULT_STYLE_ID;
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

		renderStyleOptions();
		renderPillState();
	};

	if (document.body) {
		mountRoot();
	} else {
		document.addEventListener("DOMContentLoaded", mountRoot, { once: true });
	}
}

initGdocsCite();

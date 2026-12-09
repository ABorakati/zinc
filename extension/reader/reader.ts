// SPDX-License-Identifier: MIT OR Apache-2.0
// Zinc Browser Extension Clean-Room Reader Controller
// Supports EPUB 2/3, sanitized HTML Web Snapshots, PDFs, and generic attachments.

import { parseEpub, type EpubBook, type EpubTocItem } from "./epub";
import { decodeSnapshotBytes, mountSnapshotIframe, sanitizeSnapshotHtml } from "./snapshot";

export type AttachmentKind = "epub" | "snapshot" | "pdf" | "other";
export type ReaderTheme = "light" | "sepia" | "dark";

export interface AttachmentMeta {
  key: string;
  title: string;
  contentType: string;
  filename: string;
  url: string | null;
}

export interface ReaderPrefs {
  theme: ReaderTheme;
  fontPercent: number;
  tocOpen: boolean;
}

declare global {
  // Set by `zn-bridge.js` when loaded in the Zinc browser extension.
  // eslint-disable-next-line no-var
  var znApiFetch: ((input: RequestInfo | URL, init?: RequestInit) => Promise<Response>) | undefined;
}

const PREFS_STORAGE_KEY = "zinc.reader.prefs.v1";
const MIN_FONT_PERCENT = 75;
const MAX_FONT_PERCENT = 175;
const FONT_STEP = 10;

// ---------------------------------------------------------------------------
// Pure Helpers (exported for unit testing)
// ---------------------------------------------------------------------------

/** Parses `?attachment=<key>&host=<name>` from a query string. */
export function parseAttachmentParams(search: string): {
  key: string | null;
  host: string | null;
} {
  const params = new URLSearchParams(search);
  const rawKey = params.get("attachment")?.trim() ?? "";
  // Reject malformed keys with path traversal or slashes.
  const key = rawKey && /^[A-Za-z0-9_-]{1,64}$/.test(rawKey) ? rawKey : null;
  const host = params.get("host")?.trim() || null;
  return { key, host };
}

/** Extracts a filename from a `Content-Disposition` header if present. */
export function extractFilenameFromDisposition(header: string | null): string | null {
  if (!header) return null;
  const star = /filename\*\s*=\s*(?:UTF-8''|utf-8'')([^;\r\n]+)/i.exec(header);
  if (star) {
    try {
      return decodeURIComponent(star[1].trim().replace(/^["']|["']$/g, ""));
    } catch {
      return star[1].trim().replace(/^["']|["']$/g, "");
    }
  }
  const plain = /filename\s*=\s*"([^"]+)"|filename\s*=\s*([^;\r\n]+)/i.exec(header);
  if (plain) {
    return (plain[1] ?? plain[2] ?? "").trim() || null;
  }
  return null;
}

function normalizeMime(contentType: string | null | undefined): string {
  if (!contentType) return "";
  return contentType.split(";")[0].trim().toLowerCase();
}

function getExtension(filename: string | null | undefined): string {
  if (!filename) return "";
  const clean = filename.split(/[?#]/)[0].trim();
  const dot = clean.lastIndexOf(".");
  if (dot <= 0 || dot === clean.length - 1) return "";
  return clean.slice(dot + 1).toLowerCase();
}

function sniffMagicKind(bytes?: Uint8Array): AttachmentKind | null {
  if (!bytes || bytes.length < 4) return null;
  // PDF header `%PDF-`
  if (
    bytes.length >= 5 &&
    bytes[0] === 0x25 &&
    bytes[1] === 0x50 &&
    bytes[2] === 0x44 &&
    bytes[3] === 0x46 &&
    bytes[4] === 0x2d
  ) {
    return "pdf";
  }
  // ZIP header `PK\x03\x04` containing EPUB mimetype signature
  if (bytes[0] === 0x50 && bytes[1] === 0x4b && bytes[2] === 0x03 && bytes[3] === 0x04) {
    const sampleLen = Math.min(bytes.length, 256);
    let ascii = "";
    for (let i = 0; i < sampleLen; i++) {
      ascii += String.fromCharCode(bytes[i]);
    }
    if (ascii.includes("application/epub+zip") || ascii.includes("META-INF/container.xml")) {
      return "epub";
    }
  }
  // HTML sniff (skip UTF-8 BOM + whitespace)
  let offset = 0;
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    offset = 3;
  }
  const head = new TextDecoder("utf-8", { fatal: false })
    .decode(bytes.subarray(offset, Math.min(bytes.length, offset + 512)))
    .trimStart()
    .toLowerCase();
  if (head.startsWith("<!doctype html") || head.startsWith("<html") || head.includes("<html")) {
    return "snapshot";
  }
  return null;
}

/**
 * Classifies an attachment into `"epub"`, `"snapshot"`, `"pdf"`, or `"other"`
 * based on MIME type, filename extension, and optional magic-byte fallback.
 */
export function detectAttachmentKind(
  contentType: string | null | undefined,
  filename: string | null | undefined,
  bytes?: Uint8Array,
): AttachmentKind {
  const mime = normalizeMime(contentType);
  const ext = getExtension(filename);

  if (mime === "application/epub+zip" || mime === "application/epub" || ext === "epub") {
    return "epub";
  }
  if (
    mime === "text/html" ||
    mime === "application/xhtml+xml" ||
    ext === "html" ||
    ext === "htm" ||
    ext === "xhtml"
  ) {
    return "snapshot";
  }
  if (mime === "application/pdf" || ext === "pdf") {
    return "pdf";
  }

  const sniffed = sniffMagicKind(bytes);
  return sniffed ?? "other";
}

/** Formats a byte count into a human-readable string (e.g. `1.4 MB`). */
export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB"];
  let value = bytes / 1024;
  let unitIdx = 0;
  while (value >= 1024 && unitIdx < units.length - 1) {
    value /= 1024;
    unitIdx++;
  }
  return `${value.toFixed(value >= 10 ? 1 : 2)} ${units[unitIdx]}`;
}

/** Builds Quiet Paper theme & typography CSS injected into EPUB chapter iframes. */
export function buildEpubThemeCss(theme: ReaderTheme, fontPercent: number): string {
  const palette =
    theme === "dark"
      ? {
          scheme: "dark",
          bg: "#1E1D1B",
          fg: "#EDEBE6",
          muted: "#A29E94",
          link: "#7BA3E6",
          border: "#35332F",
          codeBg: "#272623",
        }
      : theme === "sepia"
        ? {
            scheme: "light",
            bg: "#FBF6EA",
            fg: "#3B3123",
            muted: "#746652",
            link: "#8C4E1F",
            border: "#DDD1B6",
            codeBg: "#EFE6D2",
          }
        : {
            scheme: "light",
            bg: "#FFFFFF",
            fg: "#23221F",
            muted: "#6B675F",
            link: "#2B5FA8",
            border: "#E4E1DA",
            codeBg: "#F4F2EE",
          };

  const basePx = Math.round((17 * fontPercent) / 100);
  return `
:root { color-scheme: ${palette.scheme}; }
html, body {
  background-color: ${palette.bg} !important;
  color: ${palette.fg} !important;
  font-family: "Source Serif 4", "Iowan Old Style", "Palatino Linotype", Georgia, serif;
  font-size: ${basePx}px !important;
}
a, a:link { color: ${palette.link} !important; }
blockquote {
  border-left: 3px solid ${palette.border};
  margin-left: 0;
  padding-left: 1em;
  color: ${palette.muted};
}
pre, code {
  background-color: ${palette.codeBg};
  border-radius: 4px;
}
hr { border: none; border-top: 1px solid ${palette.border}; }
`;
}

/** Builds gentle theme/zoom CSS injected into HTML web-snapshot iframes. */
export function buildSnapshotOverrideCss(theme: ReaderTheme, fontPercent: number): string {
  const rules: string[] = [
    `mark[data-zinc-find="1"] { background: #fde68a !important; color: #1f1b16 !important; border-radius: 2px; }`,
    `mark[data-zinc-find-active="1"] { background: #f59e0b !important; color: #141413 !important; outline: 2px solid #d97706 !important; }`,
  ];
  if (fontPercent !== 100) {
    rules.push(`html { zoom: ${(fontPercent / 100).toFixed(2)}; }`);
  }
  if (theme === "sepia") {
    rules.push(`html { filter: sepia(0.32) contrast(0.96); background: #FBF6EA; }`);
  } else if (theme === "dark") {
    rules.push(
      `html { filter: invert(0.92) hue-rotate(180deg); background: #1E1D1B; }`,
      `img, video, picture, canvas, svg { filter: invert(1) hue-rotate(180deg); }`,
    );
  }
  return rules.join("\n");
}

function isSafeHttpUrl(url: string | null | undefined): url is string {
  return Boolean(url && /^https?:\/\//i.test(url.trim()));
}

function basenameFromPath(path: string | null | undefined): string {
  if (!path) return "";
  const parts = path.replace(/\\/g, "/").split("/");
  return parts[parts.length - 1] ?? "";
}

// ---------------------------------------------------------------------------
// Preferences & View-State Persistence
// ---------------------------------------------------------------------------

function loadPrefs(): ReaderPrefs {
  const defaults: ReaderPrefs = { theme: "light", fontPercent: 100, tocOpen: true };
  try {
    const raw = localStorage.getItem(PREFS_STORAGE_KEY);
    if (!raw) return defaults;
    const parsed = JSON.parse(raw) as Partial<ReaderPrefs>;
    const theme: ReaderTheme =
      parsed.theme === "sepia" || parsed.theme === "dark" || parsed.theme === "light"
        ? parsed.theme
        : "light";
    const fontPercent =
      typeof parsed.fontPercent === "number" && Number.isFinite(parsed.fontPercent)
        ? Math.min(MAX_FONT_PERCENT, Math.max(MIN_FONT_PERCENT, Math.round(parsed.fontPercent)))
        : 100;
    const tocOpen = typeof parsed.tocOpen === "boolean" ? parsed.tocOpen : true;
    return { theme, fontPercent, tocOpen };
  } catch {
    return defaults;
  }
}

function savePrefs(prefs: ReaderPrefs): void {
  try {
    localStorage.setItem(PREFS_STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // Ignore storage quota / restricted context errors.
  }
}

function localChapterKey(attachmentKey: string): string {
  return `zinc.reader.chapter.${attachmentKey}`;
}

async function loadSavedChapter(
  apiFetch: typeof fetch,
  attachmentKey: string,
): Promise<number> {
  try {
    const res = await apiFetch(`/api/attachments/${encodeURIComponent(attachmentKey)}/view-state`);
    if (res.ok) {
      const json = (await res.json()) as { chapterIndex?: unknown };
      if (typeof json.chapterIndex === "number" && Number.isInteger(json.chapterIndex) && json.chapterIndex >= 0) {
        return json.chapterIndex;
      }
    }
  } catch {
    // Fall back to localStorage below.
  }
  try {
    const raw = localStorage.getItem(localChapterKey(attachmentKey));
    const parsed = raw ? Number.parseInt(raw, 10) : 0;
    return Number.isInteger(parsed) && parsed >= 0 ? parsed : 0;
  } catch {
    return 0;
  }
}

async function saveChapterState(
  apiFetch: typeof fetch,
  attachmentKey: string,
  chapterIndex: number,
): Promise<void> {
  try {
    localStorage.setItem(localChapterKey(attachmentKey), String(chapterIndex));
  } catch {
    // Non-fatal
  }
  try {
    await apiFetch(`/api/attachments/${encodeURIComponent(attachmentKey)}/view-state`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ chapterIndex }),
    });
  } catch {
    // View-state endpoint may not be wired in every host mode.
  }
}

// ---------------------------------------------------------------------------
// In-Frame Find Highlighting
// ---------------------------------------------------------------------------

interface FindController {
  matches: HTMLElement[];
  activeIndex: number;
  clear(doc: Document | null): void;
  search(doc: Document | null, query: string): { total: number; active: number };
  step(delta: number): { total: number; active: number };
}

function createFindController(): FindController {
  const ctrl: FindController = {
    matches: [],
    activeIndex: -1,

    clear(doc: Document | null) {
      this.matches = [];
      this.activeIndex = -1;
      if (!doc) return;
      const marks = doc.querySelectorAll('mark[data-zinc-find="1"]');
      for (const mark of Array.from(marks)) {
        const parent = mark.parentNode;
        if (!parent) continue;
        while (mark.firstChild) {
          parent.insertBefore(mark.firstChild, mark);
        }
        parent.removeChild(mark);
        parent.normalize();
      }
    },

    search(doc: Document | null, query: string) {
      this.clear(doc);
      const needle = query.trim();
      if (!doc || !doc.body || !needle) {
        return { total: 0, active: 0 };
      }

      const lowerNeedle = needle.toLowerCase();
      const walker = doc.createTreeWalker(doc.body, NodeFilter.SHOW_TEXT, {
        acceptNode(node) {
          const parentTag = node.parentElement?.tagName.toLowerCase() ?? "";
          if (parentTag === "script" || parentTag === "style") {
            return NodeFilter.FILTER_REJECT;
          }
          return node.nodeValue && node.nodeValue.toLowerCase().includes(lowerNeedle)
            ? NodeFilter.FILTER_ACCEPT
            : NodeFilter.FILTER_SKIP;
        },
      });

      const textNodes: Text[] = [];
      let current = walker.nextNode();
      while (current) {
        textNodes.push(current as Text);
        current = walker.nextNode();
      }

      for (const textNode of textNodes) {
        const text = textNode.nodeValue ?? "";
        const lowerText = text.toLowerCase();
        let start = 0;
        let idx = lowerText.indexOf(lowerNeedle, start);
        if (idx === -1) continue;

        const frag = doc.createDocumentFragment();
        while (idx !== -1) {
          if (idx > start) {
            frag.appendChild(doc.createTextNode(text.slice(start, idx)));
          }
          const mark = doc.createElement("mark");
          mark.setAttribute("data-zinc-find", "1");
          mark.textContent = text.slice(idx, idx + needle.length);
          frag.appendChild(mark);
          this.matches.push(mark);
          start = idx + needle.length;
          idx = lowerText.indexOf(lowerNeedle, start);
        }
        if (start < text.length) {
          frag.appendChild(doc.createTextNode(text.slice(start)));
        }
        textNode.parentNode?.replaceChild(frag, textNode);
      }

      if (this.matches.length > 0) {
        this.activeIndex = 0;
        this.activateCurrent();
      }
      return { total: this.matches.length, active: this.matches.length > 0 ? 1 : 0 };
    },

    step(delta: number) {
      if (this.matches.length === 0) {
        return { total: 0, active: 0 };
      }
      this.activeIndex =
        (this.activeIndex + delta + this.matches.length) % this.matches.length;
      this.activateCurrent();
      return { total: this.matches.length, active: this.activeIndex + 1 };
    },
  } as FindController & { activateCurrent(): void };

  (ctrl as FindController & { activateCurrent(): void }).activateCurrent = function () {
    for (let i = 0; i < this.matches.length; i++) {
      if (i === this.activeIndex) {
        this.matches[i].setAttribute("data-zinc-find-active", "1");
      } else {
        this.matches[i].removeAttribute("data-zinc-find-active");
      }
    }
    const activeEl = this.matches[this.activeIndex];
    activeEl?.scrollIntoView({ behavior: "smooth", block: "center" });
  };

  return ctrl;
}

// ---------------------------------------------------------------------------
// Reader UI Controller
// ---------------------------------------------------------------------------

function byId<T extends HTMLElement>(id: string): T {
  const el = document.getElementById(id);
  if (!el) throw new Error(`Reader UI element missing: #${id}`);
  return el as T;
}

async function fetchAttachmentData(
  apiFetch: typeof fetch,
  key: string,
): Promise<{ meta: AttachmentMeta; bytes: Uint8Array; responseContentType: string }> {
  const encodedKey = encodeURIComponent(key);

  const [metaResult, fileRes] = await Promise.all([
    apiFetch(`/api/items/${encodedKey}`)
      .then(async (res) => (res.ok ? ((await res.json()) as Record<string, unknown>) : null))
      .catch(() => null),
    apiFetch(`/api/attachments/${encodedKey}/file`),
  ]);

  if (!fileRes.ok) {
    let reason = `HTTP ${fileRes.status}`;
    try {
      const errBody = await fileRes.text();
      if (errBody) {
        try {
          const parsed = JSON.parse(errBody) as { error?: string };
          if (parsed.error) reason = `${reason}: ${parsed.error}`;
          else reason = `${reason}: ${errBody.slice(0, 200)}`;
        } catch {
          reason = `${reason}: ${errBody.slice(0, 200)}`;
        }
      }
    } catch {
      // Ignore response read failure
    }
    throw new Error(`Could not load attachment file (${reason})`);
  }

  const buffer = await fileRes.arrayBuffer();
  const bytes = new Uint8Array(buffer);
  const responseContentType = fileRes.headers.get("content-type") ?? "";
  const dispFilename = extractFilenameFromDisposition(fileRes.headers.get("content-disposition"));

  const data = (
    metaResult && typeof metaResult.data === "object" && metaResult.data !== null
      ? metaResult.data
      : metaResult ?? {}
  ) as Record<string, unknown>;

  const rawFilename =
    (typeof data.filename === "string" && data.filename.trim()) ||
    dispFilename ||
    basenameFromPath(typeof data.path === "string" ? data.path : null) ||
    `${key}`;

  const rawTitle =
    (typeof data.title === "string" && data.title.trim()) || rawFilename || "Attachment";

  const contentType =
    (typeof data.contentType === "string" && data.contentType.trim()) ||
    responseContentType ||
    "application/octet-stream";

  const rawUrl = typeof data.url === "string" && data.url.trim() ? data.url.trim() : null;

  return {
    meta: {
      key,
      title: rawTitle,
      contentType,
      filename: rawFilename,
      url: isSafeHttpUrl(rawUrl) ? rawUrl : null,
    },
    bytes,
    responseContentType,
  };
}

export function initReader(): void {
  if (typeof document === "undefined" || !document.getElementById("reader-stage")) {
    return;
  }

  const btnToc = byId<HTMLButtonElement>("btn-toc");
  const btnTocClose = byId<HTMLButtonElement>("btn-toc-close");
  const docBadge = byId<HTMLSpanElement>("doc-badge");
  const docTitle = byId<HTMLHeadingElement>("doc-title");
  const docSubtitle = byId<HTMLSpanElement>("doc-subtitle");
  const epubNav = byId<HTMLDivElement>("epub-nav");
  const btnPrev = byId<HTMLButtonElement>("btn-prev");
  const btnNext = byId<HTMLButtonElement>("btn-next");
  const chapterIndicator = byId<HTMLSpanElement>("chapter-indicator");
  const btnFind = byId<HTMLButtonElement>("btn-find");
  const fontControls = byId<HTMLDivElement>("font-controls");
  const btnFontDec = byId<HTMLButtonElement>("btn-font-dec");
  const btnFontInc = byId<HTMLButtonElement>("btn-font-inc");
  const fontSizeLabel = byId<HTMLSpanElement>("font-size-label");
  const btnOpenUrl = byId<HTMLAnchorElement>("btn-open-url");
  const btnDownload = byId<HTMLButtonElement>("btn-download");

  const findBar = byId<HTMLDivElement>("find-bar");
  const findInput = byId<HTMLInputElement>("find-input");
  const findCount = byId<HTMLSpanElement>("find-count");
  const btnFindPrev = byId<HTMLButtonElement>("btn-find-prev");
  const btnFindNext = byId<HTMLButtonElement>("btn-find-next");
  const btnFindClose = byId<HTMLButtonElement>("btn-find-close");

  const tocSidebar = byId<HTMLElement>("toc-sidebar");
  const tocBookTitle = byId<HTMLDivElement>("toc-book-title");
  const tocBookAuthor = byId<HTMLDivElement>("toc-book-author");
  const tocList = byId<HTMLElement>("toc-list");

  const stateLoading = byId<HTMLElement>("state-loading");
  const loadingLabel = byId<HTMLParagraphElement>("loading-label");
  const stateError = byId<HTMLElement>("state-error");
  const errorMessage = byId<HTMLParagraphElement>("error-message");
  const errorDetail = byId<HTMLPreElement>("error-detail");
  const btnRetry = byId<HTMLButtonElement>("btn-retry");
  const docFrame = byId<HTMLIFrameElement>("doc-frame");
  const pdfContainer = byId<HTMLDivElement>("pdf-container");
  const pdfFrame = byId<HTMLIFrameElement>("pdf-frame");
  const stateFallback = byId<HTMLElement>("state-fallback");
  const fallbackType = byId<HTMLDivElement>("fallback-type");
  const fallbackFilename = byId<HTMLHeadingElement>("fallback-filename");
  const fallbackMeta = byId<HTMLParagraphElement>("fallback-meta");
  const fallbackUrl = byId<HTMLParagraphElement>("fallback-url");
  const btnFallbackDownload = byId<HTMLButtonElement>("btn-fallback-download");
  const btnFallbackOpen = byId<HTMLAnchorElement>("btn-fallback-open");

  const themeButtons = Array.from(
    document.querySelectorAll<HTMLButtonElement>("[data-theme-btn]"),
  );

  const prefs = loadPrefs();
  const findCtrl = createFindController();

  let currentKind: AttachmentKind | null = null;
  let currentMeta: AttachmentMeta | null = null;
  let currentBytes: Uint8Array | null = null;
  let currentBook: EpubBook | null = null;
  let currentChapterIndex = 0;
  let currentSnapshotRawHtml: string | null = null;
  let activeBlobUrls: string[] = [];
  let activePdfUrl: string | null = null;
  let pendingFragment: string | null = null;
  let renderSeq = 0;

  const apiFetch: typeof fetch = (input, init) =>
    (globalThis.znApiFetch ?? globalThis.fetch)(input, init);

  function revokeChapterBlobs(): void {
    for (const url of activeBlobUrls) {
      try {
        URL.revokeObjectURL(url);
      } catch {
        // Ignore
      }
    }
    activeBlobUrls = [];
  }

  function revokePdfBlob(): void {
    if (activePdfUrl) {
      try {
        URL.revokeObjectURL(activePdfUrl);
      } catch {
        // Ignore
      }
      activePdfUrl = null;
    }
  }

  function setStage(mode: "loading" | "error" | "doc" | "pdf" | "fallback"): void {
    stateLoading.hidden = mode !== "loading";
    stateError.hidden = mode !== "error";
    docFrame.hidden = mode !== "doc";
    pdfContainer.hidden = mode !== "pdf";
    stateFallback.hidden = mode !== "fallback";
  }

  function showError(message: string, detail?: string): void {
    errorMessage.textContent = message;
    if (detail) {
      errorDetail.textContent = detail;
      errorDetail.hidden = false;
    } else {
      errorDetail.hidden = true;
    }
    setStage("error");
  }

  function applyTheme(theme: ReaderTheme): void {
    prefs.theme = theme;
    document.documentElement.setAttribute("data-theme", theme);
    for (const btn of themeButtons) {
      btn.setAttribute("aria-pressed", String(btn.dataset.themeBtn === theme));
    }
    savePrefs(prefs);
    updateFrameAppearance();
  }

  function applyFontPercent(nextPercent: number): void {
    prefs.fontPercent = Math.min(
      MAX_FONT_PERCENT,
      Math.max(MIN_FONT_PERCENT, Math.round(nextPercent)),
    );
    fontSizeLabel.textContent = `${prefs.fontPercent}%`;
    btnFontDec.disabled = prefs.fontPercent <= MIN_FONT_PERCENT;
    btnFontInc.disabled = prefs.fontPercent >= MAX_FONT_PERCENT;
    savePrefs(prefs);
    updateFrameAppearance();
  }

  function setTocOpen(open: boolean): void {
    prefs.tocOpen = open;
    tocSidebar.hidden = !open;
    btnToc.setAttribute("aria-expanded", String(open));
    savePrefs(prefs);
  }

  function updateFrameAppearance(): void {
    if (currentKind === "epub") {
      const doc = docFrame.contentDocument;
      if (doc) {
        let styleEl = doc.querySelector<HTMLStyleElement>('style[data-zinc-live-theme="1"]');
        if (!styleEl) {
          styleEl = doc.createElement("style");
          styleEl.setAttribute("data-zinc-live-theme", "1");
          doc.head?.appendChild(styleEl);
        }
        styleEl.textContent = buildEpubThemeCss(prefs.theme, prefs.fontPercent);
      }
    } else if (currentKind === "snapshot") {
      const doc = docFrame.contentDocument;
      if (doc) {
        let styleEl = doc.querySelector<HTMLStyleElement>('style[data-zinc-reader-style="1"]');
        if (!styleEl) {
          styleEl = doc.createElement("style");
          styleEl.setAttribute("data-zinc-reader-style", "1");
          doc.head?.appendChild(styleEl);
        }
        styleEl.textContent = buildSnapshotOverrideCss(prefs.theme, prefs.fontPercent);
      } else if (currentSnapshotRawHtml !== null) {
        renderSnapshotHtml(currentSnapshotRawHtml);
      }
    }
  }

  function triggerDownload(): void {
    if (!currentBytes || !currentMeta) return;
    const blob = new Blob([currentBytes as Uint8Array<ArrayBuffer>], {
      type: currentMeta.contentType || "application/octet-stream",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = currentMeta.filename || `${currentMeta.key}.bin`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
  }

  function updateFindCounter(total: number, active: number): void {
    if (!findInput.value.trim()) {
      findCount.textContent = "";
    } else if (total === 0) {
      findCount.textContent = "0 / 0";
    } else {
      findCount.textContent = `${active} / ${total}`;
    }
  }

  function openFindBar(): void {
    if (currentKind !== "epub" && currentKind !== "snapshot") return;
    findBar.hidden = false;
    btnFind.setAttribute("aria-expanded", "true");
    findInput.placeholder =
      currentKind === "epub" ? "Find in chapter…" : "Find in snapshot…";
    findInput.focus();
    findInput.select();
    if (findInput.value.trim()) {
      const res = findCtrl.search(docFrame.contentDocument, findInput.value);
      updateFindCounter(res.total, res.active);
    }
  }

  function closeFindBar(): void {
    findBar.hidden = true;
    btnFind.setAttribute("aria-expanded", "false");
    findCtrl.clear(docFrame.contentDocument);
    findCount.textContent = "";
  }

  function scrollToFragment(fragment: string | null): void {
    if (!fragment) return;
    const doc = docFrame.contentDocument;
    if (!doc) return;
    const target =
      doc.getElementById(fragment) ??
      doc.querySelector<HTMLElement>(`[name="${CSS.escape(fragment)}"]`);
    target?.scrollIntoView({ behavior: "smooth", block: "start" });
  }

  function highlightActiveTocItem(spineIndex: number): void {
    const links = tocList.querySelectorAll<HTMLButtonElement>(".toc-link");
    let matched = false;
    for (const link of Array.from(links)) {
      const idx = Number.parseInt(link.dataset.spineIndex ?? "-1", 10);
      const isMatch = !matched && idx === spineIndex;
      link.classList.toggle("active", isMatch);
      if (isMatch) {
        matched = true;
        link.setAttribute("aria-current", "true");
      } else {
        link.removeAttribute("aria-current");
      }
    }
  }

  function buildTocTree(items: readonly EpubTocItem[]): HTMLUListElement {
    const ul = document.createElement("ul");
    ul.className = "toc-ul";

    for (const item of items) {
      const li = document.createElement("li");
      if (item.spineIndex >= 0) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "toc-link";
        btn.textContent = item.label;
        btn.dataset.spineIndex = String(item.spineIndex);
        if (item.fragment) {
          btn.dataset.fragment = item.fragment;
        }
        btn.addEventListener("click", () => {
          void openEpubChapter(item.spineIndex, item.fragment);
          if (window.innerWidth <= 820) {
            setTocOpen(false);
          }
        });
        li.appendChild(btn);
      } else {
        const span = document.createElement("span");
        span.className = "toc-heading-only";
        span.textContent = item.label;
        li.appendChild(span);
      }

      if (item.children.length > 0) {
        li.appendChild(buildTocTree(item.children));
      }
      ul.appendChild(li);
    }

    return ul;
  }

  function attachFrameInteractionHandlers(): void {
    const doc = docFrame.contentDocument;
    if (!doc) return;

    // Intercept keyboard shortcuts inside the reading iframe too.
    doc.addEventListener("keydown", (ev) => {
      handleGlobalKeydown(ev);
    });

    // Intercept internal EPUB links so clicking a footnote or cross-reference
    // navigates inside Zinc Reader instead of breaking the sandboxed iframe.
    if (currentKind === "epub" && currentBook) {
      doc.addEventListener("click", (ev) => {
        const target = (ev.target as Element | null)?.closest("a[data-zinc-epub-href]");
        if (!target) return;
        const href = target.getAttribute("data-zinc-epub-href");
        const fragment = target.getAttribute("data-zinc-epub-fragment");
        if (!href || !currentBook) return;

        ev.preventDefault();
        const targetIdx = currentBook.findSpineIndex(href);
        if (targetIdx === currentChapterIndex) {
          scrollToFragment(fragment);
        } else if (targetIdx >= 0) {
          void openEpubChapter(targetIdx, fragment);
        }
      });
    }

    if (pendingFragment) {
      const frag = pendingFragment;
      pendingFragment = null;
      scrollToFragment(frag);
    }

    if (!findBar.hidden && findInput.value.trim()) {
      const res = findCtrl.search(doc, findInput.value);
      updateFindCounter(res.total, res.active);
    }
  }

  docFrame.addEventListener("load", () => {
    attachFrameInteractionHandlers();
  });

  async function openEpubChapter(spineIndex: number, fragment: string | null = null): Promise<void> {
    if (!currentBook) return;
    const clamped = Math.max(0, Math.min(currentBook.spine.length - 1, spineIndex));
    const seq = ++renderSeq;

    try {
      const rendered = await currentBook.renderChapter(clamped, {
        urlMode: "blob",
        themeCss: buildEpubThemeCss(prefs.theme, prefs.fontPercent),
      });
      if (seq !== renderSeq) {
        for (const u of rendered.blobUrls) URL.revokeObjectURL(u);
        return;
      }

      revokeChapterBlobs();
      activeBlobUrls = rendered.blobUrls;
      currentChapterIndex = clamped;
      pendingFragment = fragment;

      chapterIndicator.textContent = `${clamped + 1} / ${currentBook.spine.length}`;
      btnPrev.disabled = clamped <= 0;
      btnNext.disabled = clamped >= currentBook.spine.length - 1;
      highlightActiveTocItem(clamped);

      docFrame.setAttribute("sandbox", "allow-same-origin");
      docFrame.removeAttribute("src");
      docFrame.srcdoc = rendered.html;
      setStage("doc");

      if (currentMeta) {
        void saveChapterState(apiFetch, currentMeta.key, clamped);
      }
    } catch (err) {
      showError(
        "Could not render this chapter.",
        err instanceof Error ? err.message : String(err),
      );
    }
  }

  function renderSnapshotHtml(rawHtml: string): void {
    const result = sanitizeSnapshotHtml(rawHtml, {
      extraCss: buildSnapshotOverrideCss(prefs.theme, prefs.fontPercent),
    });

    if (result.title && currentMeta && currentMeta.title === currentMeta.filename) {
      docTitle.textContent = result.title;
      docTitle.title = result.title;
      document.title = `${result.title} — Zinc Reader`;
    }
    if (!currentMeta?.url && result.canonicalUrl) {
      btnOpenUrl.href = result.canonicalUrl;
      btnOpenUrl.hidden = false;
    }

    mountSnapshotIframe(docFrame, result.html);
    setStage("doc");
  }

  function handleGlobalKeydown(ev: KeyboardEvent): void {
    const target = ev.target as HTMLElement | null;
    const isTyping =
      target?.tagName === "INPUT" ||
      target?.tagName === "TEXTAREA" ||
      target?.isContentEditable;

    if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === "f") {
      if (currentKind === "epub" || currentKind === "snapshot") {
        ev.preventDefault();
        openFindBar();
      }
      return;
    }

    if (ev.key === "Escape" && !findBar.hidden) {
      ev.preventDefault();
      closeFindBar();
      return;
    }

    if (isTyping) return;

    if (currentKind === "epub" && currentBook) {
      if (ev.key === "ArrowLeft") {
        ev.preventDefault();
        if (currentChapterIndex > 0) void openEpubChapter(currentChapterIndex - 1);
      } else if (ev.key === "ArrowRight") {
        ev.preventDefault();
        if (currentChapterIndex < currentBook.spine.length - 1) {
          void openEpubChapter(currentChapterIndex + 1);
        }
      } else if (ev.key.toLowerCase() === "t" && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
        ev.preventDefault();
        setTocOpen(tocSidebar.hidden);
      }
    }

    if (currentKind === "epub" || currentKind === "snapshot") {
      if (ev.key === "=" || ev.key === "+") {
        ev.preventDefault();
        applyFontPercent(prefs.fontPercent + FONT_STEP);
      } else if (ev.key === "-") {
        ev.preventDefault();
        applyFontPercent(prefs.fontPercent - FONT_STEP);
      }
    }
  }

  async function loadCurrentAttachment(): Promise<void> {
    revokeChapterBlobs();
    revokePdfBlob();
    closeFindBar();
    currentBook = null;
    currentSnapshotRawHtml = null;
    currentKind = null;

    btnToc.hidden = true;
    tocSidebar.hidden = true;
    epubNav.hidden = true;
    btnFind.hidden = true;
    fontControls.hidden = true;
    btnOpenUrl.hidden = true;
    btnDownload.hidden = true;
    docBadge.hidden = true;
    docSubtitle.hidden = true;

    const { key } = parseAttachmentParams(window.location.search);
    if (!key) {
      showError(
        "No attachment key was provided.",
        "Open this page with ?attachment=<key> from your Zinc library.",
      );
      return;
    }

    loadingLabel.textContent = "Loading attachment…";
    setStage("loading");

    try {
      const { meta, bytes, responseContentType } = await fetchAttachmentData(apiFetch, key);
      currentMeta = meta;
      currentBytes = bytes;

      docTitle.textContent = meta.title;
      docTitle.title = meta.title;
      document.title = `${meta.title} — Zinc Reader`;
      btnDownload.hidden = false;

      if (meta.url) {
        btnOpenUrl.href = meta.url;
        btnOpenUrl.hidden = false;
      }

      const kind = detectAttachmentKind(
        meta.contentType || responseContentType,
        meta.filename,
        bytes,
      );
      currentKind = kind;

      if (kind === "epub") {
        loadingLabel.textContent = "Parsing EPUB…";
        const book = await parseEpub(bytes);
        currentBook = book;

        const bookTitle = book.metadata.title || meta.title;
        const author = book.metadata.creators.join(", ");
        docTitle.textContent = bookTitle;
        docTitle.title = bookTitle;
        document.title = `${bookTitle} — Zinc Reader`;
        if (author) {
          docSubtitle.textContent = author;
          docSubtitle.title = author;
          docSubtitle.hidden = false;
          tocBookAuthor.textContent = author;
          tocBookAuthor.hidden = false;
        }
        tocBookTitle.textContent = bookTitle;

        docBadge.textContent = "EPUB";
        docBadge.hidden = false;
        btnToc.hidden = false;
        epubNav.hidden = false;
        btnFind.hidden = false;
        fontControls.hidden = false;

        tocList.innerHTML = "";
        tocList.appendChild(buildTocTree(book.toc));
        setTocOpen(prefs.tocOpen && window.innerWidth > 820);

        const savedChapter = await loadSavedChapter(apiFetch, key);
        const initialChapter = savedChapter < book.spine.length ? savedChapter : 0;
        await openEpubChapter(initialChapter);
        return;
      }

      if (kind === "snapshot") {
        docBadge.textContent = "HTML";
        docBadge.hidden = false;
        btnFind.hidden = false;
        fontControls.hidden = false;

        const decoded = decodeSnapshotBytes(bytes, responseContentType || meta.contentType);
        currentSnapshotRawHtml = decoded.html;
        renderSnapshotHtml(decoded.html);
        return;
      }

      if (kind === "pdf") {
        docBadge.textContent = "PDF";
        docBadge.hidden = false;

        const pdfBlob = new Blob([bytes as Uint8Array<ArrayBuffer>], { type: "application/pdf" });
        activePdfUrl = URL.createObjectURL(pdfBlob);
        pdfFrame.src = activePdfUrl;
        setStage("pdf");
        return;
      }

      // Generic file fallback card
      docBadge.textContent = "FILE";
      docBadge.hidden = false;
      fallbackType.textContent = normalizeMime(meta.contentType) || "BINARY FILE";
      fallbackFilename.textContent = meta.filename || meta.title;
      fallbackMeta.textContent = `${formatFileSize(bytes.byteLength)} · This file type cannot be previewed directly in the reader.`;
      if (meta.url) {
        fallbackUrl.textContent = meta.url;
        fallbackUrl.hidden = false;
        btnFallbackOpen.href = meta.url;
        btnFallbackOpen.hidden = false;
      } else {
        fallbackUrl.hidden = true;
        btnFallbackOpen.hidden = true;
      }
      setStage("fallback");
    } catch (err) {
      showError(
        "Zinc could not open this attachment.",
        err instanceof Error ? err.message : String(err),
      );
    }
  }

  // Wire controls
  for (const btn of themeButtons) {
    btn.addEventListener("click", () => {
      const next = btn.dataset.themeBtn as ReaderTheme | undefined;
      if (next === "light" || next === "sepia" || next === "dark") {
        applyTheme(next);
      }
    });
  }

  btnFontDec.addEventListener("click", () => applyFontPercent(prefs.fontPercent - FONT_STEP));
  btnFontInc.addEventListener("click", () => applyFontPercent(prefs.fontPercent + FONT_STEP));
  btnToc.addEventListener("click", () => setTocOpen(tocSidebar.hidden));
  btnTocClose.addEventListener("click", () => setTocOpen(false));
  btnPrev.addEventListener("click", () => {
    if (currentBook && currentChapterIndex > 0) {
      void openEpubChapter(currentChapterIndex - 1);
    }
  });
  btnNext.addEventListener("click", () => {
    if (currentBook && currentChapterIndex < currentBook.spine.length - 1) {
      void openEpubChapter(currentChapterIndex + 1);
    }
  });

  btnFind.addEventListener("click", () => {
    if (findBar.hidden) openFindBar();
    else closeFindBar();
  });
  btnFindClose.addEventListener("click", closeFindBar);
  btnFindNext.addEventListener("click", () => {
    const res = findCtrl.step(1);
    updateFindCounter(res.total, res.active);
  });
  btnFindPrev.addEventListener("click", () => {
    const res = findCtrl.step(-1);
    updateFindCounter(res.total, res.active);
  });
  findInput.addEventListener("input", () => {
    const res = findCtrl.search(docFrame.contentDocument, findInput.value);
    updateFindCounter(res.total, res.active);
  });
  findInput.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") {
      ev.preventDefault();
      const res = findCtrl.step(ev.shiftKey ? -1 : 1);
      updateFindCounter(res.total, res.active);
    } else if (ev.key === "Escape") {
      ev.preventDefault();
      closeFindBar();
    }
  });

  btnDownload.addEventListener("click", triggerDownload);
  btnFallbackDownload.addEventListener("click", triggerDownload);
  btnRetry.addEventListener("click", () => void loadCurrentAttachment());

  window.addEventListener("keydown", handleGlobalKeydown);
  window.addEventListener("pagehide", () => {
    revokeChapterBlobs();
    revokePdfBlob();
  });

  applyTheme(prefs.theme);
  applyFontPercent(prefs.fontPercent);
  void loadCurrentAttachment();
}

if (typeof document !== "undefined") {
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", () => initReader(), { once: true });
  } else {
    initReader();
  }
}

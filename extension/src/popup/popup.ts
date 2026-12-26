// SPDX-License-Identifier: Apache-2.0
/**
 * Zinc MV3 Action Popup controller and pure UI helper utilities.
 *
 * Pure helpers are exported so `extension/test/popup.test.ts` can unit-test
 * collection indentation, tag parsing, identifier normalization, relative
 * timestamps, and status badge mapping without requiring a browser DOM.
 */

export type ConnectionModeState = "desktop" | "native" | "browser" | "offline";

export type SettingsMode = "auto" | "desktop" | "native" | "browser";

export interface CollectionItem {
  key: string;
  name: string;
  parentKey?: string | null;
}

export interface RecentSaveItem {
  key: string;
  title: string;
  itemType?: string;
  url?: string;
  identifier?: string;
  savedAt: string | number;
  mode: string;
  duplicate?: boolean;
}

export interface ExistingPdfAttachmentInfo {
  key: string;
  title: string;
  contentType: string;
  hasFile: boolean;
}

export interface ExistingItemInfo {
  key: string;
  title: string;
  itemType: string;
  collections: string[];
  pdfAttachment?: ExistingPdfAttachmentInfo;
}

export interface ActiveTabInfo {
  id?: number;
  url?: string;
  title?: string;
  isPdf?: boolean;
  detectedItemType?: string;
  detectedLabel?: string;
  hasPdf?: boolean;
  existingItem?: ExistingItemInfo;
}

export interface ExtensionSettings {
  mode: SettingsMode;
  desktopPort: number;
  nativeHostName: string;
  defaultCollectionKey: string;
  autoAttachPdf: boolean;
  showPageToast: boolean;
  autoDownloadTranslators: boolean;
  apiToken?: string;
}

export type GetStateResponse =
  | {
      ok: true;
      mode: ConnectionModeState;
      desktopVersion?: string;
      collections: CollectionItem[];
      recentSaves: RecentSaveItem[];
      activeTab?: ActiveTabInfo;
      settings?: ExtensionSettings;
      error?: string;
    }
  | {
      ok: false;
      error: string;
    };

export type SaveTabResponse =
  | {
      ok: true;
      key: string;
      title: string;
      duplicate?: boolean;
      mode: string;
    itemType?: string;
      pdfAttached?: boolean;
    pdfAttachmentKey?: string;
      pdfError?: string;
    }
  | {
      ok: false;
      error: string;
    };

export type SaveIdentifierResponse =
  | {
      ok: true;
      key: string;
      title: string;
      mode: string;
    }
  | {
      ok: false;
      error: string;
    };

export interface SearchResultItem {
  id: string;
  title: string;
  authors?: string;
  venue?: string;
  year?: string;
  url?: string;
  identifier?: string;
  pdfUrl?: string;
  itemType?: string;
}

export type GetSearchResultsResponse =
  | { ok: true; items: SearchResultItem[] }
  | { ok: false; error: string };

export type BatchSaveResponse =
  | {
    ok: true;
    saved: number;
    duplicates: number;
    failed: number;
    pdfsAttached: number;
    results: Array<{
      id: string;
      title: string;
      ok: boolean;
      duplicate?: boolean;
      pdfAttached?: boolean;
      key?: string;
      error?: string;
    }>;
  }
  | { ok: false; error: string };

export interface GetSettingsResponse {
  ok: true;
  settings: ExtensionSettings;
}

export interface FlattenedCollectionOption {
  key: string;
  name: string;
  depth: number;
  label: string;
}

export interface StatusBadgeInfo {
  label: string;
  tone: ConnectionModeState;
  className: string;
  title: string;
}

export type IdentifierKind = "doi" | "pmid" | "pmcid" | "arxiv" | "isbn" | "unknown";

export interface NormalizedIdentifier {
  valid: boolean;
  normalized: string;
  kind?: IdentifierKind;
  error?: string;
}

/**
 * Flatten a potentially nested collection list into sorted, hierarchically
 * indented `<option>` entries. Dangling parents are treated as top-level
 * roots and cycles are broken safely.
 */
export function buildCollectionOptions(
  collections: readonly CollectionItem[],
): FlattenedCollectionOption[] {
  const byKey = new Map<string, CollectionItem>();
  for (const col of collections) {
    if (col && typeof col.key === "string" && col.key.length > 0) {
      byKey.set(col.key, col);
    }
  }

  const childrenMap = new Map<string, CollectionItem[]>();
  const roots: CollectionItem[] = [];

  for (const col of byKey.values()) {
    const parentKey = col.parentKey?.trim();
    if (parentKey && parentKey !== col.key && byKey.has(parentKey)) {
      const list = childrenMap.get(parentKey) ?? [];
      list.push(col);
      childrenMap.set(parentKey, list);
    } else {
      roots.push(col);
    }
  }

  const sortByName = (a: CollectionItem, b: CollectionItem): number =>
    a.name.localeCompare(b.name, undefined, { sensitivity: "base" });

  roots.sort(sortByName);
  for (const list of childrenMap.values()) {
    list.sort(sortByName);
  }

  const result: FlattenedCollectionOption[] = [];
  const visited = new Set<string>();

  const visit = (col: CollectionItem, depth: number): void => {
    if (visited.has(col.key)) {
      return;
    }
    visited.add(col.key);
    const indent = depth === 0 ? "" : `${"\u00A0\u00A0".repeat(depth)}└ `;
    result.push({
      key: col.key,
      name: col.name,
      depth,
      label: `${indent}${col.name}`,
    });
    const children = childrenMap.get(col.key);
    if (children) {
      for (const child of children) {
        visit(child, depth + 1);
      }
    }
  };

  for (const root of roots) {
    visit(root, 0);
  }

  // Handle pure cycles (collections that all point to each other with no root).
  if (visited.size < byKey.size) {
    const remaining = [...byKey.values()]
      .filter((col) => !visited.has(col.key))
      .sort(sortByName);
    for (const col of remaining) {
      visit(col, 0);
    }
  }

  return result;
}

/**
 * Parse comma-separated tag input into clean, deduplicated (case-insensitive) tags.
 */
export function parseTags(input: string): string[] {
  if (!input) {
    return [];
  }
  const seen = new Set<string>();
  const tags: string[] = [];

  for (const rawPart of input.split(",")) {
    const cleaned = rawPart.replace(/\s+/g, " ").trim();
    if (!cleaned) {
      continue;
    }
    const lower = cleaned.toLowerCase();
    if (seen.has(lower)) {
      continue;
    }
    seen.add(lower);
    tags.push(cleaned);
  }

  return tags;
}

/**
 * Clean and classify a user-entered identifier (DOI, PMID, PMCID, arXiv, ISBN).
 */
export function normalizeIdentifier(raw: string): NormalizedIdentifier {
  const trimmed = raw.trim();
  if (!trimmed) {
    return {
      valid: false,
      normalized: "",
      error: "Enter a DOI, PMID, arXiv ID, or ISBN.",
    };
  }

  // DOI URL or prefix: https://doi.org/10.1000/xyz, http://dx.doi.org/..., doi:10...
  const doiUrlMatch = trimmed.match(/^https?:\/\/(?:dx\.)?doi\.org\/(.+)$/i);
  if (doiUrlMatch) {
    const candidate = doiUrlMatch[1].trim().replace(/[.,;]+$/, "");
    if (/^10\.\d{4,9}\/\S+$/.test(candidate)) {
      return { valid: true, normalized: candidate, kind: "doi" };
    }
  }

  const doiPrefixStripped = trimmed.replace(/^doi\s*:\s*/i, "").trim().replace(/[.,;]+$/, "");
  if (/^10\.\d{4,9}\/\S+$/.test(doiPrefixStripped)) {
    return { valid: true, normalized: doiPrefixStripped, kind: "doi" };
  }

  // arXiv URL or prefix
  const arxivUrlMatch = trimmed.match(
    /^https?:\/\/(?:www\.)?arxiv\.org\/(?:abs|pdf)\/([^\s?#]+?)(?:\.pdf)?$/i,
  );
  if (arxivUrlMatch) {
    return { valid: true, normalized: arxivUrlMatch[1].trim(), kind: "arxiv" };
  }

  const arxivPrefixMatch = trimmed.match(/^arxiv\s*:\s*(\S+)$/i);
  if (arxivPrefixMatch) {
    return { valid: true, normalized: arxivPrefixMatch[1].trim(), kind: "arxiv" };
  }

  if (
    /^\d{4}\.\d{4,5}(?:v\d+)?$/i.test(trimmed) ||
    /^[a-z-]+(?:\.[a-z-]+)?\/\d{7}(?:v\d+)?$/i.test(trimmed)
  ) {
    return { valid: true, normalized: trimmed, kind: "arxiv" };
  }

  // PubMed URL or PMID
  const pubmedUrlMatch = trimmed.match(
    /^https?:\/\/(?:www\.)?pubmed\.ncbi\.nlm\.nih\.gov\/(\d+)\/?/i,
  );
  if (pubmedUrlMatch) {
    return { valid: true, normalized: pubmedUrlMatch[1], kind: "pmid" };
  }

  const pmidPrefixMatch = trimmed.match(/^pmid\s*:\s*(\d+)$/i);
  if (pmidPrefixMatch) {
    return { valid: true, normalized: pmidPrefixMatch[1], kind: "pmid" };
  }

  // PMCID
  const pmcidMatch = trimmed.match(/^(?:pmcid\s*:\s*)?(PMC\d+)$/i);
  if (pmcidMatch) {
    return { valid: true, normalized: pmcidMatch[1].toUpperCase(), kind: "pmcid" };
  }

  // ISBN (explicit prefix or 10/13 digit format with hyphens/spaces)
  const isbnExplicit = /^isbn(?:-1[03])?\s*:\s*/i.test(trimmed);
  const isbnBody = trimmed.replace(/^isbn(?:-1[03])?\s*:\s*/i, "").replace(/[-\s]/g, "");
  if (
    /^(?:97[89]\d{10}|\d{9}[\dXx])$/.test(isbnBody) &&
    (isbnExplicit || isbnBody.length === 13 || /[-\sXx]/.test(trimmed))
  ) {
    return { valid: true, normalized: isbnBody.toUpperCase(), kind: "isbn" };
  }

  // Bare digits: 6-9 digits is commonly a PMID, 10 digits could be ISBN-10
  if (/^\d{1,9}$/.test(trimmed)) {
    return { valid: true, normalized: trimmed, kind: "pmid" };
  }

  if (/^\d{10}$/.test(trimmed)) {
    return { valid: true, normalized: trimmed, kind: "isbn" };
  }

  // Pass through any non-empty identifier so the backend resolver can decide.
  return { valid: true, normalized: trimmed, kind: "unknown" };
}

/**
 * Format an ISO timestamp or Unix millisecond epoch into a concise relative
 * string ("Just now", "5m ago", etc.).
 */
export function formatRelativeTime(
  timestamp: string | number,
  now: Date | number = Date.now(),
): string {
  const parsedMs = typeof timestamp === "number" ? timestamp : Date.parse(timestamp);
  if (!Number.isFinite(parsedMs)) {
    return "";
  }

  const nowMs = typeof now === "number" ? now : now.getTime();
  const diffSec = Math.floor((nowMs - parsedMs) / 1000);

  if (diffSec < 45) {
    return "Just now";
  }
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) {
    return `${diffMin}m ago`;
  }
  const diffHours = Math.floor(diffMin / 60);
  if (diffHours < 24) {
    return `${diffHours}h ago`;
  }
  const diffDays = Math.floor(diffHours / 24);
  if (diffDays === 1) {
    return "Yesterday";
  }
  if (diffDays < 7) {
    return `${diffDays}d ago`;
  }
  if (diffDays < 30) {
    return `${Math.floor(diffDays / 7)}w ago`;
  }

  const date = new Date(parsedMs);
  const nowDate = new Date(nowMs);
  const months = [
    "Jan",
    "Feb",
    "Mar",
    "Apr",
    "May",
    "Jun",
    "Jul",
    "Aug",
    "Sep",
    "Oct",
    "Nov",
    "Dec",
  ];
  const monthName = months[date.getUTCMonth()] ?? "";
  const day = date.getUTCDate();
  if (date.getUTCFullYear() === nowDate.getUTCFullYear()) {
    return `${monthName} ${day}`;
  }
  return `${monthName} ${day}, ${date.getUTCFullYear()}`;
}

/**
 * Map a connection mode to badge copy, tone, CSS class, and tooltip title.
 */
export function getStatusBadgeInfo(
  mode: ConnectionModeState | string,
  desktopVersion?: string,
): StatusBadgeInfo {
  switch (mode) {
    case "desktop": {
      const versionSuffix = desktopVersion ? ` v${desktopVersion.replace(/^v/i, "")}` : "";
      return {
        label: "Desktop",
        tone: "desktop",
        className: "status-badge status-desktop",
        title: `Connected to Zinc Desktop${versionSuffix}`,
      };
    }
    case "native":
      return {
        label: "Native Host",
        tone: "native",
        className: "status-badge status-native",
        title: "Connected via Zinc Native Host",
      };
    case "browser":
      return {
        label: "Browser Library",
        tone: "browser",
        className: "status-badge status-browser",
        title: "Saving locally to Browser Library",
      };
    default:
      return {
        label: "Offline",
        tone: "offline",
        className: "status-badge status-offline",
        title: "Not connected to Zinc",
      };
  }
}

const ITEM_TYPE_LABELS: Record<string, string> = {
  journalArticle: "Article",
  conferencePaper: "Conference",
  bookSection: "Chapter",
  book: "Book",
  preprint: "Preprint",
  webpage: "Web Page",
  blogPost: "Blog Post",
  newspaperArticle: "News",
  magazineArticle: "Magazine",
  thesis: "Thesis",
  report: "Report",
  patent: "Patent",
  dataset: "Dataset",
  computerProgram: "Software",
  document: "Document",
  attachment: "PDF",
  pdf: "PDF",
  manuscript: "Manuscript",
  presentation: "Slides",
  videoRecording: "Video",
};

/**
 * Turn an internal item type identifier into a compact human-readable pill label.
 */
export function formatItemType(itemType?: string, identifier?: string): string {
  const trimmed = (itemType ?? "").trim();
  if (!trimmed) {
    return identifier ? "Identifier" : "Reference";
  }
  if (ITEM_TYPE_LABELS[trimmed]) {
    return ITEM_TYPE_LABELS[trimmed];
  }
  const spaced = trimmed
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/[_-]+/g, " ")
    .trim();
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

/**
 * Extract a compact display host from a tab URL.
 */
export function extractHost(url?: string): string {
  if (!url) {
    return "";
  }
  try {
    const parsed = new URL(url);
    if (parsed.protocol === "file:") {
      return "Local file";
    }
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      return parsed.hostname.replace(/^www\./i, "");
    }
    return parsed.protocol.replace(/:$/, "");
  } catch {
    return "";
  }
}

/**
 * Check whether a URL can be saved by the extension.
 */
export function isSavableUrl(url?: string): boolean {
  if (!url) {
    return false;
  }
  try {
    const parsed = new URL(url);
    return parsed.protocol === "http:" || parsed.protocol === "https:" || parsed.protocol === "file:";
  } catch {
    return false;
  }
}

/** Secondary line of a picker row: `authors · venue · year`, skipping missing parts. */
export function formatCandidateSubtitle(item: SearchResultItem): string {
  return [item.authors, item.venue, item.year]
    .map((part) => part?.trim() ?? "")
    .filter((part) => part.length > 0)
    .join(" · ");
}

/** Label of the main save button while the multi-item picker is active. */
export function formatMultiSaveLabel(selected: number): string {
  return selected > 0 ? `Save ${selected} selected to Zinc` : "Save selected to Zinc";
}

function pluralize(count: number, singular: string, plural = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : plural}`;
}

/** Feedback line for a finished batch save: what was saved, what already existed, what failed. */
export function formatBatchSummary(res: Extract<BatchSaveResponse, { ok: true }>): {
  tone: "success" | "duplicate" | "warning" | "error";
  message: string;
} {
  const parts: string[] = [];
  if (res.saved > 0) {
    const pdfs = res.pdfsAttached > 0 ? ` (${pluralize(res.pdfsAttached, "PDF")} attached)` : "";
    parts.push(`Saved ${pluralize(res.saved, "item")}${pdfs}`);
  }
  if (res.duplicates > 0) {
    parts.push(`${res.duplicates} already in library`);
  }
  if (res.failed > 0) {
    const firstError = res.results.find((r) => !r.ok && r.error)?.error;
    const detail = res.saved + res.duplicates === 0 && firstError ? `: ${firstError}` : "";
    parts.push(`${res.failed} failed${detail}`);
  }
  if (parts.length === 0) {
    return { tone: "error", message: "Nothing was saved." };
  }
  const tone =
    res.failed === 0
      ? res.saved > 0
        ? "success"
        : "duplicate"
      : res.saved + res.duplicates > 0
        ? "warning"
        : "error";
  return { tone, message: parts.join(" · ") };
}

interface ManifestVersion {
  version?: unknown;
  version_name?: unknown;
}

/** The version in the extension's folder when it is not the one that runs, else `null`. */
export function getAvailableUpdateVersion(
  running: ManifestVersion | null | undefined,
  onDisk: ManifestVersion | null | undefined,
): string | null {
  if (!running || typeof onDisk?.version !== "string" || !onDisk.version) return null;
  const same =
    running.version === onDisk.version && running.version_name === onDisk.version_name;
  return same ? null : onDisk.version;
}

/* -------------------------------------------------------------------------- */
/* Browser Runtime Bridge & DOM Controller                                    */
/* -------------------------------------------------------------------------- */

interface BrowserRuntimeLike {
  sendMessage: (message: unknown) => Promise<unknown>;
  openOptionsPage?: () => Promise<void> | void;
  getURL?: (path: string) => string;
  getManifest?: () => ManifestVersion;
  reload?: () => void;
}

interface BrowserTabsLike {
  query: (queryInfo: { active: boolean; currentWindow: boolean }) => Promise<Array<{ id?: number }>>;
  create: (createProperties: { url: string }) => Promise<unknown>;
}

interface ExtensionGlobal {
  chrome?: {
    runtime?: {
      sendMessage?: (msg: unknown, cb?: (res: unknown) => void) => Promise<unknown> | void;
      openOptionsPage?: () => Promise<void> | void;
      getURL?: (path: string) => string;
      getManifest?: () => ManifestVersion;
      reload?: () => void;
      lastError?: { message?: string };
    };
    tabs?: {
      query?: (
        info: { active: boolean; currentWindow: boolean },
        cb?: (tabs: Array<{ id?: number }>) => void,
      ) => Promise<Array<{ id?: number }>> | void;
      create?: (props: { url: string }) => Promise<unknown> | void;
    };
  };
  browser?: {
    runtime?: BrowserRuntimeLike;
    tabs?: BrowserTabsLike;
  };
}

function extensionRuntime() {
  const g = globalThis as unknown as ExtensionGlobal;
  return g.browser?.runtime ?? g.chrome?.runtime;
}

/**
 * Zinc replaces the files of an unpacked extension; the browser runs the old version until a reload.
 * Asked here and not in the background worker, which may be the old version.
 */
async function checkForDiskUpdate(): Promise<string | null> {
  try {
    const runtime = extensionRuntime();
    if (!runtime?.getManifest || !runtime.getURL || !runtime.reload) return null;
    const res = await fetch(runtime.getURL("manifest.json"), { cache: "no-store" });
    return getAvailableUpdateVersion(
      runtime.getManifest(),
      (await res.json()) as ManifestVersion | null,
    );
  } catch {
    return null; // The notice is a convenience: the popup works without it.
  }
}

function sendRuntimeMessage<T>(message: Record<string, unknown>): Promise<T> {
  const g = globalThis as unknown as ExtensionGlobal;
  if (g.browser?.runtime?.sendMessage) {
    return g.browser.runtime.sendMessage(message) as Promise<T>;
  }
  if (g.chrome?.runtime?.sendMessage) {
    return new Promise<T>((resolve, reject) => {
      try {
        const maybePromise = g.chrome!.runtime!.sendMessage!(message, (response: unknown) => {
          const err = g.chrome?.runtime?.lastError;
          if (err) {
            reject(new Error(err.message || "Extension runtime error"));
            return;
          }
          resolve(response as T);
        });
        if (maybePromise && typeof (maybePromise as Promise<T>).then === "function") {
          (maybePromise as Promise<T>).then(resolve, reject);
        }
      } catch (err) {
        reject(err);
      }
    });
  }
  return Promise.reject(new Error("Extension runtime unavailable"));
}

async function queryActiveTabId(): Promise<number | undefined> {
  const g = globalThis as unknown as ExtensionGlobal;
  try {
    if (g.browser?.tabs?.query) {
      const tabs = await g.browser.tabs.query({ active: true, currentWindow: true });
      return tabs[0]?.id;
    }
    if (g.chrome?.tabs?.query) {
      const tabs = await new Promise<Array<{ id?: number }>>((resolve) => {
        const maybePromise = g.chrome!.tabs!.query!(
          { active: true, currentWindow: true },
          (res) => resolve(res ?? []),
        );
        if (maybePromise && typeof (maybePromise as Promise<Array<{ id?: number }>>).then === "function") {
          (maybePromise as Promise<Array<{ id?: number }>>).then(resolve, () => resolve([]));
        }
      });
      return tabs[0]?.id;
    }
  } catch {
    return undefined;
  }
  return undefined;
}

function openOptionsPage(): void {
  const g = globalThis as unknown as ExtensionGlobal;
  if (g.browser?.runtime?.openOptionsPage) {
    void g.browser.runtime.openOptionsPage();
    return;
  }
  if (g.chrome?.runtime?.openOptionsPage) {
    void g.chrome.runtime.openOptionsPage();
    return;
  }
  const url = g.chrome?.runtime?.getURL?.("options/options.html");
  if (url && g.chrome?.tabs?.create) {
    void g.chrome.tabs.create({ url });
  }
}

function setFeedback(
  el: HTMLElement,
  tone: "success" | "duplicate" | "warning" | "error" | null,
  message: string,
): void {
  if (!tone || !message) {
    el.textContent = "";
    el.className = "feedback hidden";
    return;
  }
  el.textContent = message;
  el.className = `feedback feedback-${tone}`;
}

export async function initPopup(): Promise<void> {
  const statusBadge = document.getElementById("status-badge");
  const statusLabel = document.getElementById("status-label");
  const openLibraryBtn = document.getElementById("open-library-btn") as HTMLButtonElement | null;
  const openOptionsBtn = document.getElementById("open-options-btn") as HTMLButtonElement | null;

  const updateNotice = document.getElementById("update-notice");
  const updateNoticeText = document.getElementById("update-notice-text");
  const updateReloadBtn = document.getElementById("update-reload-btn") as HTMLButtonElement | null;

  const pageTitleEl = document.getElementById("page-title");
  const pageHostEl = document.getElementById("page-host");
  const pdfPillEl = document.getElementById("pdf-pill");

  const savePageForm = document.getElementById("save-page-form") as HTMLFormElement | null;
  const collectionSelect = document.getElementById("collection-select") as HTMLSelectElement | null;
  const tagsInput = document.getElementById("tags-input") as HTMLInputElement | null;
  const includePdfCheckbox = document.getElementById("include-pdf-checkbox") as HTMLInputElement | null;
  const saveBtn = document.getElementById("save-btn") as HTMLButtonElement | null;
  const saveBtnSpinner = document.getElementById("save-btn-spinner");
  const saveBtnIcon = document.getElementById("save-btn-icon");
  const saveBtnLabel = document.getElementById("save-btn-label");
  const saveFeedback = document.getElementById("save-feedback");

  const existingBanner = document.getElementById("existing-banner");
  const existingStatusText = document.getElementById("existing-status-text");
  const existingPdfBadge = document.getElementById("existing-pdf-badge");
  const openPdfBtn = document.getElementById("open-pdf-btn") as HTMLButtonElement | null;
  const attachPdfBtn = document.getElementById("attach-pdf-btn") as HTMLButtonElement | null;
  const revealItemBtn = document.getElementById("reveal-item-btn") as HTMLButtonElement | null;
  const openInWebBtn = document.getElementById("open-in-web-btn") as HTMLButtonElement | null;

  const identifierForm = document.getElementById("identifier-form") as HTMLFormElement | null;
  const identifierInput = document.getElementById("identifier-input") as HTMLInputElement | null;
  const identifierBtn = document.getElementById("identifier-btn") as HTMLButtonElement | null;
  const identifierSpinner = document.getElementById("identifier-spinner");
  const identifierBtnLabel = document.getElementById("identifier-btn-label");
  const identifierFeedback = document.getElementById("identifier-feedback");

  const multiPicker = document.getElementById("multi-picker");
  const multiHead = document.getElementById("multi-head");
  const multiList = document.getElementById("multi-list");
  const multiCount = document.getElementById("multi-selected-count");
  const multiToggleAllBtn = document.getElementById("multi-toggle-all-btn");
  const multiFallbackBtn = document.getElementById("multi-fallback-single-btn");

  const recentCountEl = document.getElementById("recent-count");
  const recentListEl = document.getElementById("recent-list");
  const recentEmptyEl = document.getElementById("recent-empty");

  if (
    !statusBadge ||
    !statusLabel ||
    !pageTitleEl ||
    !pageHostEl ||
    !pdfPillEl ||
    !savePageForm ||
    !collectionSelect ||
    !tagsInput ||
    !includePdfCheckbox ||
    !saveBtn ||
    !saveBtnSpinner ||
    !saveBtnIcon ||
    !saveBtnLabel ||
    !saveFeedback ||
    !identifierForm ||
    !identifierInput ||
    !identifierBtn ||
    !identifierSpinner ||
    !identifierBtnLabel ||
    !identifierFeedback ||
    !recentCountEl ||
    !recentListEl ||
    !recentEmptyEl
  ) {
    return;
  }

  let activeTabId: number | undefined;
  let currentMode: ConnectionModeState = "offline";
  let canSaveCurrentTab = true;
  let isSavingTab = false;
  let isSavingIdentifier = false;
  let currentExisting: ExistingItemInfo | undefined;
  let currentTabInfo: ActiveTabInfo | undefined;

  // Multi-item picker state (search result pages).
  let multiItems: SearchResultItem[] = [];
  const multiSelected = new Set<string>();
  const multiRows: Array<{ id: string; input: HTMLInputElement; row: HTMLElement }> = [];
  /** True while the picker drives saving; false on other pages and after the single-page fallback. */
  let multiMode = false;
  let multiRequested = false;
  let busyLabel = "Saving…";

  const refreshSaveControls = (): void => {
    saveBtnLabel.textContent = isSavingTab
      ? busyLabel
      : multiMode
        ? formatMultiSaveLabel(multiSelected.size)
        : currentExisting
          ? "Save another copy"
          : "Save to Zinc";
    saveBtn.disabled =
      isSavingTab || !canSaveCurrentTab || (multiMode && multiSelected.size === 0);
  };

  const renderExistingBanner = (existing?: ExistingItemInfo): void => {
    currentExisting = existing;
    const pdf = existing?.pdfAttachment;
    const canAttach = Boolean(
      existing && !pdf && (currentTabInfo?.isPdf || currentTabInfo?.hasPdf),
    );
    existingBanner?.classList.toggle("hidden", !existing);
    existingPdfBadge?.classList.toggle("hidden", !pdf);
    openPdfBtn?.classList.toggle("hidden", !pdf);
    attachPdfBtn?.classList.toggle("hidden", !canAttach);
    if (existingStatusText) {
      existingStatusText.textContent = "In your library";
      existingStatusText.title = existing?.title ?? "";
    }
    if (!isSavingTab) {
      refreshSaveControls();
    }
  };

  const syncMultiSelection = (): void => {
    const total = multiItems.length;
    if (multiCount) multiCount.textContent = `${multiSelected.size} selected`;
    if (multiToggleAllBtn) {
      multiToggleAllBtn.textContent =
        total > 0 && multiSelected.size === total ? "Deselect all" : "Select all";
    }
    for (const ref of multiRows) {
      const on = multiSelected.has(ref.id);
      ref.input.checked = on;
      ref.row.classList.toggle("is-selected", on);
    }
    refreshSaveControls();
  };

  const renderMultiPicker = (): void => {
    if (!multiPicker || !multiList) return;
    multiPicker.classList.toggle("hidden", multiItems.length === 0);
    multiHead?.classList.toggle("hidden", !multiMode);
    multiList.classList.toggle("hidden", !multiMode);
    if (multiFallbackBtn) {
      multiFallbackBtn.textContent = multiMode
        ? "Save this search page as a single webpage instead"
        : "Pick individual items instead";
    }
    syncMultiSelection();
  };

  const buildMultiRows = (): void => {
    if (!multiList) return;
    multiList.replaceChildren();
    multiRows.length = 0;
    for (const item of multiItems) {
      const li = document.createElement("li");
      const row = document.createElement("label");
      row.className = "multi-row";

      const input = document.createElement("input");
      input.type = "checkbox";
      input.checked = false;
      input.addEventListener("change", () => {
        if (input.checked) multiSelected.add(item.id);
        else multiSelected.delete(item.id);
        syncMultiSelection();
      });
      row.appendChild(input);

      const body = document.createElement("div");
      body.className = "multi-body";
      const title = document.createElement("span");
      title.className = "multi-item-title";
      title.textContent = item.title;
      title.title = item.title;
      body.appendChild(title);
      const subtitle = formatCandidateSubtitle(item);
      if (subtitle) {
        const sub = document.createElement("span");
        sub.className = "multi-item-sub";
        sub.textContent = subtitle;
        sub.title = subtitle;
        body.appendChild(sub);
      }
      row.appendChild(body);

      if (item.pdfUrl) {
        const pill = document.createElement("span");
        pill.className = "pill pill-pdf";
        pill.textContent = "PDF";
        row.appendChild(pill);
      }

      li.appendChild(row);
      multiList.appendChild(li);
      multiRows.push({ id: item.id, input, row });
    }
  };

  const loadMultiItems = async (tabId: number | undefined): Promise<void> => {
    try {
      const res = await sendRuntimeMessage<GetSearchResultsResponse>({
        type: "zinc:getSearchResults",
        ...(tabId !== undefined ? { tabId } : {}),
      });
      if (!res || !res.ok || !Array.isArray(res.items) || res.items.length === 0) return;
      multiItems = res.items;
      multiSelected.clear();
      multiMode = true;
      buildMultiRows();
      renderMultiPicker();
    } catch {
      // No readable result list: the page stays saveable as a single webpage.
    }
  };

  const renderStatus = (mode: ConnectionModeState, desktopVersion?: string): void => {
    currentMode = mode;
    const info = getStatusBadgeInfo(mode, desktopVersion);
    statusBadge.className = info.className;
    statusBadge.title = info.title;
    statusLabel.textContent = info.label;
  };

  const renderCollections = (
    collections: readonly CollectionItem[],
    selectedKey?: string,
  ): void => {
    const previousSelection = selectedKey ?? collectionSelect.value;
    const flattened = buildCollectionOptions(collections);
    collectionSelect.replaceChildren();

    const rootOption = document.createElement("option");
    rootOption.value = "";
    rootOption.textContent = "My Library";
    collectionSelect.appendChild(rootOption);

    let matched = false;
    for (const item of flattened) {
      const opt = document.createElement("option");
      opt.value = item.key;
      opt.textContent = item.label;
      if (item.key === previousSelection) {
        opt.selected = true;
        matched = true;
      }
      collectionSelect.appendChild(opt);
    }

    if (!matched) {
      collectionSelect.value = "";
    }
  };

  const renderRecentSaves = (items: readonly RecentSaveItem[]): void => {
    recentListEl.replaceChildren();
    if (!items || items.length === 0) {
      recentCountEl.classList.add("hidden");
      recentEmptyEl.classList.remove("hidden");
      return;
    }

    recentCountEl.textContent = String(items.length);
    recentCountEl.classList.remove("hidden");
    recentEmptyEl.classList.add("hidden");

    for (const item of items.slice(0, 8)) {
      const li = document.createElement("li");
      li.className = "recent-item";

      const titleText = item.title?.trim() || "Untitled item";
      if (item.url && isSavableUrl(item.url) && /^https?:/i.test(item.url)) {
        const link = document.createElement("a");
        link.className = "recent-title";
        link.href = item.url;
        link.target = "_blank";
        link.rel = "noopener noreferrer";
        link.textContent = titleText;
        link.title = titleText;
        li.appendChild(link);
      } else {
        const span = document.createElement("span");
        span.className = "recent-title";
        span.textContent = titleText;
        span.title = titleText;
        li.appendChild(span);
      }

      const meta = document.createElement("div");
      meta.className = "recent-meta";

      const typePill = document.createElement("span");
      typePill.className = "type-pill";
      typePill.textContent = formatItemType(item.itemType, item.identifier);
      meta.appendChild(typePill);

      const timeEl = document.createElement("span");
      timeEl.className = "recent-time";
      timeEl.textContent = formatRelativeTime(item.savedAt);
      meta.appendChild(timeEl);

      li.appendChild(meta);
      recentListEl.appendChild(li);
    }
  };

  const renderActiveTab = (tab?: ActiveTabInfo): void => {
    currentTabInfo = tab;
    renderExistingBanner(tab?.existingItem);
    if (!tab || !tab.url) {
      canSaveCurrentTab = false;
      pageTitleEl.textContent = "No active page";
      pageHostEl.textContent = "Open a webpage or PDF to save";
      pdfPillEl.classList.add("hidden");
      saveBtn.disabled = true;
      return;
    }

    const savable = isSavableUrl(tab.url);
    canSaveCurrentTab = savable;
    pageTitleEl.textContent = tab.title?.trim() || extractHost(tab.url) || "Untitled page";
    const host = extractHost(tab.url) || tab.url;
    pageHostEl.textContent =
      tab.detectedLabel && tab.detectedLabel !== "PDF Document"
        ? `${host} · ${tab.detectedLabel}`
        : host;

    if (tab.isPdf || tab.hasPdf) {
      pdfPillEl.classList.remove("hidden");
    } else {
      pdfPillEl.classList.add("hidden");
    }

    refreshSaveControls();
    if (!savable) {
      setFeedback(saveFeedback, "error", "Browser internal pages cannot be saved to Zinc.");
    } else if (tab.detectedItemType === "multiple" && !multiRequested) {
      multiRequested = true;
      void loadMultiItems(tab.id ?? activeTabId);
    }
  };

  const syncUpdateReloadButton = (): void => {
    if (updateReloadBtn) {
      updateReloadBtn.disabled = isSavingTab || isSavingIdentifier;
    }
  };

  const setSaveBusy = (busy: boolean): void => {
    isSavingTab = busy;
    saveBtnSpinner.classList.toggle("hidden", !busy);
    saveBtnIcon.classList.toggle("hidden", busy);
    refreshSaveControls();
    syncUpdateReloadButton();
  };

  const setIdentifierBusy = (busy: boolean): void => {
    isSavingIdentifier = busy;
    identifierBtn.disabled = busy;
    identifierInput.disabled = busy;
    identifierSpinner.classList.toggle("hidden", !busy);
    identifierBtnLabel.textContent = busy ? "Adding…" : "Add";
    syncUpdateReloadButton();
  };

  const refreshState = async (
    preferredCollectionKey?: string,
    fallbackExisting?: ExistingItemInfo,
  ): Promise<void> => {
    try {
      const state = await sendRuntimeMessage<GetStateResponse>({
        type: "zinc:getState",
        ...(activeTabId !== undefined ? { tabId: activeTabId } : {}),
      });
      if (state && state.ok) {
        renderStatus(state.mode, state.desktopVersion);
        const effectiveSelection =
          preferredCollectionKey ?? state.settings?.defaultCollectionKey ?? undefined;
        renderCollections(state.collections ?? [], effectiveSelection);
        renderRecentSaves(state.recentSaves ?? []);
        renderActiveTab(state.activeTab);
        if (fallbackExisting && !state.activeTab?.existingItem) {
          // The library lookup can lag a just-finished save; keep what the save reported.
          renderExistingBanner(fallbackExisting);
        }
        if (state.error) {
          setFeedback(saveFeedback, "error", state.error);
        }
      } else if (state && !state.ok) {
        renderStatus("offline");
        setFeedback(saveFeedback, "error", state.error || "Could not load Zinc state.");
      }
    } catch (err) {
      renderStatus("offline");
      const message = err instanceof Error ? err.message : "Could not reach Zinc background service.";
      setFeedback(saveFeedback, "error", message);
    }
  };

  const handleSaveBatch = async (): Promise<void> => {
    const items = multiItems.filter((item) => multiSelected.has(item.id));
    if (isSavingTab || !canSaveCurrentTab || items.length === 0) {
      return;
    }
    setFeedback(saveFeedback, null, "");
    busyLabel = `Saving ${pluralize(items.length, "item")}…`;
    setSaveBusy(true);

    const collectionKey = collectionSelect.value;
    const tags = parseTags(tagsInput.value);
    const includePdf = includePdfCheckbox.checked;

    try {
      const res = await sendRuntimeMessage<BatchSaveResponse>({
        type: "zinc:saveBatchItems",
        ...(activeTabId !== undefined ? { tabId: activeTabId } : {}),
        items,
        collectionKey,
        ...(tags.length > 0 ? { tags } : {}),
        includePdf,
        fromPopup: true,
      });
      if (res && res.ok) {
        const summary = formatBatchSummary(res);
        setFeedback(saveFeedback, summary.tone, summary.message);
        // Failed rows stay ticked so one click retries them.
        for (const result of res.results) {
          if (result.ok) multiSelected.delete(result.id);
        }
        syncMultiSelection();
        await refreshState(collectionSelect.value);
      } else {
        setFeedback(saveFeedback, "error", res?.error || "Failed to save the selected items.");
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to save the selected items.";
      setFeedback(saveFeedback, "error", message);
    } finally {
      busyLabel = "Saving…";
      setSaveBusy(false);
    }
  };

  const handleSaveCurrentTab = async (): Promise<void> => {
    if (multiMode) {
      await handleSaveBatch();
      return;
    }
    if (isSavingTab || !canSaveCurrentTab) {
      return;
    }
    setFeedback(saveFeedback, null, "");
    setSaveBusy(true);

    // An empty string is an explicit "My Library" choice and must override the configured default.
    const collectionKey = collectionSelect.value;
    const tags = parseTags(tagsInput.value);
    const includePdf = includePdfCheckbox.checked;

    try {
      const res = await sendRuntimeMessage<SaveTabResponse>({
        type: "zinc:saveCurrentTab",
        ...(activeTabId !== undefined ? { tabId: activeTabId } : {}),
        collectionKey,
        ...(tags.length > 0 ? { tags } : {}),
        includePdf,
        fromPopup: true,
      });

      if (res && res.ok) {
        const title = res.title?.trim() || "Item";
        if (res.duplicate) {
          setFeedback(saveFeedback, "duplicate", `Already in Library: ${title}`);
        } else {
          const target = getStatusBadgeInfo(res.mode || currentMode).label;
          const saved = `Saved to ${target}: ${title}`;
          if (res.pdfError) {
            setFeedback(saveFeedback, "warning", `${saved} (PDF not attached: ${res.pdfError})`);
          } else if (res.pdfAttached) {
            setFeedback(saveFeedback, "success", `${saved} (PDF attached)`);
          } else {
            setFeedback(saveFeedback, "success", saved);
          }
        }
        const savedExisting: ExistingItemInfo = {
          key: res.key,
          title,
          itemType: res.itemType ?? currentExisting?.itemType ?? "webpage",
          collections: currentExisting?.key === res.key ? currentExisting.collections : [],
          ...(res.pdfAttached && res.pdfAttachmentKey
            ? {
              pdfAttachment: {
                key: res.pdfAttachmentKey,
                title: "PDF",
                contentType: "application/pdf",
                hasFile: true,
              },
            }
            : currentExisting?.key === res.key && currentExisting.pdfAttachment
              ? { pdfAttachment: currentExisting.pdfAttachment }
              : {}),
        };
        renderExistingBanner(savedExisting);
        await refreshState(collectionSelect.value, savedExisting);
      } else {
        setFeedback(saveFeedback, "error", res?.error || "Failed to save current page.");
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to save current page.";
      setFeedback(saveFeedback, "error", message);
    } finally {
      setSaveBusy(false);
    }
  };

  const handleSaveIdentifier = async (): Promise<void> => {
    if (isSavingIdentifier) {
      return;
    }
    const parsed = normalizeIdentifier(identifierInput.value);
    if (!parsed.valid) {
      setFeedback(identifierFeedback, "error", parsed.error || "Enter a valid identifier.");
      identifierInput.focus();
      return;
    }

    setFeedback(identifierFeedback, null, "");
    setIdentifierBusy(true);

    // An empty string is an explicit "My Library" choice and must override the configured default.
    const collectionKey = collectionSelect.value;
    const tags = parseTags(tagsInput.value);

    try {
      const res = await sendRuntimeMessage<SaveIdentifierResponse>({
        type: "zinc:saveIdentifier",
        identifier: parsed.normalized,
        fromPopup: true,
        collectionKey,
        ...(tags.length > 0 ? { tags } : {}),
      });

      if (res && res.ok) {
        const title = res.title?.trim() || parsed.normalized;
        setFeedback(identifierFeedback, "success", `Added: ${title}`);
        identifierInput.value = "";
        await refreshState(collectionSelect.value);
      } else {
        setFeedback(identifierFeedback, "error", res?.error || "Could not resolve identifier.");
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : "Could not resolve identifier.";
      setFeedback(identifierFeedback, "error", message);
    } finally {
      setIdentifierBusy(false);
    }
  };

  savePageForm.addEventListener("submit", (event) => {
    event.preventDefault();
    void handleSaveCurrentTab();
  });

  multiToggleAllBtn?.addEventListener("click", () => {
    if (multiSelected.size === multiItems.length) {
      multiSelected.clear();
    } else {
      for (const item of multiItems) multiSelected.add(item.id);
    }
    syncMultiSelection();
  });

  multiFallbackBtn?.addEventListener("click", () => {
    multiMode = !multiMode;
    setFeedback(saveFeedback, null, "");
    renderMultiPicker();
  });

  identifierForm.addEventListener("submit", (event) => {
    event.preventDefault();
    void handleSaveIdentifier();
  });

  // Pressing Enter anywhere in the popup outside the identifier input or buttons saves the current tab.
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || event.shiftKey || event.ctrlKey || event.metaKey || event.altKey) {
      return;
    }
    const active = document.activeElement;
    if (
      active === identifierInput ||
      active === identifierBtn ||
      active === openLibraryBtn ||
      active === openOptionsBtn ||
      (active instanceof HTMLAnchorElement) ||
      (active instanceof HTMLButtonElement && active !== saveBtn)
    ) {
      return;
    }
    if (active && savePageForm.contains(active)) {
      // Native form submit will handle inputs inside savePageForm (except select/checkbox in some browsers).
      if (active instanceof HTMLInputElement && active.type === "text") {
        return;
      }
    }
    event.preventDefault();
    void handleSaveCurrentTab();
  });

  openLibraryBtn?.addEventListener("click", () => {
    void sendRuntimeMessage<{ ok: boolean }>({ type: "zinc:openLibrary" }).catch(() => {
      // Ignore transient errors when popup closes immediately after opening a tab.
    });
  });

  openOptionsBtn?.addEventListener("click", () => {
    openOptionsPage();
  });

  updateReloadBtn?.addEventListener("click", () => {
    extensionRuntime()?.reload?.();
  });

  // Check on disk for a newer unpacked extension without delaying popup load.
  void checkForDiskUpdate().then((nextVersion) => {
    if (!nextVersion || !updateNotice || !updateNoticeText) {
      return;
    }
    updateNoticeText.textContent = `Zinc Web ${nextVersion} is ready.`;
    syncUpdateReloadButton();
    updateNotice.classList.remove("hidden");
  });

  openPdfBtn?.addEventListener("click", () => {
    const existing = currentExisting;
    if (!existing?.pdfAttachment) return;
    void sendRuntimeMessage<{ ok: boolean; error?: string }>({
      type: "zinc:openPdf",
      itemKey: existing.key,
      attachmentKey: existing.pdfAttachment.key,
    }).then(
      (res) => {
        if (res && res.ok === false) {
          setFeedback(saveFeedback, "error", res.error || "Could not open the PDF.");
        }
      },
      (err) => {
        setFeedback(saveFeedback, "error", err instanceof Error ? err.message : "Could not open the PDF.");
      },
    );
  });

  revealItemBtn?.addEventListener("click", () => {
    const existing = currentExisting;
    if (!existing) return;
    void sendRuntimeMessage<{ ok: boolean; error?: string }>({
      type: "zinc:revealItem",
      itemKey: existing.key,
      ...(existing.pdfAttachment?.key ? { attachmentKey: existing.pdfAttachment.key } : {}),
    }).then(
      (res) => {
        if (res && res.ok === false) {
          setFeedback(saveFeedback, "error", res.error || "Could not open the item in Zinc.");
        }
      },
      (err) => {
        setFeedback(
          saveFeedback,
          "error",
          err instanceof Error ? err.message : "Could not open the item in Zinc.",
        );
      },
    );
  });

  openInWebBtn?.addEventListener("click", () => {
    const existing = currentExisting;
    if (!existing?.key) return;
    void sendRuntimeMessage<{ ok: boolean; error?: string }>({
      type: "zinc:openLibrary",
      itemKey: existing.key,
      ...(existing.pdfAttachment?.key ? { attachmentKey: existing.pdfAttachment.key } : {}),
    }).then(
      (res) => {
        if (!res?.ok) {
          setFeedback(saveFeedback, "error", res?.error || "Could not open the item in Zinc Web.");
        }
      },
      (err) => {
        setFeedback(
          saveFeedback,
          "error",
          err instanceof Error ? err.message : "Could not open the item in Zinc Web.",
        );
      },
    );
  });

  attachPdfBtn?.addEventListener("click", async () => {
    const existing = currentExisting;
    if (!existing || existing.pdfAttachment) return;
    attachPdfBtn.disabled = true;
    attachPdfBtn.textContent = "Attaching…";
    setFeedback(saveFeedback, null, "");
    try {
      const res = await sendRuntimeMessage<
        { ok: true; pdfAttachmentKey?: string; title?: string; itemType?: string }
        | { ok: false; error?: string }
      >({
        type: "zinc:attachPdfToExisting",
        ...(activeTabId !== undefined ? { tabId: activeTabId } : {}),
        itemKey: existing.key,
      });
      if (res && res.ok) {
        const updated: ExistingItemInfo = {
          ...existing,
          ...(res.title ? { title: res.title } : {}),
          ...(res.itemType ? { itemType: res.itemType } : {}),
          pdfAttachment: {
            key: res.pdfAttachmentKey ?? "",
            title: "PDF",
            contentType: "application/pdf",
            hasFile: true,
          },
        };
        renderExistingBanner(updated);
        setFeedback(
          saveFeedback,
          "success",
          res.title ? `PDF attached · Metadata retrieved: ${res.title}` : "PDF attached",
        );
      } else {
        setFeedback(
          saveFeedback,
          "error",
          (res && !res.ok && res.error) || "Could not attach the PDF.",
        );
      }
    } catch (err) {
      setFeedback(saveFeedback, "error", err instanceof Error ? err.message : "Could not attach the PDF.");
    } finally {
      attachPdfBtn.disabled = false;
      attachPdfBtn.textContent = "Attach PDF";
    }
  });

  // Bootstrap initial state & settings in parallel.
  activeTabId = await queryActiveTabId();

  let defaultCollectionKey = "";
  try {
    const settingsRes = await sendRuntimeMessage<GetSettingsResponse>({
      type: "zinc:getSettings",
    });
    if (settingsRes?.ok && settingsRes.settings) {
      defaultCollectionKey = settingsRes.settings.defaultCollectionKey ?? "";
      includePdfCheckbox.checked = settingsRes.settings.autoAttachPdf !== false;
    }
  } catch {
    // Non-fatal: continue loading popup state with defaults.
  }

  await refreshState(defaultCollectionKey);
}

if (typeof document !== "undefined" && document.getElementById("popup-root")) {
  void initPopup();
}

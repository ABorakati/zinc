// SPDX-License-Identifier: Apache-2.0
/**
 * Zinc MV3 Options Page controller and settings validation helpers.
 */

import {
  BUILTIN_CITE_STYLES,
  formatCitationPreviewLocal,
  normalizePreviewRefType,
} from "../gdocs_cite_core";
import {
  buildCollectionOptions,
  getStatusBadgeInfo,
  type CollectionItem,
  type ConnectionModeState,
  type GetStateResponse,
} from "../popup/popup";
import {
  formatByteSize,
  requestTranslatorHostPermission,
} from "../translators";
import {
  CITE_ENGINE_CHOICES,
  CITE_PREVIEW_REF_TYPES,
  DEFAULT_NATIVE_HOST_NAME,
  normalizeNativeHostName,
  type CiteDocumentData,
  type CiteEngineChoice,
  type CitePreviewRefType,
  type CiteRpcResponse,
  type CiteStyleSummary,
  type CiteStylesData,
  type ExtensionSettings,
  type GdocsThemeMode,
  type SettingsMode,
  type SettingsResponse,
  type TranslatorCatalogStatus,
  type TranslatorStatusResponse,
  type TransportMode,
} from "../types";

export { CITE_ENGINE_CHOICES, CITE_PREVIEW_REF_TYPES };
export type {
  CiteEngineChoice,
  CitePreviewRefType,
  ExtensionSettings,
  GdocsThemeMode,
  SettingsMode,
  TranslatorCatalogStatus,
};

export const DEFAULT_SETTINGS: ExtensionSettings = {
  mode: "auto",
  desktopPort: 23120,
  nativeHostName: DEFAULT_NATIVE_HOST_NAME,
  defaultCollectionKey: "",
  autoAttachPdf: true,
  showPageToast: true,
  autoDownloadTranslators: false,
  gdocsSidebarEnabled: true,
  gdocsTheme: "auto",
  citeEngine: "auto",
  citeStyle: "apa",
};

const VALID_MODES: ReadonlySet<SettingsMode> = new Set([
  "auto",
  "desktop",
  "native",
  "browser",
]);

const VALID_GDOCS_THEMES: ReadonlySet<GdocsThemeMode> = new Set([
  "auto",
  "light",
  "dark",
]);

const VALID_CITE_ENGINES: ReadonlySet<CiteEngineChoice> = new Set(CITE_ENGINE_CHOICES);

export type SettingsValidationResult =
  | { ok: true; settings: ExtensionSettings }
  | { ok: false; error: string };

/**
 * Merge partial settings with defaults and validate user-provided values.
 */
export function validateSettings(
  input: Partial<ExtensionSettings>,
): SettingsValidationResult {
  const mode = input.mode ?? DEFAULT_SETTINGS.mode;
  if (!VALID_MODES.has(mode)) {
    return { ok: false, error: `Invalid connection mode: ${String(mode)}` };
  }

  const rawPort = input.desktopPort ?? DEFAULT_SETTINGS.desktopPort;
  const desktopPort = typeof rawPort === "number" ? rawPort : Number(rawPort);
  if (!Number.isInteger(desktopPort) || desktopPort < 1024 || desktopPort > 65535) {
    return {
      ok: false,
      error: "Desktop port must be a whole number between 1024 and 65535.",
    };
  }

  const nativeHostName = normalizeNativeHostName(
    input.nativeHostName ?? DEFAULT_SETTINGS.nativeHostName,
  );
  if (!nativeHostName) {
    return {
      ok: false,
      error: "Native host name cannot be empty.",
    };
  }
  if (!/^[a-z0-9._-]+$/i.test(nativeHostName)) {
    return {
      ok: false,
      error: "Native host name may only contain letters, numbers, dots, hyphens, and underscores.",
    };
  }

  const defaultCollectionKey = (input.defaultCollectionKey ?? "").trim();
  const autoAttachPdf =
    typeof input.autoAttachPdf === "boolean"
      ? input.autoAttachPdf
      : DEFAULT_SETTINGS.autoAttachPdf;
  const showPageToast =
    typeof input.showPageToast === "boolean"
      ? input.showPageToast
      : DEFAULT_SETTINGS.showPageToast;
  const autoDownloadTranslators =
    typeof input.autoDownloadTranslators === "boolean"
      ? input.autoDownloadTranslators
      : DEFAULT_SETTINGS.autoDownloadTranslators;
  const gdocsSidebarEnabled =
    typeof input.gdocsSidebarEnabled === "boolean"
      ? input.gdocsSidebarEnabled
      : DEFAULT_SETTINGS.gdocsSidebarEnabled;
  const gdocsTheme = input.gdocsTheme ?? DEFAULT_SETTINGS.gdocsTheme;
  if (!VALID_GDOCS_THEMES.has(gdocsTheme)) {
    return { ok: false, error: `Invalid citation sidebar theme: ${String(gdocsTheme)}` };
  }
  const citeEngine = input.citeEngine ?? DEFAULT_SETTINGS.citeEngine;
  if (!VALID_CITE_ENGINES.has(citeEngine)) {
    return { ok: false, error: `Invalid citation engine: ${String(citeEngine)}` };
  }
  const rawCiteStyle =
    input.citeStyle === undefined ? DEFAULT_SETTINGS.citeStyle : input.citeStyle;
  const citeStyle = typeof rawCiteStyle === "string" ? rawCiteStyle.trim() : "";
  if (!citeStyle) {
    return { ok: false, error: "Default citation style cannot be empty." };
  }

  return {
    ok: true,
    settings: {
      mode,
      desktopPort,
      nativeHostName,
      defaultCollectionKey,
      autoAttachPdf,
      showPageToast,
      autoDownloadTranslators,
      gdocsSidebarEnabled,
      gdocsTheme,
      citeEngine,
      citeStyle,
    },
  };
}

export interface FormattedTranslatorStatus {
  summary: string;
  meta: string;
}

/**
 * Format translator catalog status into concise summary + metadata strings
 * for the Options card.
 */
export function formatTranslatorStatus(
  status?: TranslatorCatalogStatus | null,
): FormattedTranslatorStatus {
  if (!status || !status.installed) {
    return {
      summary: "Not installed",
      meta: "0 cached · 0 B",
    };
  }

  const total = status.availableCount || status.cachedCount || status.indexedCount;
  const summary =
    status.cachedCount > 0
      ? `Synced ${total} translators (${status.cachedCount} cached)`
      : `Synced ${total} translators`;

  const metaParts: string[] = [];
  if (status.commitSha) {
    metaParts.push(`commit ${status.commitSha.slice(0, 7)}`);
  }
  if (status.updatedAt) {
    const isoDate = new Date(status.updatedAt).toISOString().slice(0, 10);
    metaParts.push(isoDate);
  }
  metaParts.push(formatByteSize(status.cacheBytes));

  return {
    summary,
    meta: metaParts.join(" · "),
  };
}

// ---------------------------------------------------------------------------
// Safe Citation Preview HTML Sanitizer (Allowlist Only, Zero raw innerHTML)
// ---------------------------------------------------------------------------

export type AllowedCiteTag = "i" | "em" | "b" | "strong" | "sup" | "sub" | "span";

export type SanitizedCiteNode =
  | { type: "text"; text: string }
  | { type: "element"; tag: AllowedCiteTag; children: SanitizedCiteNode[] };

const ALLOWED_CITE_TAGS: ReadonlySet<string> = new Set<AllowedCiteTag>([
  "i",
  "em",
  "b",
  "strong",
  "sup",
  "sub",
  "span",
]);

const DROPPED_CITE_TAGS: ReadonlySet<string> = new Set([
  "script",
  "style",
  "iframe",
  "object",
  "embed",
  "template",
  "noscript",
]);

const NAMED_HTML_ENTITIES: Readonly<Record<string, string>> = {
  amp: "&",
  lt: "<",
  gt: ">",
  quot: '"',
  apos: "'",
  nbsp: "\u00a0",
  ndash: "\u2013",
  mdash: "\u2014",
  hellip: "\u2026",
  lsquo: "\u2018",
  rsquo: "\u2019",
  ldquo: "\u201c",
  rdquo: "\u201d",
};

function decodeHtmlEntitiesSafe(input: string): string {
  return input.replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (whole, body: string) => {
    if (body[0] === "#") {
      const code =
        body[1]?.toLowerCase() === "x"
          ? parseInt(body.slice(2), 16)
          : Number(body.slice(1));
      return Number.isFinite(code) && code >= 0 && code <= 0x10ffff
        ? String.fromCodePoint(code)
        : whole;
    }
    return NAMED_HTML_ENTITIES[body.toLowerCase()] ?? whole;
  });
}

/**
 * Parse formatted citation HTML into a sanitized tree that permits ONLY
 * `<i>`, `<em>`, `<b>`, `<strong>`, `<sup>`, `<sub>`, and `<span>` elements
 * with zero attributes. Drops `<script>` / `<style>` / `<iframe>` content completely.
 */
export function parseSanitizedCiteHtml(html: string): SanitizedCiteNode[] {
  const root: SanitizedCiteNode[] = [];
  if (typeof html !== "string" || !html) return root;

  const stack: Array<{ tag: AllowedCiteTag; children: SanitizedCiteNode[] }> = [];
  const droppedStack: string[] = [];
  const tokenRe =
    /<!--[\s\S]*?-->|<\/([a-zA-Z][\w:-]*)\s*>|<([a-zA-Z][\w:-]*)(?:\s+[^<>]*)?(\/?)>|([^<]+)/g;

  const currentChildren = (): SanitizedCiteNode[] =>
    stack.length > 0 ? stack[stack.length - 1]!.children : root;

  for (const m of html.matchAll(tokenRe)) {
    const closeTag = m[1]?.toLowerCase();
    const openTag = m[2]?.toLowerCase();
    const selfClosing = m[3] === "/";
    const textChunk = m[4];

    if (closeTag) {
      if (droppedStack.length > 0) {
        if (droppedStack[droppedStack.length - 1] === closeTag) {
          droppedStack.pop();
        }
        continue;
      }
      if (ALLOWED_CITE_TAGS.has(closeTag)) {
        for (let i = stack.length - 1; i >= 0; i--) {
          if (stack[i]!.tag === closeTag) {
            stack.length = i;
            break;
          }
        }
      }
      continue;
    }

    if (openTag) {
      if (droppedStack.length > 0) {
        if (!selfClosing && DROPPED_CITE_TAGS.has(openTag)) {
          droppedStack.push(openTag);
        }
        continue;
      }
      if (DROPPED_CITE_TAGS.has(openTag)) {
        if (!selfClosing) droppedStack.push(openTag);
        continue;
      }
      if (ALLOWED_CITE_TAGS.has(openTag)) {
        const node: { type: "element"; tag: AllowedCiteTag; children: SanitizedCiteNode[] } = {
          type: "element",
          tag: openTag as AllowedCiteTag,
          children: [],
        };
        currentChildren().push(node);
        if (!selfClosing) {
          stack.push(node);
        }
      }
      continue;
    }

    if (textChunk !== undefined && droppedStack.length === 0) {
      const decoded = decodeHtmlEntitiesSafe(textChunk);
      if (decoded.length > 0) {
        currentChildren().push({ type: "text", text: decoded });
      }
    }
  }

  return root;
}

/**
 * Split bibliography HTML (such as `<div class="csl-bib-body"><div class="csl-entry">...</div></div>`)
 * into individual bibliography entry HTML fragments.
 */
export function extractBibliographyEntries(bibHtml: string): string[] {
  if (typeof bibHtml !== "string" || !bibHtml.trim()) return [];

  const cslEntryRe = /<div\b[^>]*\bclass\s*=\s*(?:"[^"]*\bcsl-entry\b[^"]*"|'[^']*\bcsl-entry\b[^']*')[^>]*>([\s\S]*?)<\/div>/gi;
  const cslEntries: string[] = [];
  for (const m of bibHtml.matchAll(cslEntryRe)) {
    const inner = (m[1] ?? "").trim();
    if (inner) cslEntries.push(inner);
  }
  if (cslEntries.length > 0) return cslEntries;

  const blockRe = /<(?:p|li)\b[^>]*>([\s\S]*?)<\/(?:p|li)>/gi;
  const blockEntries: string[] = [];
  for (const m of bibHtml.matchAll(blockRe)) {
    const inner = (m[1] ?? "").trim();
    if (inner) blockEntries.push(inner);
  }
  if (blockEntries.length > 0) return blockEntries;

  return bibHtml
    .replace(/<br\s*\/?>/gi, "\n")
    .split(/\n+/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function appendSanitizedNodes(
  parent: HTMLElement,
  nodes: readonly SanitizedCiteNode[],
  textCollector?: string[],
): void {
  const hasCreateTextNode = typeof document.createTextNode === "function";
  for (const node of nodes) {
    if (node.type === "text") {
      textCollector?.push(node.text);
      if (hasCreateTextNode) {
        parent.appendChild(document.createTextNode(node.text));
      } else {
        const span = document.createElement("span");
        span.textContent = node.text;
        parent.appendChild(span);
      }
    } else {
      const el = document.createElement(node.tag);
      const childText: string[] = [];
      appendSanitizedNodes(el, node.children, childText);
      if (!hasCreateTextNode && childText.length > 0) {
        el.textContent = childText.join("");
      }
      textCollector?.push(...childText);
      parent.appendChild(el);
    }
  }
}

export function renderSanitizedCiteHtml(container: HTMLElement, html: string): void {
  container.replaceChildren();
  const nodes = parseSanitizedCiteHtml(html);
  const collected: string[] = [];
  appendSanitizedNodes(container, nodes, collected);
  if (typeof document.createTextNode !== "function") {
    container.textContent = collected.join("");
  }
}

export function formatPreviewBadgeInfo(
  mode?: TransportMode,
  engine?: string,
): { label: string; className: string } {
  if (mode === "desktop") {
    if (engine === "citeproc-rs") {
      return {
        label: "citeproc-rs · Live",
        className: "cite-preview-badge cite-preview-badge-live",
      };
    }
    if (engine === "citeproc-js") {
      return {
        label: "citeproc-js · Live",
        className: "cite-preview-badge cite-preview-badge-info",
      };
    }
    if (engine === "hayagriva") {
      return {
        label: "Hayagriva · Live",
        className: "cite-preview-badge cite-preview-badge-muted",
      };
    }
    if (engine && engine !== "zinc-local") {
      return {
        label: `${engine} · Live`,
        className: "cite-preview-badge cite-preview-badge-info",
      };
    }
  }
  return {
    label: "Built-in preview",
    className: "cite-preview-badge cite-preview-badge-muted",
  };
}

export function mergeCiteStyleCatalog(
  remoteStyles?: readonly CiteStyleSummary[] | null,
): CiteStyleSummary[] {
  const byId = new Map<string, CiteStyleSummary>();
  for (const preset of BUILTIN_CITE_STYLES) {
    byId.set(preset.id.toLowerCase(), { ...preset });
  }
  const extras: CiteStyleSummary[] = [];
  if (Array.isArray(remoteStyles)) {
    for (const st of remoteStyles) {
      const id = typeof st?.id === "string" ? st.id.trim() : "";
      if (!id) continue;
      const key = id.toLowerCase();
      const title = typeof st.title === "string" && st.title.trim() ? st.title.trim() : id;
      const existing = byId.get(key);
      if (existing) {
        byId.set(key, { ...existing, ...st, id: existing.id, title });
      } else {
        const normalized: CiteStyleSummary = { ...st, id, title };
        byId.set(key, normalized);
        extras.push(normalized);
      }
    }
  }
  extras.sort((a, b) => a.title.localeCompare(b.title));
  const orderedPresets = BUILTIN_CITE_STYLES.map((p) => byId.get(p.id.toLowerCase())!);
  return [...orderedPresets, ...extras];
}

interface ExtensionGlobal {
  chrome?: {
    runtime?: {
      sendMessage?: (msg: unknown, cb?: (res: unknown) => void) => Promise<unknown> | void;
      lastError?: { message?: string };
    };
  };
  browser?: {
    runtime?: {
      sendMessage?: (msg: unknown) => Promise<unknown>;
    };
  };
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

function setOptionsFeedback(
  el: HTMLElement,
  tone: "success" | "error" | null,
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

export async function initOptions(): Promise<void> {
  const form = document.getElementById("options-form") as HTMLFormElement | null;
  const statusBadge = document.getElementById("status-badge");
  const statusLabel = document.getElementById("status-label");
  const checkConnectionBtn = document.getElementById("check-connection-btn") as HTMLButtonElement | null;
  const openLibraryBtn = document.getElementById("open-library-btn") as HTMLButtonElement | null;

  const desktopPortInput = document.getElementById("desktop-port-input") as HTMLInputElement | null;
  const nativeHostInput = document.getElementById("native-host-input") as HTMLInputElement | null;
  const defaultCollectionSelect = document.getElementById(
    "default-collection-select",
  ) as HTMLSelectElement | null;
  const autoAttachPdfToggle = document.getElementById(
    "auto-attach-pdf-toggle",
  ) as HTMLInputElement | null;
  const showPageToastToggle = document.getElementById(
    "show-page-toast-toggle",
  ) as HTMLInputElement | null;
  const autoDownloadTranslatorsToggle = document.getElementById(
    "auto-download-translators-toggle",
  ) as HTMLInputElement | null;
  const gdocsSidebarEnabledToggle = document.getElementById(
    "gdocs-sidebar-enabled-toggle",
  ) as HTMLInputElement | null;
  const gdocsThemeSelect = document.getElementById(
    "gdocs-theme-select",
  ) as HTMLSelectElement | null;
  const citeEngineFieldset = document.getElementById("cite-engine-select");
  const citeStyleSelect = document.getElementById(
    "cite-style-select",
  ) as HTMLSelectElement | null;
  const citeStyleFilter = document.getElementById(
    "cite-style-filter",
  ) as HTMLInputElement | null;
  const citeStylePreview = document.getElementById("cite-style-preview");
  const citePreviewBadge = document.getElementById("cite-preview-badge");
  const citePreviewTypes = document.getElementById("cite-preview-types");
  const citePreviewIntext = document.getElementById("cite-preview-intext");
  const citePreviewBib = document.getElementById("cite-preview-bib");
  const translatorStatusSummary = document.getElementById("translator-status-summary");
  const translatorStatusMeta = document.getElementById("translator-status-meta");
  const syncTranslatorsBtn = document.getElementById(
    "sync-translators-btn",
  ) as HTMLButtonElement | null;
  const clearTranslatorsBtn = document.getElementById(
    "clear-translators-btn",
  ) as HTMLButtonElement | null;

  const saveBtn = document.getElementById("save-settings-btn") as HTMLButtonElement | null;
  const resetBtn = document.getElementById("reset-defaults-btn") as HTMLButtonElement | null;
  const feedbackEl = document.getElementById("options-feedback");

  if (
    !form ||
    !statusBadge ||
    !statusLabel ||
    !desktopPortInput ||
    !nativeHostInput ||
    !defaultCollectionSelect ||
    !autoAttachPdfToggle ||
    !showPageToastToggle ||
    !saveBtn ||
    !resetBtn ||
    !feedbackEl
  ) {
    return;
  }

  let loadedCollections: CollectionItem[] = [];
  let loadedStyles: CiteStyleSummary[] = mergeCiteStyleCatalog();
  let activePreviewRefType: CitePreviewRefType = "journalArticle";
  let previewSeq = 0;

  const syncPreviewTypeChips = (selected: CitePreviewRefType): void => {
    activePreviewRefType = selected;
    if (!citePreviewTypes || typeof citePreviewTypes.querySelectorAll !== "function") return;
    const chips = citePreviewTypes.querySelectorAll<HTMLButtonElement>(".cite-type-chip");
    for (const chip of chips) {
      const chipType = chip.dataset?.refType ?? chip.getAttribute?.("data-ref-type") ?? "";
      const isSelected = chipType === selected;
      chip.className = isSelected ? "cite-type-chip active" : "cite-type-chip";
      chip.setAttribute?.("aria-pressed", isSelected ? "true" : "false");
    }
  };

  const getSelectedCiteEngine = (): CiteEngineChoice => {
    const checkedEngine = form.querySelector<HTMLInputElement>('input[name="citeEngine"]:checked');
    const raw =
      checkedEngine?.value ??
      ((citeEngineFieldset as HTMLSelectElement | null)?.value || undefined);
    if (raw && VALID_CITE_ENGINES.has(raw as CiteEngineChoice)) {
      return raw as CiteEngineChoice;
    }
    return DEFAULT_SETTINGS.citeEngine;
  };

  const setSelectedCiteEngine = (engine: CiteEngineChoice): void => {
    const radio = form.querySelector<HTMLInputElement>(
      `input[name="citeEngine"][value="${engine}"]`,
    );
    if (radio) {
      radio.checked = true;
    }
    if (citeEngineFieldset && "value" in citeEngineFieldset) {
      (citeEngineFieldset as HTMLSelectElement).value = engine;
    }
  };

  const renderCiteStyles = (
    styles: readonly CiteStyleSummary[],
    selectedStyleId: string,
    filterText = "",
  ): void => {
    loadedStyles = mergeCiteStyleCatalog(styles);
    if (!citeStyleSelect) return;

    const normalizedSelected = (selectedStyleId || DEFAULT_SETTINGS.citeStyle).trim() || "apa";
    const query = filterText.trim().toLowerCase();

    if (citeStyleFilter) {
      citeStyleFilter.className =
        loadedStyles.length > 10 ? "style-filter-input" : "style-filter-input hidden";
    }

    const filtered = query
      ? loadedStyles.filter(
          (st) =>
            st.id === normalizedSelected ||
            st.title.toLowerCase().includes(query) ||
            st.id.toLowerCase().includes(query),
        )
      : loadedStyles;

    citeStyleSelect.replaceChildren();
    let matched = false;
    for (const st of filtered) {
      const opt = document.createElement("option");
      opt.value = st.id;
      opt.textContent = st.title;
      if (st.id === normalizedSelected) {
        opt.selected = true;
        matched = true;
      }
      citeStyleSelect.appendChild(opt);
    }

    if (!matched) {
      const preserved = document.createElement("option");
      preserved.value = normalizedSelected;
      preserved.textContent = normalizedSelected;
      preserved.selected = true;
      citeStyleSelect.appendChild(preserved);
    }
    citeStyleSelect.value = normalizedSelected;
  };

  const renderPreviewOutput = (data: CiteDocumentData, mode?: TransportMode): void => {
    if (!citeStylePreview) return;
    if (citePreviewBadge) {
      const badge = formatPreviewBadgeInfo(mode, data.engine);
      citePreviewBadge.textContent = badge.label;
      citePreviewBadge.className = badge.className;
    }
    if (citePreviewIntext) {
      const intextHtml = data.citations[0] ?? "";
      renderSanitizedCiteHtml(citePreviewIntext, intextHtml);
    }
    if (citePreviewBib) {
      citePreviewBib.replaceChildren();
      const entries = extractBibliographyEntries(data.bibliography);
      const entryTexts: string[] = [];
      for (const entryHtml of entries) {
        const row = document.createElement("div");
        row.className = "cite-preview-entry";
        renderSanitizedCiteHtml(row, entryHtml);
        if (row.textContent) entryTexts.push(row.textContent);
        citePreviewBib.appendChild(row);
      }
      if (typeof document.createTextNode !== "function") {
        citePreviewBib.textContent = entryTexts.join("\n");
      }
    }
  };

  const refreshCitePreview = async (
    styleOverride?: string,
    engineOverride?: CiteEngineChoice,
    refTypeOverride?: CitePreviewRefType,
  ): Promise<void> => {
    if (!citeStylePreview) return;
    const seq = ++previewSeq;
    const style =
      (styleOverride ?? citeStyleSelect?.value ?? DEFAULT_SETTINGS.citeStyle).trim() ||
      DEFAULT_SETTINGS.citeStyle;
    const engine = engineOverride ?? getSelectedCiteEngine();
    const refType = normalizePreviewRefType(refTypeOverride ?? activePreviewRefType);

    try {
      const res = await sendRuntimeMessage<CiteRpcResponse<CiteDocumentData>>({
        type: "zinc:options:citePreview",
        style,
        engine,
        refType,
      });
      if (seq !== previewSeq) return;
      if (res?.ok && res.data && (res.data.citations.length > 0 || res.data.bibliography)) {
        renderPreviewOutput(res.data, res.mode);
        return;
      }
    } catch {
      // Fall back to zero-latency local preview formatter below.
    }

    if (seq !== previewSeq) return;
    const localData = formatCitationPreviewLocal(style, undefined, refType);
    renderPreviewOutput(localData, "offline");
  };

  const refreshCiteStyles = async (preferredStyleId?: string): Promise<void> => {
    const selected =
      preferredStyleId ?? citeStyleSelect?.value ?? DEFAULT_SETTINGS.citeStyle;
    try {
      const res = await sendRuntimeMessage<CiteRpcResponse<CiteStylesData>>({
        type: "zinc:options:citeStyles",
      });
      if (res?.ok && Array.isArray(res.data?.styles)) {
        renderCiteStyles(res.data.styles, selected, citeStyleFilter?.value ?? "");
        return;
      }
    } catch {
      // Keep built-in preset catalog when background/Desktop is unreachable.
    }
    renderCiteStyles(loadedStyles, selected, citeStyleFilter?.value ?? "");
  };

  const renderStatus = (mode: ConnectionModeState, desktopVersion?: string): void => {
    const info = getStatusBadgeInfo(mode, desktopVersion);
    statusBadge.className = info.className;
    statusBadge.title = info.title;
    statusLabel.textContent = info.label;
  };

  const renderCollections = (collections: readonly CollectionItem[], selectedKey: string): void => {
    loadedCollections = [...collections];
    const flattened = buildCollectionOptions(collections);
    defaultCollectionSelect.replaceChildren();

    const rootOpt = document.createElement("option");
    rootOpt.value = "";
    rootOpt.textContent = "My Library (root)";
    defaultCollectionSelect.appendChild(rootOpt);

    let matched = selectedKey === "";
    for (const item of flattened) {
      const opt = document.createElement("option");
      opt.value = item.key;
      opt.textContent = item.label;
      if (item.key === selectedKey) {
        opt.selected = true;
        matched = true;
      }
      defaultCollectionSelect.appendChild(opt);
    }

    // Preserve a previously configured collection key even while offline.
    if (selectedKey && !matched) {
      const preserved = document.createElement("option");
      preserved.value = selectedKey;
      preserved.textContent = `Saved collection (${selectedKey})`;
      preserved.selected = true;
      defaultCollectionSelect.appendChild(preserved);
    }
  };

  const renderTranslatorStatus = (status?: TranslatorCatalogStatus | null): void => {
    if (!translatorStatusSummary || !translatorStatusMeta) return;
    const formatted = formatTranslatorStatus(status);
    translatorStatusSummary.textContent = formatted.summary;
    translatorStatusMeta.textContent = formatted.meta;
    if (clearTranslatorsBtn) {
      clearTranslatorsBtn.disabled = !status?.installed;
    }
  };

  const refreshTranslatorStatus = async (): Promise<void> => {
    try {
      const res = await sendRuntimeMessage<TranslatorStatusResponse>({
        type: "zinc:getTranslatorStatus",
      });
      if (res?.ok) {
        renderTranslatorStatus(res.status);
      }
    } catch {
      renderTranslatorStatus(null);
    }
  };

  const applySettingsToForm = (settings: ExtensionSettings): void => {
    const modeRadio = form.querySelector<HTMLInputElement>(
      `input[name="mode"][value="${settings.mode}"]`,
    );
    if (modeRadio) {
      modeRadio.checked = true;
    }
    desktopPortInput.value = String(settings.desktopPort);
    nativeHostInput.value = settings.nativeHostName;
    autoAttachPdfToggle.checked = settings.autoAttachPdf;
    showPageToastToggle.checked = settings.showPageToast;
    if (autoDownloadTranslatorsToggle) {
      autoDownloadTranslatorsToggle.checked = settings.autoDownloadTranslators;
    }
    if (gdocsSidebarEnabledToggle) {
      gdocsSidebarEnabledToggle.checked = settings.gdocsSidebarEnabled;
    }
    if (gdocsThemeSelect) {
      gdocsThemeSelect.value = settings.gdocsTheme;
    }
    setSelectedCiteEngine(settings.citeEngine);
    renderCiteStyles(loadedStyles, settings.citeStyle, citeStyleFilter?.value ?? "");
    renderCollections(loadedCollections, settings.defaultCollectionKey);
  };

  const readFormSettings = (): Partial<ExtensionSettings> => {
    const checkedMode = form.querySelector<HTMLInputElement>('input[name="mode"]:checked');
    return {
      mode: (checkedMode?.value as SettingsMode) ?? DEFAULT_SETTINGS.mode,
      desktopPort: Number(desktopPortInput.value),
      nativeHostName: nativeHostInput.value,
      defaultCollectionKey: defaultCollectionSelect.value,
      autoAttachPdf: autoAttachPdfToggle.checked,
      showPageToast: showPageToastToggle.checked,
      autoDownloadTranslators: autoDownloadTranslatorsToggle?.checked ?? false,
      gdocsSidebarEnabled:
        gdocsSidebarEnabledToggle?.checked ?? DEFAULT_SETTINGS.gdocsSidebarEnabled,
      gdocsTheme:
        (gdocsThemeSelect?.value as GdocsThemeMode) ?? DEFAULT_SETTINGS.gdocsTheme,
      citeEngine: getSelectedCiteEngine(),
      citeStyle: (citeStyleSelect?.value || DEFAULT_SETTINGS.citeStyle).trim(),
    };
  };

  const refreshConnection = async (preferredCollectionKey?: string): Promise<void> => {
    try {
      const state = await sendRuntimeMessage<GetStateResponse>({ type: "zinc:getState" });
      if (state?.ok) {
        renderStatus(state.mode, state.desktopVersion);
        renderCollections(
          state.collections ?? [],
          preferredCollectionKey ?? defaultCollectionSelect.value,
        );
      }
    } catch {
      renderStatus("offline");
    }
  };

  const persistSettings = async (candidate: Partial<ExtensionSettings>): Promise<void> => {
    const validated = validateSettings(candidate);
    if (!validated.ok) {
      setOptionsFeedback(feedbackEl, "error", validated.error);
      return;
    }

    saveBtn.disabled = true;
    resetBtn.disabled = true;
    setOptionsFeedback(feedbackEl, null, "");

    if (validated.settings.autoDownloadTranslators) {
      const granted = await requestTranslatorHostPermission();
      if (!granted) {
        saveBtn.disabled = false;
        resetBtn.disabled = false;
        setOptionsFeedback(
          feedbackEl,
          "error",
          "GitHub host permission was not granted for on-demand translators.",
        );
        return;
      }
    }

    try {
      const res = await sendRuntimeMessage<SettingsResponse>({
        type: "zinc:saveSettings",
        settings: validated.settings,
      });
      if (res?.ok && res.settings) {
        applySettingsToForm(res.settings);
        setOptionsFeedback(feedbackEl, "success", "Settings saved.");
        await Promise.all([
          refreshConnection(res.settings.defaultCollectionKey),
          refreshCiteStyles(res.settings.citeStyle),
          refreshCitePreview(res.settings.citeStyle, res.settings.citeEngine),
        ]);
      } else {
        setOptionsFeedback(feedbackEl, "error", "Could not save settings.");
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : "Could not save settings.";
      setOptionsFeedback(feedbackEl, "error", message);
    } finally {
      saveBtn.disabled = false;
      resetBtn.disabled = false;
    }
  };

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    void persistSettings(readFormSettings());
  });

  resetBtn.addEventListener("click", () => {
    applySettingsToForm(DEFAULT_SETTINGS);
    syncPreviewTypeChips("journalArticle");
    void refreshCitePreview(
      DEFAULT_SETTINGS.citeStyle,
      DEFAULT_SETTINGS.citeEngine,
      "journalArticle",
    );
    void persistSettings(DEFAULT_SETTINGS);
  });

  citeStyleSelect?.addEventListener("change", () => {
    void refreshCitePreview(citeStyleSelect.value, getSelectedCiteEngine(), activePreviewRefType);
  });

  citeEngineFieldset?.addEventListener("change", () => {
    void refreshCitePreview(citeStyleSelect?.value, getSelectedCiteEngine(), activePreviewRefType);
  });

  citePreviewTypes?.addEventListener("click", (event: Event) => {
    const rawTarget = event?.target as
      | (HTMLElement & { closest?: (sel: string) => HTMLElement | null })
      | null;
    const chip =
      typeof rawTarget?.closest === "function"
        ? rawTarget.closest(".cite-type-chip")
        : rawTarget;
    const rawType = chip?.dataset?.refType ?? chip?.getAttribute?.("data-ref-type");
    if (!rawType) return;
    const nextType = normalizePreviewRefType(rawType);
    if (nextType === activePreviewRefType) return;
    syncPreviewTypeChips(nextType);
    void refreshCitePreview(citeStyleSelect?.value, getSelectedCiteEngine(), nextType);
  });

  citeStyleFilter?.addEventListener("input", () => {
    renderCiteStyles(
      loadedStyles,
      citeStyleSelect?.value ?? DEFAULT_SETTINGS.citeStyle,
      citeStyleFilter.value,
    );
  });

  checkConnectionBtn?.addEventListener("click", () => {
    void Promise.all([
      refreshConnection(defaultCollectionSelect.value),
      refreshCiteStyles(citeStyleSelect?.value),
      refreshCitePreview(citeStyleSelect?.value, getSelectedCiteEngine()),
    ]);
  });

  openLibraryBtn?.addEventListener("click", () => {
    void sendRuntimeMessage<{ ok: boolean }>({ type: "zinc:openLibrary" }).catch(() => {
      // Ignore transient messaging errors.
    });
  });

  syncTranslatorsBtn?.addEventListener("click", () => {
    void (async () => {
      syncTranslatorsBtn.disabled = true;
      if (clearTranslatorsBtn) clearTranslatorsBtn.disabled = true;
      setOptionsFeedback(feedbackEl, null, "");
      try {
        const granted = await requestTranslatorHostPermission();
        if (!granted) {
          setOptionsFeedback(
            feedbackEl,
            "error",
            "GitHub host permission is required to download Zotero translators.",
          );
          return;
        }
        const res = await sendRuntimeMessage<TranslatorStatusResponse>({
          type: "zinc:syncTranslators",
          force: true,
        });
        if (res?.ok) {
          renderTranslatorStatus(res.status);
          setOptionsFeedback(
            feedbackEl,
            "success",
            `Synced ${res.status.availableCount} translators from GitHub.`,
          );
        } else {
          setOptionsFeedback(
            feedbackEl,
            "error",
            res?.error || "Could not sync Zotero translators.",
          );
        }
      } catch (err) {
        const message = err instanceof Error ? err.message : "Could not sync Zotero translators.";
        setOptionsFeedback(feedbackEl, "error", message);
      } finally {
        syncTranslatorsBtn.disabled = false;
        await refreshTranslatorStatus();
      }
    })();
  });

  clearTranslatorsBtn?.addEventListener("click", () => {
    void (async () => {
      clearTranslatorsBtn.disabled = true;
      setOptionsFeedback(feedbackEl, null, "");
      try {
        const res = await sendRuntimeMessage<TranslatorStatusResponse>({
          type: "zinc:clearTranslatorCache",
        });
        if (res?.ok) {
          renderTranslatorStatus(res.status);
          setOptionsFeedback(feedbackEl, "success", "Translator cache cleared.");
        } else {
          setOptionsFeedback(
            feedbackEl,
            "error",
            res?.error || "Could not clear translator cache.",
          );
        }
      } catch (err) {
        const message = err instanceof Error ? err.message : "Could not clear translator cache.";
        setOptionsFeedback(feedbackEl, "error", message);
      }
    })();
  });

  // Load saved settings, translator cache status, and live connection state.
  let initialSettings = DEFAULT_SETTINGS;
  try {
    const res = await sendRuntimeMessage<SettingsResponse>({ type: "zinc:getSettings" });
    if (res?.ok && res.settings) {
      const merged = { ...DEFAULT_SETTINGS, ...res.settings };
      initialSettings = {
        ...merged,
        nativeHostName:
          normalizeNativeHostName(merged.nativeHostName) || DEFAULT_SETTINGS.nativeHostName,
      };
    }
  } catch {
    // Fall back to defaults if background service isn't reachable yet.
  }

  applySettingsToForm(initialSettings);
  await Promise.all([
    refreshConnection(initialSettings.defaultCollectionKey),
    refreshTranslatorStatus(),
    refreshCiteStyles(initialSettings.citeStyle),
    refreshCitePreview(initialSettings.citeStyle, initialSettings.citeEngine),
  ]);
}

if (typeof document !== "undefined" && document.getElementById("options-root")) {
  void initOptions();
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Clean-room EPUB 2 & EPUB 3 parser, TOC extractor (Nav XHTML + NCX),
// and safe chapter/resource resolver with zero external dependencies.

import {
  decodeHtmlEntities,
  escapeHtmlAttr,
  isSafeUrl,
  sanitizeCssText,
  serializeStartTag,
  tokenizeHtml,
  type HtmlAttribute,
} from "./snapshot";
import { normalizeZipPath, readZip, resolveZipRelativePath, type ZipArchive } from "./zip";

export const EPUB_CHAPTER_CSP =
  "default-src 'none'; img-src data: blob:; style-src 'unsafe-inline' data: blob:; font-src data: blob:; media-src data: blob:;";

export class EpubError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "EpubError";
  }
}

export interface EpubMetadata {
  title: string;
  creators: string[];
  language: string | null;
  identifier: string | null;
  publisher: string | null;
  description: string | null;
}

export interface EpubManifestItem {
  id: string;
  /** Archive-normalized path relative to ZIP root. */
  href: string;
  /** Original href attribute as declared in the OPF manifest. */
  rawHref: string;
  mediaType: string;
  properties: string[];
}

export interface EpubSpineItem {
  index: number;
  idref: string;
  linear: boolean;
  href: string;
  mediaType: string;
  title: string | null;
}

export interface EpubTocItem {
  label: string;
  /** Normalized archive path of the target document, or null for section headings. */
  href: string | null;
  /** Optional `#fragment` identifier without the leading `#`. */
  fragment: string | null;
  /** Index in `book.spine`, or `-1` if not found in the spine. */
  spineIndex: number;
  children: EpubTocItem[];
}

export interface RenderChapterOptions {
  /**
   * How embedded chapter assets (images, CSS, fonts, SVG) are represented:
   * - `"blob"`: `URL.createObjectURL(new Blob(...))` (tracked in `blobUrls` for cleanup)
   * - `"data"`: base64 `data:<mime>;base64,...` URIs
   */
  urlMode?: "blob" | "data";
  /** Optional CSS appended to `<head>` (e.g. reader theme / font size). */
  themeCss?: string;
  /** Override the chapter Content-Security-Policy meta tag. */
  csp?: string;
}

export interface RenderedEpubChapter {
  html: string;
  title: string;
  spineIndex: number;
  href: string;
  resolvedAssets: string[];
  blobUrls: string[];
}

export interface EpubBook {
  readonly archive: ZipArchive;
  readonly opfPath: string;
  readonly version: string;
  readonly metadata: EpubMetadata;
  readonly manifest: ReadonlyMap<string, EpubManifestItem>;
  readonly spine: readonly EpubSpineItem[];
  readonly toc: readonly EpubTocItem[];
  readonly coverHref: string | null;
  readonly pageProgressionDirection: "ltr" | "rtl" | "default";
  findSpineIndex(href: string): number;
  renderChapter(
    spineIndex: number,
    options?: RenderChapterOptions,
  ): Promise<RenderedEpubChapter>;
}

// ---------------------------------------------------------------------------
// Minimal Clean-Room XML/XHTML Tree Builder (for container.xml, OPF, NCX, Nav)
// ---------------------------------------------------------------------------

interface XmlElement {
  tag: string;
  localName: string;
  attrs: Record<string, string>;
  children: Array<XmlElement | string>;
}

const HTML_VOID_TAGS = new Set([
  "area",
  "base",
  "br",
  "col",
  "embed",
  "hr",
  "img",
  "input",
  "link",
  "meta",
  "param",
  "source",
  "track",
  "wbr",
]);

function localTagName(tag: string): string {
  const colon = tag.indexOf(":");
  const local = colon === -1 ? tag : tag.slice(colon + 1);
  return local.toLowerCase();
}

function parseXmlDocument(xml: string, htmlVoidAware = false): XmlElement {
  const root: XmlElement = {
    tag: "#document",
    localName: "#document",
    attrs: {},
    children: [],
  };
  const stack: XmlElement[] = [root];
  const tokens = tokenizeHtml(xml);

  for (const token of tokens) {
    const parent = stack[stack.length - 1];
    if (token.type === "text") {
      parent.children.push(decodeHtmlEntities(token.raw));
      continue;
    }
    if (token.type === "cdata") {
      const inner = token.raw.slice(9, token.raw.endsWith("]]>") ? -3 : undefined);
      parent.children.push(inner);
      continue;
    }
    if (token.type === "startTag") {
      const attrs: Record<string, string> = {};
      for (const a of token.attrs) {
        attrs[a.name] = a.value;
        const lower = a.name.toLowerCase();
        if (!(lower in attrs)) {
          attrs[lower] = a.value;
        }
      }
      const el: XmlElement = {
        tag: token.name,
        localName: localTagName(token.name),
        attrs,
        children: [],
      };
      parent.children.push(el);
      const isVoid = token.selfClosing || (htmlVoidAware && HTML_VOID_TAGS.has(el.localName));
      if (!isVoid) {
        stack.push(el);
      }
      continue;
    }
    if (token.type === "endTag") {
      const target = localTagName(token.name);
      for (let i = stack.length - 1; i >= 1; i--) {
        if (stack[i].localName === target) {
          stack.length = i;
          break;
        }
      }
    }
  }
  return root;
}

function getAttr(el: XmlElement, name: string): string | undefined {
  if (name in el.attrs) return el.attrs[name];
  const lower = name.toLowerCase();
  if (lower in el.attrs) return el.attrs[lower];
  // Match namespace-prefixed attributes by local name if needed (e.g. `epub:type` -> `type`)
  for (const [k, v] of Object.entries(el.attrs)) {
    const colon = k.indexOf(":");
    if (colon !== -1 && k.slice(colon + 1).toLowerCase() === lower) {
      return v;
    }
  }
  return undefined;
}

function elementChildren(el: XmlElement): XmlElement[] {
  const out: XmlElement[] = [];
  for (const child of el.children) {
    if (typeof child !== "string") out.push(child);
  }
  return out;
}

function findFirst(el: XmlElement, localName: string): XmlElement | null {
  const target = localName.toLowerCase();
  for (const child of el.children) {
    if (typeof child === "string") continue;
    if (child.localName === target) return child;
    const found = findFirst(child, target);
    if (found) return found;
  }
  return null;
}

function findAll(el: XmlElement, localName: string, out: XmlElement[] = []): XmlElement[] {
  const target = localName.toLowerCase();
  for (const child of el.children) {
    if (typeof child === "string") continue;
    if (child.localName === target) out.push(child);
    findAll(child, target, out);
  }
  return out;
}

function textContent(el: XmlElement): string {
  let out = "";
  for (const child of el.children) {
    out += typeof child === "string" ? child : textContent(child);
  }
  return out.replace(/\s+/g, " ").trim();
}

// ---------------------------------------------------------------------------
// Path & MIME Utilities
// ---------------------------------------------------------------------------

function safeDecodeUriPath(raw: string): string {
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

function splitHref(rawHref: string): { pathPart: string; fragment: string | null } {
  const trimmed = rawHref.trim();
  const hashIdx = trimmed.indexOf("#");
  const withoutHash = hashIdx === -1 ? trimmed : trimmed.slice(0, hashIdx);
  const fragment = hashIdx === -1 ? null : safeDecodeUriPath(trimmed.slice(hashIdx + 1)) || null;
  const queryIdx = withoutHash.indexOf("?");
  const pathOnly = queryIdx === -1 ? withoutHash : withoutHash.slice(0, queryIdx);
  return { pathPart: safeDecodeUriPath(pathOnly), fragment };
}

function resolveOptionalHref(basePath: string, rawHref: string): {
  href: string | null;
  fragment: string | null;
} {
  const { pathPart, fragment } = splitHref(rawHref);
  if (!pathPart) {
    return { href: basePath || null, fragment };
  }
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(pathPart)) {
    return { href: null, fragment };
  }
  try {
    return { href: resolveZipRelativePath(basePath, pathPart), fragment };
  } catch {
    return { href: null, fragment };
  }
}

const EXT_MIME: Record<string, string> = {
  css: "text/css",
  xhtml: "application/xhtml+xml",
  html: "text/html",
  htm: "text/html",
  xml: "application/xml",
  svg: "image/svg+xml",
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  avif: "image/avif",
  bmp: "image/bmp",
  ico: "image/x-icon",
  woff: "font/woff",
  woff2: "font/woff2",
  ttf: "font/ttf",
  otf: "font/otf",
  mp3: "audio/mpeg",
  m4a: "audio/mp4",
  ogg: "audio/ogg",
  mp4: "video/mp4",
  webm: "video/webm",
};

function guessMimeType(path: string, manifestByPath: Map<string, EpubManifestItem>): string {
  const entry = manifestByPath.get(path);
  if (entry?.mediaType) return entry.mediaType;
  const dot = path.lastIndexOf(".");
  if (dot !== -1) {
    const ext = path.slice(dot + 1).toLowerCase();
    if (ext in EXT_MIME) return EXT_MIME[ext];
  }
  return "application/octet-stream";
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, i + chunkSize);
    binary += String.fromCharCode(...slice);
  }
  return btoa(binary);
}

// ---------------------------------------------------------------------------
// TOC Parsing (EPUB 3 Nav XHTML & EPUB 2 NCX)
// ---------------------------------------------------------------------------

function parseNavList(
  ol: XmlElement,
  navPath: string,
  spineIndexByHref: Map<string, number>,
): EpubTocItem[] {
  const items: EpubTocItem[] = [];
  for (const li of elementChildren(ol)) {
    if (li.localName !== "li") continue;

    let label = "";
    let href: string | null = null;
    let fragment: string | null = null;
    let nestedOl: XmlElement | null = null;

    for (const child of elementChildren(li)) {
      if (child.localName === "a" && !label) {
        label = textContent(child);
        const rawHref = getAttr(child, "href");
        if (rawHref) {
          const resolved = resolveOptionalHref(navPath, rawHref);
          href = resolved.href;
          fragment = resolved.fragment;
        }
      } else if (child.localName === "span" && !label) {
        label = textContent(child);
      } else if (child.localName === "ol" && !nestedOl) {
        nestedOl = child;
      }
    }

    const children = nestedOl ? parseNavList(nestedOl, navPath, spineIndexByHref) : [];
    const spineIndex = href !== null ? (spineIndexByHref.get(href) ?? -1) : -1;

    if (label || children.length > 0) {
      items.push({
        label: label || (href ?? "Untitled section"),
        href,
        fragment,
        spineIndex,
        children,
      });
    }
  }
  return items;
}

function parseEpub3NavToc(
  navXhtml: string,
  navPath: string,
  spineIndexByHref: Map<string, number>,
): EpubTocItem[] {
  const doc = parseXmlDocument(navXhtml, true);
  const navs = findAll(doc, "nav");
  if (navs.length === 0) return [];

  // Prefer `<nav epub:type="toc">` or `<nav role="doc-toc">`, falling back to first `<nav>`.
  const tocNav =
    navs.find((n) => {
      const epubType = (n.attrs["epub:type"] ?? n.attrs["type"] ?? "").toLowerCase();
      const role = (n.attrs["role"] ?? "").toLowerCase();
      return /\btoc\b/.test(epubType) || role === "doc-toc";
    }) ?? navs[0];

  const ol = findFirst(tocNav, "ol");
  if (!ol) return [];
  return parseNavList(ol, navPath, spineIndexByHref);
}

function parseNcxNavPoints(
  container: XmlElement,
  ncxPath: string,
  spineIndexByHref: Map<string, number>,
): EpubTocItem[] {
  const items: EpubTocItem[] = [];
  for (const child of elementChildren(container)) {
    if (child.localName !== "navpoint") continue;

    const labelEl = findFirst(child, "navlabel");
    const textEl = labelEl ? findFirst(labelEl, "text") : null;
    const label = textEl ? textContent(textEl) : "";

    const contentEl = elementChildren(child).find((c) => c.localName === "content");
    const rawSrc = contentEl ? getAttr(contentEl, "src") : undefined;
    const resolved = rawSrc ? resolveOptionalHref(ncxPath, rawSrc) : { href: null, fragment: null };
    const spineIndex = resolved.href !== null ? (spineIndexByHref.get(resolved.href) ?? -1) : -1;

    const children = parseNcxNavPoints(child, ncxPath, spineIndexByHref);
    if (label || children.length > 0) {
      items.push({
        label: label || (resolved.href ?? "Untitled section"),
        href: resolved.href,
        fragment: resolved.fragment,
        spineIndex,
        children,
      });
    }
  }
  return items;
}

function parseEpub2NcxToc(
  ncxXml: string,
  ncxPath: string,
  spineIndexByHref: Map<string, number>,
): EpubTocItem[] {
  const doc = parseXmlDocument(ncxXml, false);
  const navMap = findFirst(doc, "navmap");
  if (!navMap) return [];
  return parseNcxNavPoints(navMap, ncxPath, spineIndexByHref);
}

function backfillSpineTitles(
  tocItems: readonly EpubTocItem[],
  spine: EpubSpineItem[],
): void {
  for (const item of tocItems) {
    if (item.spineIndex >= 0 && item.spineIndex < spine.length && !spine[item.spineIndex].title) {
      spine[item.spineIndex].title = item.label;
    }
    if (item.children.length > 0) {
      backfillSpineTitles(item.children, spine);
    }
  }
}

// ---------------------------------------------------------------------------
// EPUB Parser Entry Point
// ---------------------------------------------------------------------------

/**
 * Parses an EPUB 2 or EPUB 3 archive from raw bytes.
 * Validates `META-INF/container.xml`, OPF metadata/manifest/spine, and extracts
 * the Table of Contents from EPUB 3 Nav XHTML or EPUB 2 NCX.
 */
export async function parseEpub(input: Uint8Array | ArrayBuffer): Promise<EpubBook> {
  const archive = readZip(input);

  // 1. Locate OPF package path from META-INF/container.xml
  if (!archive.has("META-INF/container.xml")) {
    throw new EpubError("Invalid EPUB: missing META-INF/container.xml");
  }
  const containerXml = await archive.readText("META-INF/container.xml");
  const containerDoc = parseXmlDocument(containerXml, false);
  const rootfiles = findAll(containerDoc, "rootfile");
  const rootfile =
    rootfiles.find(
      (rf) => (getAttr(rf, "media-type") ?? "").toLowerCase() === "application/oebps-package+xml",
    ) ?? rootfiles[0];

  const rawOpfPath = rootfile ? getAttr(rootfile, "full-path")?.trim() : undefined;
  if (!rawOpfPath) {
    throw new EpubError("Invalid EPUB: META-INF/container.xml has no rootfile full-path");
  }
  const opfPath = normalizeZipPath(safeDecodeUriPath(rawOpfPath));
  if (!archive.has(opfPath)) {
    throw new EpubError(`Invalid EPUB: OPF package document not found at "${opfPath}"`);
  }

  // 2. Parse OPF package document
  const opfXml = await archive.readText(opfPath);
  const opfDoc = parseXmlDocument(opfXml, false);
  const pkgEl = findFirst(opfDoc, "package") ?? opfDoc;
  const version = getAttr(pkgEl, "version")?.trim() || "2.0";

  // Metadata
  const metadataEl = findFirst(pkgEl, "metadata");
  const titleEl = metadataEl ? findFirst(metadataEl, "title") : null;
  const creatorEls = metadataEl ? findAll(metadataEl, "creator") : [];
  const langEl = metadataEl ? findFirst(metadataEl, "language") : null;
  const idEl = metadataEl ? findFirst(metadataEl, "identifier") : null;
  const pubEl = metadataEl ? findFirst(metadataEl, "publisher") : null;
  const descEl = metadataEl ? findFirst(metadataEl, "description") : null;

  const metadata: EpubMetadata = {
    title: (titleEl ? textContent(titleEl) : "") || "Untitled Book",
    creators: creatorEls.map(textContent).filter((c) => c.length > 0),
    language: langEl ? textContent(langEl) || null : null,
    identifier: idEl ? textContent(idEl) || null : null,
    publisher: pubEl ? textContent(pubEl) || null : null,
    description: descEl ? textContent(descEl) || null : null,
  };

  // Optional EPUB 2 cover `<meta name="cover" content="cover-id"/>`
  let metaCoverId: string | null = null;
  if (metadataEl) {
    for (const metaEl of findAll(metadataEl, "meta")) {
      if ((getAttr(metaEl, "name") ?? "").toLowerCase() === "cover") {
        const content = getAttr(metaEl, "content")?.trim();
        if (content) metaCoverId = content;
      }
    }
  }

  // Manifest
  const manifestEl = findFirst(pkgEl, "manifest");
  if (!manifestEl) {
    throw new EpubError("Invalid EPUB: OPF package is missing <manifest>");
  }
  const manifest = new Map<string, EpubManifestItem>();
  const manifestByPath = new Map<string, EpubManifestItem>();
  let navItem: EpubManifestItem | null = null;
  let ncxItem: EpubManifestItem | null = null;
  let coverHref: string | null = null;

  for (const itemEl of findAll(manifestEl, "item")) {
    const id = getAttr(itemEl, "id")?.trim();
    const rawHref = getAttr(itemEl, "href")?.trim();
    const mediaType = (getAttr(itemEl, "media-type") ?? "").trim().toLowerCase();
    if (!id || !rawHref) continue;

    const { pathPart } = splitHref(rawHref);
    if (!pathPart) continue;
    const href = resolveZipRelativePath(opfPath, pathPart);
    const propsRaw = getAttr(itemEl, "properties") ?? "";
    const properties = propsRaw
      .split(/\s+/)
      .map((p) => p.trim().toLowerCase())
      .filter((p) => p.length > 0);

    const item: EpubManifestItem = { id, href, rawHref, mediaType, properties };
    manifest.set(id, item);
    manifestByPath.set(href, item);

    if (properties.includes("nav") && !navItem) {
      navItem = item;
    }
    if (mediaType === "application/x-dtbncx+xml" && !ncxItem) {
      ncxItem = item;
    }
    if (properties.includes("cover-image") && !coverHref) {
      coverHref = href;
    }
  }

  if (!coverHref && metaCoverId) {
    coverHref = manifest.get(metaCoverId)?.href ?? null;
  }

  // Spine
  const spineEl = findFirst(pkgEl, "spine");
  if (!spineEl) {
    throw new EpubError("Invalid EPUB: OPF package is missing <spine>");
  }
  const tocNcxId = getAttr(spineEl, "toc")?.trim() ?? null;
  if (tocNcxId && manifest.has(tocNcxId)) {
    ncxItem = manifest.get(tocNcxId) ?? ncxItem;
  }

  const rawDir = (getAttr(spineEl, "page-progression-direction") ?? "default").toLowerCase();
  const pageProgressionDirection: "ltr" | "rtl" | "default" =
    rawDir === "ltr" || rawDir === "rtl" ? rawDir : "default";

  const spine: EpubSpineItem[] = [];
  const spineIndexByHref = new Map<string, number>();

  for (const refEl of findAll(spineEl, "itemref")) {
    const idref = getAttr(refEl, "idref")?.trim();
    if (!idref) continue;
    const manifestItem = manifest.get(idref);
    if (!manifestItem) continue;
    const linear = (getAttr(refEl, "linear") ?? "yes").trim().toLowerCase() !== "no";
    const index = spine.length;
    spine.push({
      index,
      idref,
      linear,
      href: manifestItem.href,
      mediaType: manifestItem.mediaType,
      title: null,
    });
    if (!spineIndexByHref.has(manifestItem.href)) {
      spineIndexByHref.set(manifestItem.href, index);
    }
  }

  if (spine.length === 0) {
    throw new EpubError("Invalid EPUB: <spine> contains no readable chapters");
  }

  // 3. Parse Table of Contents (EPUB 3 Nav first, then EPUB 2 NCX, then spine fallback)
  let toc: EpubTocItem[] = [];
  if (navItem && archive.has(navItem.href)) {
    const navHtml = await archive.readText(navItem.href);
    toc = parseEpub3NavToc(navHtml, navItem.href, spineIndexByHref);
  }
  if (toc.length === 0 && ncxItem && archive.has(ncxItem.href)) {
    const ncxXml = await archive.readText(ncxItem.href);
    toc = parseEpub2NcxToc(ncxXml, ncxItem.href, spineIndexByHref);
  }
  if (toc.length === 0) {
    toc = spine.map((s, idx) => ({
      label: `Chapter ${idx + 1}`,
      href: s.href,
      fragment: null,
      spineIndex: idx,
      children: [],
    }));
  }

  backfillSpineTitles(toc, spine);

  const book: EpubBook = {
    archive,
    opfPath,
    version,
    metadata,
    manifest,
    spine,
    toc,
    coverHref,
    pageProgressionDirection,
    findSpineIndex(href: string): number {
      const { pathPart } = splitHref(href);
      try {
        const normalized = normalizeZipPath(pathPart);
        return spineIndexByHref.get(normalized) ?? -1;
      } catch {
        return -1;
      }
    },
    renderChapter(
      spineIndex: number,
      options?: RenderChapterOptions,
    ): Promise<RenderedEpubChapter> {
      return renderEpubChapter(book, spineIndex, options, manifestByPath);
    },
  };

  return book;
}

// ---------------------------------------------------------------------------
// Chapter Rendering, Asset Rewriting & Sanitization
// ---------------------------------------------------------------------------

const DROP_SUBTREE_TAGS = new Set([
  "script",
  "iframe",
  "frame",
  "frameset",
  "object",
  "embed",
  "applet",
]);

const DROP_TAG_ONLY = new Set(["base"]);

const RESOURCE_URL_ATTRS = new Set(["src", "poster", "xlink:href", "href"]);

const DEFAULT_CHAPTER_CSS = `
:root {
  color-scheme: light;
}
html, body {
  margin: 0;
  padding: 0;
}
body {
  box-sizing: border-box;
  max-width: 72ch;
  margin: 0 auto;
  padding: 2rem 1.75rem 4rem;
  line-height: 1.7;
  overflow-wrap: break-word;
  word-wrap: break-word;
}
img, svg, video, figure {
  max-width: 100%;
  height: auto;
}
pre, code {
  overflow-x: auto;
  max-width: 100%;
}
table {
  max-width: 100%;
  border-collapse: collapse;
}
mark[data-zinc-find="1"] {
  background: #fde68a;
  color: #1f1b16;
  border-radius: 2px;
  padding: 0 1px;
}
mark[data-zinc-find-active="1"] {
  background: #f59e0b;
  color: #141413;
  outline: 2px solid #d97706;
}
`;

/**
 * Renders an EPUB chapter into a self-contained, sanitized HTML document ready
 * for `<iframe sandbox="allow-same-origin">`.
 *
 * - Resolves and rewrites relative CSS, image, font, and SVG asset references
 *   to `blob:` URLs or `data:` URIs.
 * - Strips `<script>` elements, dangerous tags, `on*` event attributes, and
 *   `javascript:`/`vbscript:` URLs.
 * - Annotates internal EPUB `<a href>` links with `data-zinc-epub-href` /
 *   `data-zinc-epub-fragment` for seamless chapter navigation.
 */
export async function renderEpubChapter(
  book: EpubBook,
  spineIndex: number,
  options: RenderChapterOptions = {},
  manifestByPathArg?: Map<string, EpubManifestItem>,
): Promise<RenderedEpubChapter> {
  if (spineIndex < 0 || spineIndex >= book.spine.length) {
    throw new EpubError(`Chapter index out of bounds: ${spineIndex}`);
  }

  const spineItem = book.spine[spineIndex];
  const chapterPath = spineItem.href;
  const rawHtml = await book.archive.readText(chapterPath);

  const manifestByPath =
    manifestByPathArg ??
    new Map<string, EpubManifestItem>(
      Array.from(book.manifest.values()).map((item) => [item.href, item]),
    );

  const canUseBlob =
    typeof URL !== "undefined" &&
    typeof URL.createObjectURL === "function" &&
    typeof Blob !== "undefined";
  const urlMode: "blob" | "data" =
    options.urlMode ?? (canUseBlob ? "blob" : "data");

  const assetUrlCache = new Map<string, string>();
  const resolvedAssets: string[] = [];
  const blobUrls: string[] = [];

  function bytesToResourceUrl(bytes: Uint8Array, mimeType: string): string {
    if (urlMode === "blob" && canUseBlob) {
      const blob = new Blob([bytes as Uint8Array<ArrayBuffer>], { type: mimeType });
      const url = URL.createObjectURL(blob);
      blobUrls.push(url);
      return url;
    }
    return `data:${mimeType};base64,${bytesToBase64(bytes)}`;
  }

  async function resolveCssAssetUrls(cssText: string, cssPath: string): Promise<string> {
    const cleanCss = sanitizeCssText(cssText);
    const matches = Array.from(cleanCss.matchAll(/url\(\s*(['"]?)([^'")]+)\1\s*\)/gi));
    if (matches.length === 0) return cleanCss;

    let result = "";
    let lastIndex = 0;
    for (const match of matches) {
      const fullMatch = match[0];
      const rawUrl = match[2].trim();
      const idx = match.index ?? 0;
      result += cleanCss.slice(lastIndex, idx);
      lastIndex = idx + fullMatch.length;

      if (
        !rawUrl ||
        /^(?:data:|blob:|https?:|#|about:)/i.test(rawUrl)
      ) {
        result += fullMatch;
        continue;
      }
      const rewritten = await resolveArchiveAssetUrl(cssPath, rawUrl);
      result += rewritten ? `url("${rewritten}")` : fullMatch;
    }
    result += cleanCss.slice(lastIndex);
    return result;
  }

  async function resolveArchiveAssetUrl(
    basePath: string,
    rawRef: string,
    visitedCss = new Set<string>(),
  ): Promise<string | null> {
    const { pathPart } = splitHref(rawRef);
    if (!pathPart) return null;
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(pathPart)) return null;

    let resolvedPath: string;
    try {
      resolvedPath = resolveZipRelativePath(basePath, pathPart);
    } catch {
      return null;
    }

    const cached = assetUrlCache.get(resolvedPath);
    if (cached) return cached;

    if (!book.archive.has(resolvedPath)) {
      return null;
    }

    const mimeType = guessMimeType(resolvedPath, manifestByPath);
    let data = await book.archive.readBytes(resolvedPath);

    if (mimeType === "text/css" && !visitedCss.has(resolvedPath)) {
      visitedCss.add(resolvedPath);
      const cssText = new TextDecoder("utf-8", { fatal: false }).decode(data);
      const rewrittenCss = await resolveCssAssetUrls(cssText, resolvedPath);
      data = new TextEncoder().encode(rewrittenCss);
    }

    const resourceUrl = bytesToResourceUrl(data, mimeType);
    assetUrlCache.set(resolvedPath, resourceUrl);
    resolvedAssets.push(resolvedPath);
    return resourceUrl;
  }

  async function rewriteSrcset(rawSrcset: string): Promise<string> {
    const candidates = rawSrcset.split(",");
    const outCandidates: string[] = [];
    for (const candidate of candidates) {
      const trimmed = candidate.trim();
      if (!trimmed) continue;
      const spaceIdx = trimmed.search(/\s/);
      const urlPart = spaceIdx === -1 ? trimmed : trimmed.slice(0, spaceIdx);
      const descriptor = spaceIdx === -1 ? "" : trimmed.slice(spaceIdx);
      if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(urlPart)) {
        if (isSafeUrl(urlPart, "img", "srcset")) {
          outCandidates.push(trimmed);
        }
        continue;
      }
      const rewritten = await resolveArchiveAssetUrl(chapterPath, urlPart);
      if (rewritten) {
        outCandidates.push(`${rewritten}${descriptor}`);
      }
    }
    return outCandidates.join(", ");
  }

  const tokens = tokenizeHtml(rawHtml);
  const out: string[] = [];
  const csp = options.csp ?? EPUB_CHAPTER_CSP;
  const cspMetaTag = `<meta http-equiv="Content-Security-Policy" content="${escapeHtmlAttr(csp)}">`;
  const readerStyleTag = `<style data-zinc-epub-base="1">${DEFAULT_CHAPTER_CSS}\n${options.themeCss ?? ""}</style>`;

  let dropTagName: string | null = null;
  let dropDepth = 0;
  let inStyle = false;
  let inTitle = false;
  let titleBuffer = "";
  let docTitle: string | null = null;
  let cspInjected = false;
  let hasHtml = false;
  let hasHead = false;

  for (const token of tokens) {
    if (dropTagName !== null) {
      if (token.type === "startTag" && token.lowerName === dropTagName && !token.selfClosing) {
        dropDepth++;
      } else if (token.type === "endTag" && token.lowerName === dropTagName) {
        dropDepth--;
        if (dropDepth <= 0) {
          dropTagName = null;
          dropDepth = 0;
        }
      }
      continue;
    }

    if (token.type === "pi") {
      // Strip `<?xml version="1.0"?>` declarations for clean HTML5 srcdoc rendering.
      continue;
    }

    if (token.type === "doctype") {
      // Emit standard HTML5 doctype so XHTML doctypes don't interfere with srcdoc.
      out.push("<!DOCTYPE html>");
      continue;
    }

    if (token.type === "comment") {
      out.push(token.raw);
      continue;
    }

    if (token.type === "cdata") {
      const inner = token.raw.slice(9, token.raw.endsWith("]]>") ? -3 : undefined);
      out.push(inStyle ? await resolveCssAssetUrls(inner, chapterPath) : inner);
      continue;
    }

    if (token.type === "text") {
      if (inTitle) {
        titleBuffer += token.raw;
        out.push(token.raw);
      } else if (inStyle) {
        out.push(await resolveCssAssetUrls(token.raw, chapterPath));
      } else {
        out.push(token.raw);
      }
      continue;
    }

    if (token.type === "endTag") {
      if (DROP_SUBTREE_TAGS.has(token.lowerName) || DROP_TAG_ONLY.has(token.lowerName)) {
        continue;
      }
      if (token.lowerName === "style") {
        inStyle = false;
      } else if (token.lowerName === "title") {
        inTitle = false;
        const t = decodeHtmlEntities(titleBuffer).trim();
        if (t && !docTitle) docTitle = t;
      } else if (token.lowerName === "head") {
        out.push("\n", readerStyleTag);
      }
      out.push(token.raw);
      continue;
    }

    // Start tag
    const tag = token.lowerName;

    if (DROP_SUBTREE_TAGS.has(tag)) {
      if (!token.selfClosing) {
        dropTagName = tag;
        dropDepth = 1;
      }
      continue;
    }

    if (DROP_TAG_ONLY.has(tag)) {
      continue;
    }

    if (tag === "meta") {
      const httpEquiv = token.attrs
        .find((a) => a.name.toLowerCase() === "http-equiv")
        ?.value.trim()
        .toLowerCase();
      if (
        httpEquiv === "refresh" ||
        httpEquiv === "content-security-policy" ||
        httpEquiv === "content-security-policy-report-only" ||
        httpEquiv === "set-cookie"
      ) {
        continue;
      }
    }

    const cleanAttrs: HtmlAttribute[] = [];
    const isLinkTag = tag === "link";
    const isAnchorTag = tag === "a" || tag === "area";
    const isSvgImageOrUse = tag === "image" || tag === "use";

    for (const attr of token.attrs) {
      const lowerAttr = attr.name.toLowerCase();

      // Strip all inline event handlers and srcdoc
      if (/^on[a-z0-9_-]*$/i.test(lowerAttr) || lowerAttr === "srcdoc") {
        continue;
      }

      if (lowerAttr === "style" && attr.hasValue) {
        const rewrittenStyle = await resolveCssAssetUrls(attr.value, chapterPath);
        cleanAttrs.push({ name: attr.name, value: rewrittenStyle, hasValue: true });
        continue;
      }

      if (lowerAttr === "srcset" && attr.hasValue) {
        const rewritten = await rewriteSrcset(attr.value);
        if (rewritten) {
          cleanAttrs.push({ name: attr.name, value: rewritten, hasValue: true });
        }
        continue;
      }

      if (isAnchorTag && lowerAttr === "href" && attr.hasValue) {
        const rawHref = attr.value.trim();
        if (!isSafeUrl(rawHref, tag, "href")) {
          continue;
        }
        if (/^(?:https?:|mailto:|tel:)/i.test(rawHref)) {
          cleanAttrs.push({ name: "href", value: rawHref, hasValue: true });
          cleanAttrs.push({ name: "target", value: "_blank", hasValue: true });
          cleanAttrs.push({ name: "rel", value: "noopener noreferrer", hasValue: true });
          continue;
        }
        if (rawHref.startsWith("#")) {
          const frag = safeDecodeUriPath(rawHref.slice(1));
          cleanAttrs.push({ name: "href", value: rawHref, hasValue: true });
          if (frag) {
            cleanAttrs.push({ name: "data-zinc-epub-href", value: chapterPath, hasValue: true });
            cleanAttrs.push({ name: "data-zinc-epub-fragment", value: frag, hasValue: true });
          }
          continue;
        }
        const resolved = resolveOptionalHref(chapterPath, rawHref);
        if (resolved.href) {
          cleanAttrs.push({
            name: "href",
            value: resolved.fragment ? `#${resolved.fragment}` : "#zinc-epub-nav",
            hasValue: true,
          });
          cleanAttrs.push({ name: "data-zinc-epub-href", value: resolved.href, hasValue: true });
          if (resolved.fragment) {
            cleanAttrs.push({
              name: "data-zinc-epub-fragment",
              value: resolved.fragment,
              hasValue: true,
            });
          }
        }
        continue;
      }

      if (
        attr.hasValue &&
        ((isLinkTag && lowerAttr === "href") ||
          (isSvgImageOrUse && (lowerAttr === "href" || lowerAttr === "xlink:href")) ||
          (!isAnchorTag && !isLinkTag && RESOURCE_URL_ATTRS.has(lowerAttr) && lowerAttr !== "href"))
      ) {
        const rawRef = attr.value.trim();
        if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(rawRef)) {
          if (isSafeUrl(rawRef, tag, lowerAttr)) {
            cleanAttrs.push(attr);
          }
          continue;
        }
        if (rawRef.startsWith("#")) {
          // Local SVG `<use href="#symbol-id">`
          cleanAttrs.push(attr);
          continue;
        }
        const rewritten = await resolveArchiveAssetUrl(chapterPath, rawRef);
        if (rewritten) {
          cleanAttrs.push({ name: attr.name, value: rewritten, hasValue: true });
        }
        continue;
      }

      if (lowerAttr === "action" || lowerAttr === "formaction") {
        if (!isSafeUrl(attr.value, tag, lowerAttr)) {
          continue;
        }
      }

      cleanAttrs.push(attr);
    }

    if (tag === "html") hasHtml = true;

    // Expand self-closing non-void XHTML elements (e.g. `<a id="p1" />`, `<title />`)
    // so HTML5 `srcdoc` parsing never swallows following content.
    const isVoid = HTML_VOID_TAGS.has(tag);
    if (token.selfClosing && !isVoid) {
      out.push(serializeStartTag(token.name, cleanAttrs, false), `</${token.name}>`);
      continue;
    }

    if (tag === "style") inStyle = true;
    if (tag === "title") {
      inTitle = true;
      titleBuffer = "";
    }

    out.push(serializeStartTag(token.name, cleanAttrs, token.selfClosing && isVoid));

    if (tag === "head") {
      hasHead = true;
      if (!cspInjected) {
        out.push("\n", cspMetaTag);
        cspInjected = true;
      }
    }
  }

  let html = out.join("");
  if (!cspInjected) {
    const headBlock = `<head>\n${cspMetaTag}\n${readerStyleTag}\n</head>`;
    if (hasHtml) {
      html = html.replace(/<html\b[^>]*>/i, (m) => `${m}\n${headBlock}\n`);
    } else {
      html = `<!DOCTYPE html>\n<html>\n${headBlock}\n<body>\n${html}\n</body>\n</html>`;
    }
  } else if (!hasHead) {
    html = html.replace(/<\/head>/i, `\n${readerStyleTag}\n</head>`);
  }

  return {
    html,
    title: spineItem.title || docTitle || `Chapter ${spineIndex + 1}`,
    spineIndex,
    href: chapterPath,
    resolvedAssets,
    blobUrls,
  };
}

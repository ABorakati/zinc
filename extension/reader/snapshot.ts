// SPDX-License-Identifier: MIT OR Apache-2.0
// Clean-room HTML web-snapshot decoder, tokenizer, sanitizer, and iframe mounter.
// Zero external dependencies; works identically in browsers and Bun tests.

export const SNAPSHOT_CSP =
  "default-src 'none'; img-src data: blob: https: http:; style-src 'unsafe-inline' data: blob:; font-src data: blob:;";

export interface HtmlAttribute {
  name: string;
  value: string;
  hasValue: boolean;
}

export type HtmlToken =
  | { type: "text"; raw: string }
  | { type: "comment"; raw: string }
  | { type: "doctype"; raw: string }
  | { type: "cdata"; raw: string }
  | { type: "pi"; raw: string }
  | {
      type: "startTag";
      name: string;
      lowerName: string;
      attrs: HtmlAttribute[];
      selfClosing: boolean;
      raw: string;
    }
  | {
      type: "endTag";
      name: string;
      lowerName: string;
      raw: string;
    };

export interface SnapshotSanitizeOptions {
  /** Override the default strict CSP injected into `<head>`. */
  csp?: string;
  /** Optional extra CSS injected at the end of `<head>` (e.g. reader theme overrides). */
  extraCss?: string;
}

export interface SnapshotSanitizeResult {
  html: string;
  title: string | null;
  canonicalUrl: string | null;
  strippedScripts: number;
  strippedHandlers: number;
  blockedUrls: number;
}

export interface DecodedSnapshot {
  html: string;
  charset: string;
}

const RAW_TEXT_TAGS = new Set(["script", "style", "textarea", "title", "xmp"]);

/** Elements dropped along with their entire subtree. */
const DROP_SUBTREE_TAGS = new Set([
  "script",
  "iframe",
  "frame",
  "frameset",
  "object",
  "embed",
  "applet",
]);

/** Standalone void/container tags dropped without dropping children (e.g. `<base>`). */
const DROP_TAG_ONLY = new Set(["base"]);

const URL_ATTRS = new Set([
  "href",
  "src",
  "xlink:href",
  "action",
  "formaction",
  "poster",
  "data",
  "background",
  "cite",
]);

const NAV_URL_TAGS = new Set(["a", "area", "form", "button", "input"]);

const SAFE_DATA_MIME_RE =
  /^data:(?:image\/(?:png|jpeg|jpg|gif|webp|avif|bmp|x-icon|vnd\.microsoft\.icon|svg\+xml)|font\/[a-z0-9.+-]+|application\/(?:font-[a-z0-9.+-]+|vnd\.ms-fontobject|x-font-[a-z0-9.+-]+)|text\/css|audio\/[a-z0-9.+-]+|video\/[a-z0-9.+-]+)\s*[;,]/i;

const NAMED_ENTITIES: Record<string, string> = {
  amp: "&",
  lt: "<",
  gt: ">",
  quot: '"',
  apos: "'",
  nbsp: "\u00a0",
  colon: ":",
  tab: "\t",
  newline: "\n",
};

/** Decodes common HTML/XML named and numeric character references. */
export function decodeHtmlEntities(input: string): string {
  if (!input.includes("&")) return input;
  return input.replace(/&(#x[0-9a-fA-F]+|#[0-9]+|[a-zA-Z][a-zA-Z0-9]+);?/g, (match, body: string) => {
    if (body.startsWith("#x") || body.startsWith("#X")) {
      const code = Number.parseInt(body.slice(2), 16);
      if (Number.isFinite(code) && code >= 0 && code <= 0x10ffff) {
        try {
          return String.fromCodePoint(code);
        } catch {
          return match;
        }
      }
      return match;
    }
    if (body.startsWith("#")) {
      const code = Number.parseInt(body.slice(1), 10);
      if (Number.isFinite(code) && code >= 0 && code <= 0x10ffff) {
        try {
          return String.fromCodePoint(code);
        } catch {
          return match;
        }
      }
      return match;
    }
    const named = NAMED_ENTITIES[body.toLowerCase()];
    return named !== undefined ? named : match;
  });
}

/** Escapes text for safe inclusion inside an HTML double-quoted attribute value. */
export function escapeHtmlAttr(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

/** Escapes text for safe inclusion inside HTML text nodes. */
export function escapeHtmlText(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

/**
 * Checks whether a URL is safe for the given tag/attribute context.
 * Strips ASCII control characters and decodes HTML entities before inspecting the scheme.
 */
export function isSafeUrl(rawUrl: string, tagName: string, attrName: string): boolean {
  const decoded = decodeHtmlEntities(rawUrl);
  // Strip ASCII whitespace and control characters (browsers ignore these inside schemes).
  const compact = decoded.replace(/[\u0000-\u0020]+/g, "");
  if (compact.length === 0) return true;

  // Fragment-only or relative URLs (no scheme before `/`, `?`, `#`)
  const schemeMatch = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(compact);
  if (!schemeMatch) {
    // Disallow protocol-relative URLs on navigation? They are safe as http/https in snapshots,
    // and CSP blocks any disallowed fetches anyway.
    return true;
  }

  const scheme = schemeMatch[1].toLowerCase();
  if (scheme === "http" || scheme === "https" || scheme === "mailto" || scheme === "tel") {
    return true;
  }
  if (scheme === "blob") {
    return !NAV_URL_TAGS.has(tagName);
  }
  if (scheme === "data") {
    if (NAV_URL_TAGS.has(tagName) || attrName === "action" || attrName === "formaction") {
      return false;
    }
    return SAFE_DATA_MIME_RE.test(compact);
  }
  // Reject javascript:, vbscript:, file:, chrome:, chrome-extension:, etc.
  return false;
}

/** Sanitizes a `srcset` attribute by dropping any candidate with an unsafe URL. */
function sanitizeSrcset(rawSrcset: string, tagName: string): { value: string; blocked: number } {
  const parts = rawSrcset.split(",");
  const kept: string[] = [];
  let blocked = 0;

  // Careful with `data:image/png;base64,AAAA 1x` which contains a comma inside the data URI.
  const entries: string[] = [];
  for (let i = 0; i < parts.length; i++) {
    const piece = parts[i];
    if (
      entries.length > 0 &&
      /^\s*data:[^,]*$/i.test(entries[entries.length - 1])
    ) {
      entries[entries.length - 1] += "," + piece;
    } else {
      entries.push(piece);
    }
  }

  for (const entry of entries) {
    const trimmed = entry.trim();
    if (!trimmed) continue;
    const spaceIdx = trimmed.search(/\s/);
    const urlPart = spaceIdx === -1 ? trimmed : trimmed.slice(0, spaceIdx);
    if (isSafeUrl(urlPart, tagName, "srcset")) {
      kept.push(trimmed);
    } else {
      blocked++;
    }
  }
  return { value: kept.join(", "), blocked };
}

/** Strips legacy CSS script-execution vectors (`expression()`, `javascript:` URLs, unsafe `@import`). */
export function sanitizeCssText(css: string): string {
  let out = css;
  // Remove CSS expressions (legacy IE) and XBL bindings
  out = out.replace(/expression\s*\([^)]*\)/gi, "none");
  out = out.replace(/(?:-moz-binding|behavior)\s*:[^;{}]+/gi, "");
  // Neutralize javascript:/vbscript:/data:text/html inside url(...)
  out = out.replace(
    /url\(\s*(['"]?)([\s\S]*?)\1\s*\)/gi,
    (match, _quote: string, inner: string) => {
      const compact = inner.replace(/[\u0000-\u0020]+/g, "");
      if (/^(?:javascript|vbscript|livescript|mocha|file|chrome|chrome-extension):/i.test(compact)) {
        return "url()";
      }
      if (/^data:\s*(?:text\/html|application\/xhtml)/i.test(compact)) {
        return "url()";
      }
      return match;
    },
  );
  // Strip @import rules that reference javascript:/vbscript:
  out = out.replace(
    /@import\s+(?:url\(\s*)?(['"]?)\s*(?:javascript|vbscript):[^;]*;?/gi,
    "",
  );
  return out;
}

function isAsciiAlpha(code: number): boolean {
  return (code >= 65 && code <= 90) || (code >= 97 && code <= 122);
}

function isTagNameChar(code: number): boolean {
  return (
    isAsciiAlpha(code) ||
    (code >= 48 && code <= 57) ||
    code === 45 || // -
    code === 58 || // :
    code === 95 || // _
    code === 46 // .
  );
}

function isWhitespace(code: number): boolean {
  return code === 32 || code === 9 || code === 10 || code === 13 || code === 12;
}

/**
 * Parses attributes inside a start tag starting at `pos` until `>` or `/>`.
 */
function parseTagAttributes(
  input: string,
  startPos: number,
): { attrs: HtmlAttribute[]; selfClosing: boolean; endPos: number } {
  const len = input.length;
  let pos = startPos;
  const attrs: HtmlAttribute[] = [];
  let selfClosing = false;

  while (pos < len) {
    // Skip whitespace and stray slashes between attributes (`<img/onerror=1>`)
    while (pos < len && isWhitespace(input.charCodeAt(pos))) {
      pos++;
    }
    if (pos >= len) break;

    const ch = input.charCodeAt(pos);
    if (ch === 62) {
      // '>'
      return { attrs, selfClosing, endPos: pos + 1 };
    }
    if (ch === 47) {
      // '/'
      if (pos + 1 < len && input.charCodeAt(pos + 1) === 62) {
        selfClosing = true;
        return { attrs, selfClosing, endPos: pos + 2 };
      }
      // Stray '/' separator inside tag (e.g. `<img/onerror=alert(1)>`)
      pos++;
      continue;
    }

    // Read attribute name
    const nameStart = pos;
    while (pos < len) {
      const c = input.charCodeAt(pos);
      if (isWhitespace(c) || c === 61 || c === 62 || c === 47) break;
      pos++;
    }
    const name = input.slice(nameStart, pos);
    if (!name) {
      pos++;
      continue;
    }

    while (pos < len && isWhitespace(input.charCodeAt(pos))) {
      pos++;
    }

    let value = "";
    let hasValue = false;
    if (pos < len && input.charCodeAt(pos) === 61) {
      // '='
      hasValue = true;
      pos++;
      while (pos < len && isWhitespace(input.charCodeAt(pos))) {
        pos++;
      }
      if (pos < len) {
        const quote = input.charCodeAt(pos);
        if (quote === 34 || quote === 39) {
          // '"' or "'"
          pos++;
          const valStart = pos;
          const closeIdx = input.indexOf(String.fromCharCode(quote), pos);
          if (closeIdx === -1) {
            value = input.slice(valStart);
            pos = len;
          } else {
            value = input.slice(valStart, closeIdx);
            pos = closeIdx + 1;
          }
        } else {
          const valStart = pos;
          while (pos < len) {
            const c = input.charCodeAt(pos);
            if (isWhitespace(c) || c === 62) break;
            pos++;
          }
          value = input.slice(valStart, pos);
        }
      }
    }

    attrs.push({ name, value: hasValue ? decodeHtmlEntities(value) : "", hasValue });
  }

  return { attrs, selfClosing, endPos: len };
}

/**
 * Clean-room lexical tokenizer for HTML/XHTML documents.
 * Correctly handles quoted `>` inside attributes, comments, CDATA, processing
 * instructions, raw-text elements (`<script>`, `<style>`), and `<tag/attr=...>` quirks.
 */
export function tokenizeHtml(input: string): HtmlToken[] {
  const tokens: HtmlToken[] = [];
  const len = input.length;
  let pos = 0;

  while (pos < len) {
    const lt = input.indexOf("<", pos);
    if (lt === -1) {
      if (pos < len) {
        tokens.push({ type: "text", raw: input.slice(pos) });
      }
      break;
    }
    if (lt > pos) {
      tokens.push({ type: "text", raw: input.slice(pos, lt) });
    }

    // Comment <!-- ... -->
    if (input.startsWith("<!--", lt)) {
      const close = input.indexOf("-->", lt + 4);
      const end = close === -1 ? len : close + 3;
      tokens.push({ type: "comment", raw: input.slice(lt, end) });
      pos = end;
      continue;
    }

    // CDATA <![CDATA[ ... ]]>
    if (input.startsWith("<![CDATA[", lt)) {
      const close = input.indexOf("]]>", lt + 9);
      const end = close === -1 ? len : close + 3;
      tokens.push({ type: "cdata", raw: input.slice(lt, end) });
      pos = end;
      continue;
    }

    // Processing instruction <? ... ?>
    if (input.startsWith("<?", lt)) {
      const close = input.indexOf("?>", lt + 2);
      const end = close === -1 ? len : close + 2;
      tokens.push({ type: "pi", raw: input.slice(lt, end) });
      pos = end;
      continue;
    }

    // DOCTYPE / declaration <! ... >
    if (input.startsWith("<!", lt)) {
      let cursor = lt + 2;
      let bracketDepth = 0;
      let quote = 0;
      while (cursor < len) {
        const c = input.charCodeAt(cursor);
        if (quote !== 0) {
          if (c === quote) quote = 0;
        } else if (c === 34 || c === 39) {
          quote = c;
        } else if (c === 91) {
          bracketDepth++;
        } else if (c === 93 && bracketDepth > 0) {
          bracketDepth--;
        } else if (c === 62 && bracketDepth === 0) {
          cursor++;
          break;
        }
        cursor++;
      }
      tokens.push({ type: "doctype", raw: input.slice(lt, cursor) });
      pos = cursor;
      continue;
    }

    // End tag </name ...>
    if (input.startsWith("</", lt)) {
      const nameStart = lt + 2;
      if (nameStart < len && isAsciiAlpha(input.charCodeAt(nameStart))) {
        let cursor = nameStart;
        while (cursor < len && isTagNameChar(input.charCodeAt(cursor))) {
          cursor++;
        }
        const name = input.slice(nameStart, cursor);
        const gt = input.indexOf(">", cursor);
        const end = gt === -1 ? len : gt + 1;
        tokens.push({
          type: "endTag",
          name,
          lowerName: name.toLowerCase(),
          raw: input.slice(lt, end),
        });
        pos = end;
        continue;
      }
      // Bogus comment `</ ...>` or stray `</`
      const gt = input.indexOf(">", lt + 2);
      const end = gt === -1 ? len : gt + 1;
      tokens.push({ type: "comment", raw: input.slice(lt, end) });
      pos = end;
      continue;
    }

    // Start tag <name ...>
    const nameStart = lt + 1;
    if (nameStart < len && isAsciiAlpha(input.charCodeAt(nameStart))) {
      let cursor = nameStart;
      while (cursor < len && isTagNameChar(input.charCodeAt(cursor))) {
        cursor++;
      }
      const name = input.slice(nameStart, cursor);
      const lowerName = name.toLowerCase();
      const { attrs, selfClosing, endPos } = parseTagAttributes(input, cursor);
      tokens.push({
        type: "startTag",
        name,
        lowerName,
        attrs,
        selfClosing,
        raw: input.slice(lt, endPos),
      });
      pos = endPos;

      // For raw-text elements (e.g. `<script>`, `<style>`), scan directly to matching `</name`
      // unless self-closing (`<script src="x.js"/>`).
      if (!selfClosing && RAW_TEXT_TAGS.has(lowerName)) {
        const closeRe = new RegExp(`</${lowerName}(?=[\\s/>])`, "gi");
        closeRe.lastIndex = pos;
        const match = closeRe.exec(input);
        if (!match) {
          if (pos < len) {
            tokens.push({ type: "text", raw: input.slice(pos) });
          }
          pos = len;
        } else {
          if (match.index > pos) {
            tokens.push({ type: "text", raw: input.slice(pos, match.index) });
          }
          const gt = input.indexOf(">", match.index + 2 + lowerName.length);
          const closeEnd = gt === -1 ? len : gt + 1;
          tokens.push({
            type: "endTag",
            name: input.slice(match.index + 2, match.index + 2 + lowerName.length),
            lowerName,
            raw: input.slice(match.index, closeEnd),
          });
          pos = closeEnd;
        }
      }
      continue;
    }

    // Literal '<' in text
    tokens.push({ type: "text", raw: "<" });
    pos = lt + 1;
  }

  return tokens;
}

/** Reconstructs an HTML start tag string from its name and attributes. */
export function serializeStartTag(
  name: string,
  attrs: HtmlAttribute[],
  selfClosing: boolean,
): string {
  let out = `<${name}`;
  for (const attr of attrs) {
    if (attr.hasValue) {
      out += ` ${attr.name}="${escapeHtmlAttr(attr.value)}"`;
    } else {
      out += ` ${attr.name}`;
    }
  }
  out += selfClosing ? " />" : ">";
  return out;
}

/**
 * Detects character encoding from BOM, HTTP `Content-Type` header, or `<meta>` charset
 * declarations in the first 4 KiB, and decodes the snapshot bytes to a JS string.
 */
export function decodeSnapshotBytes(
  bytes: Uint8Array,
  contentTypeHeader?: string | null,
): DecodedSnapshot {
  let charset: string | null = null;

  // 1. BOM detection
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    charset = "utf-8";
  } else if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) {
    charset = "utf-16le";
  } else if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) {
    charset = "utf-16be";
  }

  // 2. Content-Type header charset
  if (!charset && contentTypeHeader) {
    const m = /charset\s*=\s*["']?([a-zA-Z0-9._-]+)/i.exec(contentTypeHeader);
    if (m) charset = m[1].toLowerCase();
  }

  // 3. HTML `<meta>` prescan (first 4096 bytes as Latin-1)
  if (!charset) {
    const headLen = Math.min(bytes.length, 4096);
    let headAscii = "";
    for (let i = 0; i < headLen; i++) {
      headAscii += String.fromCharCode(bytes[i]);
    }
    const stripped = headAscii.replace(/<!--[\s\S]*?-->/g, "");
    const metaCharset = /<meta\b[^>]*\bcharset\s*=\s*["']?\s*([a-zA-Z0-9._-]+)/i.exec(stripped);
    if (metaCharset) {
      charset = metaCharset[1].toLowerCase();
    } else {
      const httpEquiv =
        /<meta\b[^>]*http-equiv\s*=\s*["']?content-type["']?[^>]*content\s*=\s*["'][^"']*charset\s*=\s*([a-zA-Z0-9._-]+)/i.exec(
          stripped,
        );
      if (httpEquiv) {
        charset = httpEquiv[1].toLowerCase();
      }
    }
  }

  const chosen = charset || "utf-8";
  try {
    const html = new TextDecoder(chosen, { fatal: false }).decode(bytes);
    return { html, charset: chosen };
  } catch {
    const html = new TextDecoder("utf-8", { fatal: false }).decode(bytes);
    return { html, charset: "utf-8" };
  }
}

/**
 * Sanitizes an archived HTML web snapshot for safe rendering inside
 * `<iframe sandbox="allow-same-origin">`.
 *
 * - Strips `<script>`, `<iframe>`, `<object>`, `<embed>`, `<applet>`, `<base>`
 * - Strips `<meta http-equiv="refresh">` and existing CSP `<meta>` tags
 * - Keeps `<noscript>` content while sanitizing everything inside it
 * - Strips all `on*` event handler attributes and `srcdoc`
 * - Neutralizes `javascript:`, `vbscript:`, and unsafe `data:` URLs (including entity-obfuscated ones)
 * - Injects a strict Content-Security-Policy `<meta>` tag in `<head>`
 */
export function sanitizeSnapshotHtml(
  rawHtml: string,
  options: SnapshotSanitizeOptions = {},
): SnapshotSanitizeResult {
  const csp = options.csp ?? SNAPSHOT_CSP;
  const tokens = tokenizeHtml(rawHtml);

  const out: string[] = [];
  let strippedScripts = 0;
  let strippedHandlers = 0;
  let blockedUrls = 0;
  let title: string | null = null;
  let canonicalUrl: string | null = null;

  let dropTagName: string | null = null;
  let dropDepth = 0;
  let inStyle = false;
  let inTitle = false;
  let titleBuffer = "";
  let cspInjected = false;
  let hasHead = false;
  let hasHtml = false;
  let hasDoctype = false;

  const cspMetaTag = `<meta http-equiv="Content-Security-Policy" content="${escapeHtmlAttr(csp)}">`;
  const extraStyleTag = options.extraCss
    ? `<style data-zinc-reader-style="1">${options.extraCss}</style>`
    : "";

  for (const token of tokens) {
    // Handle skipping inside dropped subtrees (`<script>`, `<iframe>`, etc.)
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

    if (token.type === "doctype") {
      hasDoctype = true;
      out.push(token.raw);
      continue;
    }

    if (token.type === "comment" || token.type === "cdata" || token.type === "pi") {
      // Drop XML processing instructions inside HTML snapshots; keep harmless comments.
      if (token.type === "comment") {
        out.push(token.raw);
      }
      continue;
    }

    if (token.type === "text") {
      if (inTitle) {
        titleBuffer += token.raw;
        out.push(token.raw);
      } else if (inStyle) {
        out.push(sanitizeCssText(token.raw));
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
        const decodedTitle = decodeHtmlEntities(titleBuffer).trim();
        if (decodedTitle && title === null) {
          title = decodedTitle;
        }
      } else if (token.lowerName === "head" && extraStyleTag) {
        out.push(extraStyleTag);
      }
      out.push(token.raw);
      continue;
    }

    // Start tag handling
    const tag = token.lowerName;

    if (DROP_SUBTREE_TAGS.has(tag)) {
      if (tag === "script") strippedScripts++;
      if (!token.selfClosing) {
        dropTagName = tag;
        dropDepth = 1;
      }
      continue;
    }

    if (DROP_TAG_ONLY.has(tag)) {
      continue;
    }

    // Filter dangerous `<meta>` directives (`refresh`, `content-security-policy`, `set-cookie`)
    if (tag === "meta") {
      const httpEquivAttr = token.attrs.find((a) => a.name.toLowerCase() === "http-equiv");
      if (httpEquivAttr) {
        const equiv = decodeHtmlEntities(httpEquivAttr.value).trim().toLowerCase();
        if (
          equiv === "refresh" ||
          equiv === "content-security-policy" ||
          equiv === "content-security-policy-report-only" ||
          equiv === "set-cookie"
        ) {
          blockedUrls++;
          continue;
        }
      }
    }

    // Capture canonical URL from `<link rel="canonical" href="...">`
    if (tag === "link") {
      const rel = token.attrs.find((a) => a.name.toLowerCase() === "rel")?.value.toLowerCase();
      const href = token.attrs.find((a) => a.name.toLowerCase() === "href")?.value;
      if (rel === "canonical" && href && canonicalUrl === null) {
        const decoded = decodeHtmlEntities(href).trim();
        if (/^https?:\/\//i.test(decoded)) {
          canonicalUrl = decoded;
        }
      }
    }

    // Sanitize attributes
    const cleanAttrs: HtmlAttribute[] = [];
    let hasExternalAnchor = false;
    let hasTarget = false;
    let hasRel = false;

    for (const attr of token.attrs) {
      const lowerAttr = attr.name.toLowerCase();

      // Strip all inline event handlers (`on*`) and `srcdoc`
      if (/^on[a-z0-9_-]*$/i.test(lowerAttr) || lowerAttr === "srcdoc") {
        strippedHandlers++;
        continue;
      }

      if (lowerAttr === "style" && attr.hasValue) {
        cleanAttrs.push({
          name: attr.name,
          value: sanitizeCssText(attr.value),
          hasValue: true,
        });
        continue;
      }

      if (lowerAttr === "srcset" && attr.hasValue) {
        const res = sanitizeSrcset(attr.value, tag);
        blockedUrls += res.blocked;
        if (res.value.length > 0) {
          cleanAttrs.push({ name: attr.name, value: res.value, hasValue: true });
        }
        continue;
      }

      if (URL_ATTRS.has(lowerAttr) && attr.hasValue) {
        if (!isSafeUrl(attr.value, tag, lowerAttr)) {
          blockedUrls++;
          continue;
        }
        if (tag === "a" && lowerAttr === "href") {
          const decodedHref = decodeHtmlEntities(attr.value).trim();
          if (/^https?:\/\//i.test(decodedHref)) {
            hasExternalAnchor = true;
          }
        }
      }

      if (lowerAttr === "target") hasTarget = true;
      if (lowerAttr === "rel") hasRel = true;
      cleanAttrs.push(attr);
    }

    if (hasExternalAnchor) {
      if (!hasTarget) {
        cleanAttrs.push({ name: "target", value: "_blank", hasValue: true });
      }
      if (!hasRel) {
        cleanAttrs.push({ name: "rel", value: "noopener noreferrer", hasValue: true });
      }
    }

    if (tag === "html") hasHtml = true;
    if (tag === "style" && !token.selfClosing) inStyle = true;
    if (tag === "title" && !token.selfClosing) {
      inTitle = true;
      titleBuffer = "";
    }

    out.push(serializeStartTag(token.name, cleanAttrs, token.selfClosing));

    if (tag === "head" && !token.selfClosing) {
      hasHead = true;
      if (!cspInjected) {
        out.push("\n", cspMetaTag);
        cspInjected = true;
      }
    }
  }

  let html = out.join("");

  // Ensure a strict CSP `<meta>` tag is ALWAYS present even for fragments without `<head>`.
  if (!cspInjected) {
    const headBlock = `<head>${cspMetaTag}${extraStyleTag}</head>`;
    if (hasHtml) {
      html = html.replace(/<html\b[^>]*>/i, (m) => `${m}\n${headBlock}\n`);
    } else {
      const prefix = hasDoctype ? "" : "<!DOCTYPE html>\n";
      html = `${prefix}<html>${headBlock}<body>${html}</body></html>`;
    }
  } else if (!hasHead && extraStyleTag) {
    html = html.replace(/<\/head>/i, `${extraStyleTag}</head>`);
  }

  return {
    html,
    title,
    canonicalUrl,
    strippedScripts,
    strippedHandlers,
    blockedUrls,
  };
}

/**
 * Mounts sanitized HTML into an `<iframe>` using `sandbox="allow-same-origin"` (no scripts)
 * and `srcdoc`.
 */
export function mountSnapshotIframe(iframe: HTMLIFrameElement, sanitizedHtml: string): void {
  iframe.setAttribute("sandbox", "allow-same-origin");
  iframe.removeAttribute("src");
  iframe.srcdoc = sanitizedHtml;
}

// SPDX-License-Identifier: MIT OR Apache-2.0
// Unit tests for the clean-room Zinc extension reader (ZIP, EPUB 2/3, HTML Snapshot, UI helpers).

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";

import { EPUB_CHAPTER_CSP, EpubError, parseEpub } from "../reader/epub";
import {
  buildEpubThemeCss,
  buildSnapshotOverrideCss,
  detectAttachmentKind,
  extractFilenameFromDisposition,
  formatFileSize,
  parseAttachmentParams,
} from "../reader/reader";
import {
  SNAPSHOT_CSP,
  decodeSnapshotBytes,
  sanitizeSnapshotHtml,
} from "../reader/snapshot";
import {
  ZipError,
  ZipPathError,
  crc32,
  normalizeZipPath,
  readZip,
  resolveZipRelativePath,
} from "../reader/zip";

// ---------------------------------------------------------------------------
// Synthetic ZIP Builder (clean-room test helper supporting Store + Deflate)
// ---------------------------------------------------------------------------

interface ZipBuildEntry {
  name: string;
  data: string | Uint8Array;
  compress?: boolean;
  corruptCrc?: boolean;
}

async function deflateRawBytes(raw: Uint8Array): Promise<Uint8Array> {
  const cs = new CompressionStream("deflate-raw");
  const writer = cs.writable.getWriter();
  const writePromise = writer
    .write(raw as Uint8Array<ArrayBuffer>)
    .then(() => writer.close());
  const reader = cs.readable.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  while (true) {
    const { value, done } = await reader.read();
    if (done) break;
    if (value) {
      chunks.push(value);
      total += value.byteLength;
    }
  }
  await writePromise;
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.byteLength;
  }
  return out;
}

async function buildZip(entries: ZipBuildEntry[], archiveComment = ""): Promise<Uint8Array> {
  const enc = new TextEncoder();
  const localParts: Uint8Array[] = [];
  const cdParts: Uint8Array[] = [];
  let offset = 0;

  for (const entry of entries) {
    const nameBytes = enc.encode(entry.name);
    const uncompressed =
      typeof entry.data === "string" ? enc.encode(entry.data) : entry.data;
    const method = entry.compress ? 8 : 0;
    const payload = entry.compress ? await deflateRawBytes(uncompressed) : uncompressed;
    const checksum = entry.corruptCrc ? (crc32(uncompressed) ^ 0xffffffff) >>> 0 : crc32(uncompressed);

    // Local File Header (30 bytes + name)
    const lfh = new Uint8Array(30 + nameBytes.length);
    const lfhView = new DataView(lfh.buffer);
    lfhView.setUint32(0, 0x04034b50, true);
    lfhView.setUint16(4, 20, true); // version needed
    lfhView.setUint16(6, 1 << 11, true); // UTF-8 flag
    lfhView.setUint16(8, method, true);
    lfhView.setUint32(14, checksum, true);
    lfhView.setUint32(18, payload.length, true);
    lfhView.setUint32(22, uncompressed.length, true);
    lfhView.setUint16(26, nameBytes.length, true);
    lfhView.setUint16(28, 0, true);
    lfh.set(nameBytes, 30);

    // Central Directory Header (46 bytes + name)
    const cdh = new Uint8Array(46 + nameBytes.length);
    const cdhView = new DataView(cdh.buffer);
    cdhView.setUint32(0, 0x02014b50, true);
    cdhView.setUint16(4, 20, true); // version made by
    cdhView.setUint16(6, 20, true); // version needed
    cdhView.setUint16(8, 1 << 11, true); // UTF-8 flag
    cdhView.setUint16(10, method, true);
    cdhView.setUint32(16, checksum, true);
    cdhView.setUint32(20, payload.length, true);
    cdhView.setUint32(24, uncompressed.length, true);
    cdhView.setUint16(28, nameBytes.length, true);
    cdhView.setUint16(30, 0, true);
    cdhView.setUint16(32, 0, true);
    cdhView.setUint32(42, offset, true);
    cdh.set(nameBytes, 46);

    localParts.push(lfh, payload);
    cdParts.push(cdh);
    offset += lfh.length + payload.length;
  }

  const cdSize = cdParts.reduce((sum, p) => sum + p.length, 0);
  const commentBytes = enc.encode(archiveComment);

  // End of Central Directory (22 bytes + comment)
  const eocd = new Uint8Array(22 + commentBytes.length);
  const eocdView = new DataView(eocd.buffer);
  eocdView.setUint32(0, 0x06054b50, true);
  eocdView.setUint16(8, entries.length, true);
  eocdView.setUint16(10, entries.length, true);
  eocdView.setUint32(12, cdSize, true);
  eocdView.setUint32(16, offset, true);
  eocdView.setUint16(20, commentBytes.length, true);
  eocd.set(commentBytes, 22);

  const totalSize = offset + cdSize + eocd.length;
  const result = new Uint8Array(totalSize);
  let cursor = 0;
  for (const part of [...localParts, ...cdParts, eocd]) {
    result.set(part, cursor);
    cursor += part.length;
  }
  return result;
}

// ---------------------------------------------------------------------------
// 1. Clean-Room ZIP Reader Tests
// ---------------------------------------------------------------------------

describe("zip.ts — clean-room ZIP archive reader", () => {
  test("reads both Stored (method 0) and Deflate (method 8) entries with UTF-8 names and EOCD comment", async () => {
    const repeatedText = "Zinc clean-room reader compression test. ".repeat(40);
    const zipBytes = await buildZip(
      [
        { name: "mimetype", data: "application/epub+zip", compress: false },
        { name: "docs/café-notes.txt", data: repeatedText, compress: true },
        { name: "bin/tiny.bin", data: new Uint8Array([0, 1, 2, 254, 255]), compress: true },
      ],
      "Synthetic test archive comment",
    );

    const archive = readZip(zipBytes);
    expect(archive.list()).toEqual(["mimetype", "docs/café-notes.txt", "bin/tiny.bin"]);
    expect(archive.has("mimetype")).toBe(true);
    expect(archive.has("./docs/café-notes.txt")).toBe(true);
    expect(archive.has("missing.txt")).toBe(false);

    expect(await archive.readText("mimetype")).toBe("application/epub+zip");
    expect(await archive.readText("docs/café-notes.txt")).toBe(repeatedText);
    expect(Array.from(await archive.readBytes("bin/tiny.bin"))).toEqual([0, 1, 2, 254, 255]);
  });

  test("normalizes relative paths and rejects traversal / absolute / drive / NUL paths", () => {
    expect(normalizeZipPath("OEBPS//text/./ch1.xhtml")).toBe("OEBPS/text/ch1.xhtml");
    expect(normalizeZipPath("OEBPS\\styles\\main.css")).toBe("OEBPS/styles/main.css");

    expect(() => normalizeZipPath("../secret.txt")).toThrow(ZipPathError);
    expect(() => normalizeZipPath("OEBPS/../../secret.txt")).toThrow(ZipPathError);
    expect(() => normalizeZipPath("/etc/passwd")).toThrow(ZipPathError);
    expect(() => normalizeZipPath("C:\\Windows\\win.ini")).toThrow(ZipPathError);
    expect(() => normalizeZipPath("bad\0name.txt")).toThrow(ZipPathError);
    expect(() => normalizeZipPath("")).toThrow(ZipPathError);

    expect(resolveZipRelativePath("OEBPS/text/ch1.xhtml", "../images/cover.png")).toBe(
      "OEBPS/images/cover.png",
    );
    expect(resolveZipRelativePath("OEBPS/text/ch1.xhtml", "./ch2.xhtml")).toBe(
      "OEBPS/text/ch2.xhtml",
    );
    expect(() => resolveZipRelativePath("OEBPS/text/ch1.xhtml", "../../../etc/passwd")).toThrow(
      ZipPathError,
    );
  });

  test("rejects malicious ZIP archive containing path traversal entry", async () => {
    const evilZip = await buildZip([{ name: "../escape.txt", data: "nope" }]);
    expect(() => readZip(evilZip)).toThrow(ZipPathError);

    const absZip = await buildZip([{ name: "/etc/passwd", data: "nope" }]);
    expect(() => readZip(absZip)).toThrow(ZipPathError);
  });

  test("detects corrupt CRC-32 checksum and non-ZIP input", async () => {
    const corrupt = await buildZip([{ name: "a.txt", data: "hello", corruptCrc: true }]);
    const archive = readZip(corrupt);
    await expect(archive.readText("a.txt")).rejects.toThrow(ZipError);

    expect(() => readZip(new Uint8Array([1, 2, 3, 4]))).toThrow(ZipError);
  });
});

// ---------------------------------------------------------------------------
// 2. Clean-Room EPUB 3 & EPUB 2 Parser Tests
// ---------------------------------------------------------------------------

const TINY_PNG = new Uint8Array([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d,
]);

describe("epub.ts — EPUB 3 & EPUB 2 parser and safe chapter renderer", () => {
  test("parses EPUB 3 package, nested Nav TOC, spine order, assets, CSS url(), and strips XSS", async () => {
    const containerXml = `<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/package.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>`;

    const opfXml = `<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Clean Room Reading &amp; Craft</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:creator>Grace Hopper</dc:creator>
    <dc:language>en</dc:language>
    <dc:identifier id="uid">urn:isbn:9780000000001</dc:identifier>
    <dc:publisher>Zinc Press</dc:publisher>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="cover" href="images/cover.png" media-type="image/png" properties="cover-image"/>
    <item id="bg" href="images/paper.png" media-type="image/png"/>
    <item id="diagram" href="images/diagram.svg" media-type="image/svg+xml"/>
    <item id="css" href="styles/book.css" media-type="text/css"/>
    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine page-progression-direction="ltr">
    <itemref idref="ch1"/>
    <itemref idref="ch2" linear="no"/>
  </spine>
</package>`;

    const navXhtml = `<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
  <head><title>Table of Contents</title></head>
  <body>
    <nav epub:type="toc">
      <ol>
        <li>
          <a href="text/ch1.xhtml">Chapter 1: Foundations</a>
          <ol>
            <li><a href="text/ch1.xhtml#sec-1">1.1 Quiet Paper</a></li>
          </ol>
        </li>
        <li><a href="text/ch2.xhtml#appendix">Appendix A</a></li>
      </ol>
    </nav>
  </body>
</html>`;

    const bookCss = `body { background-image: url('../images/paper.png'); color: #222; }`;

    const ch1Xhtml = `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:xlink="http://www.w3.org/1999/xlink">
  <head>
    <title>Chapter 1</title>
    <link rel="stylesheet" href="../styles/book.css" />
    <script>window.pwned = true;</script>
    <script src="../evil.js" />
  </head>
  <body onload="alert(1)">
    <a id="sec-1" />
    <h1 onclick="steal()">Foundations</h1>
    <img src="../images/cover.png" onerror="alert(2)" alt="Cover" />
    <svg><image xlink:href="../images/diagram.svg" /></svg>
    <p>See <a href="ch2.xhtml#appendix">Appendix</a> or <a href="https://example.org">External</a> or <a href="javascript:alert(3)">Bad</a>.</p>
  </body>
</html>`;

    const ch2Xhtml = `<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Appendix</title></head>
  <body><h2 id="appendix">Appendix A</h2><p>Notes.</p></body>
</html>`;

    const epubBytes = await buildZip([
      { name: "mimetype", data: "application/epub+zip", compress: false },
      { name: "META-INF/container.xml", data: containerXml, compress: true },
      { name: "OEBPS/package.opf", data: opfXml, compress: true },
      { name: "OEBPS/nav.xhtml", data: navXhtml, compress: true },
      { name: "OEBPS/images/cover.png", data: TINY_PNG, compress: false },
      { name: "OEBPS/images/paper.png", data: TINY_PNG, compress: false },
      {
        name: "OEBPS/images/diagram.svg",
        data: '<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"/></svg>',
        compress: true,
      },
      { name: "OEBPS/styles/book.css", data: bookCss, compress: true },
      { name: "OEBPS/text/ch1.xhtml", data: ch1Xhtml, compress: true },
      { name: "OEBPS/text/ch2.xhtml", data: ch2Xhtml, compress: true },
    ]);

    const book = await parseEpub(epubBytes);
    expect(book.version).toBe("3.0");
    expect(book.opfPath).toBe("OEBPS/package.opf");
    expect(book.metadata.title).toBe("Clean Room Reading & Craft");
    expect(book.metadata.creators).toEqual(["Ada Lovelace", "Grace Hopper"]);
    expect(book.metadata.language).toBe("en");
    expect(book.metadata.publisher).toBe("Zinc Press");
    expect(book.coverHref).toBe("OEBPS/images/cover.png");
    expect(book.pageProgressionDirection).toBe("ltr");

    // Spine ordering
    expect(book.spine.map((s) => s.href)).toEqual([
      "OEBPS/text/ch1.xhtml",
      "OEBPS/text/ch2.xhtml",
    ]);
    expect(book.spine[0].linear).toBe(true);
    expect(book.spine[1].linear).toBe(false);
    expect(book.spine[0].title).toBe("Chapter 1: Foundations");

    // Nested TOC extraction
    expect(book.toc).toHaveLength(2);
    expect(book.toc[0].label).toBe("Chapter 1: Foundations");
    expect(book.toc[0].spineIndex).toBe(0);
    expect(book.toc[0].children).toHaveLength(1);
    expect(book.toc[0].children[0].label).toBe("1.1 Quiet Paper");
    expect(book.toc[0].children[0].fragment).toBe("sec-1");
    expect(book.toc[1].label).toBe("Appendix A");
    expect(book.toc[1].spineIndex).toBe(1);
    expect(book.toc[1].fragment).toBe("appendix");

    // Render chapter 0 with data URIs for deterministic assertion
    const rendered = await book.renderChapter(0, { urlMode: "data" });
    expect(rendered.title).toBe("Chapter 1: Foundations");
    expect(rendered.html).toContain(EPUB_CHAPTER_CSP);
    // Relative assets resolved (including CSS -> nested image!)
    expect(rendered.resolvedAssets).toContain("OEBPS/styles/book.css");
    expect(rendered.resolvedAssets).toContain("OEBPS/images/paper.png");
    expect(rendered.resolvedAssets).toContain("OEBPS/images/cover.png");
    expect(rendered.resolvedAssets).toContain("OEBPS/images/diagram.svg");
    expect(rendered.html).toContain("data:text/css;base64,");
    expect(rendered.html).toContain("data:image/png;base64,");
    expect(rendered.html).toContain("data:image/svg+xml;base64,");

    // Verify CSS blob/data URI itself contains the rewritten `data:image/png;base64,` background!
    const cssDataMatch = /data:text\/css;base64,([A-Za-z0-9+/=]+)/.exec(rendered.html);
    expect(cssDataMatch).not.toBeNull();
    const decodedCss = atob(cssDataMatch![1]);
    expect(decodedCss).toContain("data:image/png;base64,");

    // Self-closing `<a id="sec-1" />` expanded so HTML5 srcdoc doesn't break
    expect(rendered.html).toContain('<a id="sec-1"></a>');

    // Internal link rewritten with data attributes, external link gets target=_blank
    expect(rendered.html).toContain('data-zinc-epub-href="OEBPS/text/ch2.xhtml"');
    expect(rendered.html).toContain('data-zinc-epub-fragment="appendix"');
    expect(rendered.html).toContain('href="https://example.org" target="_blank" rel="noopener noreferrer"');

    // XSS stripped completely
    expect(rendered.html).not.toContain("<script");
    expect(rendered.html).not.toContain("pwned");
    expect(rendered.html).not.toContain("onload=");
    expect(rendered.html).not.toContain("onclick=");
    expect(rendered.html).not.toContain("onerror=");
    expect(rendered.html).not.toContain("javascript:");

    // Blob mode also works and tracks blob URLs for cleanup
    const renderedBlob = await book.renderChapter(0, { urlMode: "blob" });
    expect(renderedBlob.blobUrls.length).toBeGreaterThanOrEqual(4);
    expect(renderedBlob.html).toContain("blob:");
    for (const u of renderedBlob.blobUrls) {
      URL.revokeObjectURL(u);
    }
  });

  test("parses EPUB 2 with NCX navMap TOC and meta cover", async () => {
    const containerXml = `<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>`;

    const opfXml = `<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Classic EPUB Two</dc:title>
    <dc:creator>Alan Turing</dc:creator>
    <meta name="cover" content="img-cover"/>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="img-cover" href="cover.jpg" media-type="image/jpeg"/>
    <item id="p1" href="part1.xhtml" media-type="application/xhtml+xml"/>
    <item id="p2" href="part2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="p1"/>
    <itemref idref="p2"/>
  </spine>
</package>`;

    const ncxXml = `<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="np-1" playOrder="1">
      <navLabel><text>Part I: Machines</text></navLabel>
      <content src="part1.xhtml"/>
      <navPoint id="np-1a" playOrder="2">
        <navLabel><text>Section 1.1</text></navLabel>
        <content src="part1.xhtml#s1"/>
      </navPoint>
    </navPoint>
    <navPoint id="np-2" playOrder="3">
      <navLabel><text>Part II: Intelligence</text></navLabel>
      <content src="part2.xhtml"/>
    </navPoint>
  </navMap>
</ncx>`;

    const epub2Bytes = await buildZip([
      { name: "mimetype", data: "application/epub+zip" },
      { name: "META-INF/container.xml", data: containerXml },
      { name: "content.opf", data: opfXml },
      { name: "toc.ncx", data: ncxXml },
      { name: "cover.jpg", data: new Uint8Array([0xff, 0xd8, 0xff, 0xe0]) },
      { name: "part1.xhtml", data: "<html><body><h1 id='s1'>Machines</h1></body></html>" },
      { name: "part2.xhtml", data: "<html><body><h1>Intelligence</h1></body></html>" },
    ]);

    const book = await parseEpub(epub2Bytes);
    expect(book.version).toBe("2.0");
    expect(book.metadata.title).toBe("Classic EPUB Two");
    expect(book.metadata.creators).toEqual(["Alan Turing"]);
    expect(book.coverHref).toBe("cover.jpg");
    expect(book.spine.map((s) => s.title)).toEqual([
      "Part I: Machines",
      "Part II: Intelligence",
    ]);

    expect(book.toc).toHaveLength(2);
    expect(book.toc[0].label).toBe("Part I: Machines");
    expect(book.toc[0].spineIndex).toBe(0);
    expect(book.toc[0].children[0].label).toBe("Section 1.1");
    expect(book.toc[0].children[0].fragment).toBe("s1");
    expect(book.toc[1].label).toBe("Part II: Intelligence");
    expect(book.toc[1].spineIndex).toBe(1);
    expect(book.findSpineIndex("part2.xhtml#top")).toBe(1);
  });

  test("rejects invalid EPUBs (missing container.xml or path-traversal OPF rootfile)", async () => {
    const noContainer = await buildZip([{ name: "hello.txt", data: "hi" }]);
    await expect(parseEpub(noContainer)).rejects.toThrow(EpubError);

    const traversalOpf = await buildZip([
      {
        name: "META-INF/container.xml",
        data: `<container><rootfiles><rootfile full-path="../../etc/passwd"/></rootfiles></container>`,
      },
    ]);
    await expect(parseEpub(traversalOpf)).rejects.toThrow(ZipPathError);
  });
});

// ---------------------------------------------------------------------------
// 3. Clean-Room HTML Web-Snapshot Sanitizer & Charset Decoder Tests
// ---------------------------------------------------------------------------

describe("snapshot.ts — HTML web-snapshot sanitizer & charset decoding", () => {
  test("strips scripts, dangerous tags, event handlers, obfuscated javascript: URLs, and injects strict CSP", () => {
    const malicious = `<!DOCTYPE html>
<html>
<head>
  <title>Archived Article &amp; Notes</title>
  <link rel="canonical" href="https://journal.example/paper/42">
  <meta http-equiv="Content-Security-Policy" content="default-src * 'unsafe-inline' 'unsafe-eval'">
  <meta http-equiv="refresh" content="0;url=https://evil.example">
  <base href="https://evil.example/">
  <style>
    body { background: url(javascript:alert(1)); width: expression(alert(2)); color: #111; }
  </style>
  <script>alert("xss1")</script>
  <SCRIPT type="module" src="https://evil.example/a.js"></SCRIPT>
</head>
<body onload="alert('xss2')">
  <article>
    <h1 onclick="alert('xss3')">Safe Heading</h1>
    <img src="data:image/png;base64,iVBORw0KGgo=" alt="Safe Inline Image">
    <img/onerror=alert('slash-bypass') src="https://cdn.example/pic.jpg">
    <a href="javascript:alert('js-url')">Click</a>
    <a href="  java&#x09;script:alert('entity-tab')">Entity Bypass</a>
    <a href="&#106;avascript:alert('decimal-entity')">Decimal Bypass</a>
    <a href="data:text/html,<script>alert(1)</script>">Data HTML</a>
    <a href="https://example.org/ref">Legitimate Link</a>
    <iframe srcdoc="<script>alert('frame')</script>"></iframe>
    <object data="https://evil.example/plugin.swf"></object>
    <noscript>
      <img src="https://cdn.example/fallback.png" onerror="alert('ns-xss')" alt="Fallback">
      <script>alert('ns-script')</script>
    </noscript>
  </article>
</body>
</html>`;

    const res = sanitizeSnapshotHtml(malicious);
    expect(res.title).toBe("Archived Article & Notes");
    expect(res.canonicalUrl).toBe("https://journal.example/paper/42");
    expect(res.strippedScripts).toBeGreaterThanOrEqual(3);
    expect(res.strippedHandlers).toBeGreaterThanOrEqual(4);
    expect(res.blockedUrls).toBeGreaterThanOrEqual(4);

    // Strict CSP injected, attacker CSP & meta refresh removed
    expect(res.html).toContain(
      `<meta http-equiv="Content-Security-Policy" content="${SNAPSHOT_CSP}">`,
    );
    expect(res.html).not.toContain("unsafe-eval");
    expect(res.html).not.toContain('http-equiv="refresh"');
    expect(res.html).not.toContain("<base");

    // All scripts & dangerous embeds removed
    expect(res.html.toLowerCase()).not.toContain("<script");
    expect(res.html.toLowerCase()).not.toContain("<iframe");
    expect(res.html.toLowerCase()).not.toContain("<object");
    expect(res.html).not.toContain("xss1");
    expect(res.html).not.toContain("ns-script");

    // All inline event handlers removed (including `<img/onerror=...>` and inside `<noscript>`)
    expect(res.html.toLowerCase()).not.toContain("onload=");
    expect(res.html.toLowerCase()).not.toContain("onclick=");
    expect(res.html.toLowerCase()).not.toContain("onerror=");

    // Dangerous URLs & CSS vectors neutralized
    expect(res.html.toLowerCase()).not.toContain("javascript:");
    expect(res.html.toLowerCase()).not.toContain("data:text/html");
    expect(res.html.toLowerCase()).not.toContain("expression(");

    // Safe content preserved faithfully!
    expect(res.html).toContain("Safe Heading");
    expect(res.html).toContain('src="data:image/png;base64,iVBORw0KGgo="');
    expect(res.html).toContain('src="https://cdn.example/fallback.png"');
    expect(res.html).toContain(
      'href="https://example.org/ref" target="_blank" rel="noopener noreferrer"',
    );
  });

  test("wraps HTML fragments without <head> and still injects strict CSP", () => {
    const res = sanitizeSnapshotHtml('<p onclick="bad()">Hello <b>world</b></p><script>x()</script>');
    expect(res.html).toContain(SNAPSHOT_CSP);
    expect(res.html).toContain("Hello <b>world</b>");
    expect(res.html).not.toContain("onclick");
    expect(res.html).not.toContain("<script");
  });

  test("decodes UTF-8 BOM, HTTP Content-Type charset, and <meta charset> declarations", () => {
    // UTF-8 BOM
    const utf8Bom = new Uint8Array([0xef, 0xbb, 0xbf, ...new TextEncoder().encode("<p>Café</p>")]);
    const r1 = decodeSnapshotBytes(utf8Bom);
    expect(r1.charset).toBe("utf-8");
    expect(r1.html).toContain("Café");

    // Windows-1252 via `<meta charset="windows-1252">` (0xE9 = 'é')
    const prefix = new TextEncoder().encode('<meta charset="windows-1252"><p>Caf');
    const suffix = new TextEncoder().encode("</p>");
    const win1252 = new Uint8Array(prefix.length + 1 + suffix.length);
    win1252.set(prefix, 0);
    win1252[prefix.length] = 0xe9;
    win1252.set(suffix, prefix.length + 1);
    const r2 = decodeSnapshotBytes(win1252);
    expect(r2.charset).toBe("windows-1252");
    expect(r2.html).toContain("Café");

    // Content-Type header override
    const r3 = decodeSnapshotBytes(new Uint8Array([0x41, 0xe9]), "text/html; charset=iso-8859-1");
    expect(r3.charset).toBe("iso-8859-1");
    expect(r3.html).toBe("Aé");
  });
});

// ---------------------------------------------------------------------------
// 4. Reader Dispatch Helpers & MV3 CSP Contract Tests
// ---------------------------------------------------------------------------

describe("reader.ts & index.html — dispatch helpers and MV3 CSP compliance", () => {
  test("detectAttachmentKind dispatches by MIME type, extension, and magic bytes", () => {
    expect(detectAttachmentKind("application/epub+zip", "book.bin")).toBe("epub");
    expect(detectAttachmentKind("application/octet-stream", "novel.EPUB")).toBe("epub");
    expect(detectAttachmentKind("text/html; charset=utf-8", "snap")).toBe("snapshot");
    expect(detectAttachmentKind("", "article.htm")).toBe("snapshot");
    expect(detectAttachmentKind("application/pdf", "paper")).toBe("pdf");
    expect(detectAttachmentKind("", "report.pdf")).toBe("pdf");

    // Magic-byte sniffing fallback
    const pdfMagic = new TextEncoder().encode("%PDF-1.7\n...");
    expect(detectAttachmentKind("application/octet-stream", "unnamed", pdfMagic)).toBe("pdf");
    const htmlMagic = new TextEncoder().encode("  <!DOCTYPE html><html><body>Hi</body></html>");
    expect(detectAttachmentKind("", "unnamed", htmlMagic)).toBe("snapshot");
    expect(detectAttachmentKind("application/octet-stream", "archive.tar.gz", new Uint8Array([1, 2, 3, 4]))).toBe(
      "other",
    );
  });

  test("parseAttachmentParams validates attachment keys and rejects traversal", () => {
    expect(parseAttachmentParams("?attachment=ABCD1234&host=com.zotero_next.connector_host")).toEqual({
      key: "ABCD1234",
      host: "com.zotero_next.connector_host",
    });
    expect(parseAttachmentParams("?attachment=../evil")).toEqual({ key: null, host: null });
    expect(parseAttachmentParams("?attachment=a/b")).toEqual({ key: null, host: null });
    expect(parseAttachmentParams("")).toEqual({ key: null, host: null });
  });

  test("utility helpers format sizes, extract disposition filenames, and build theme CSS", () => {
    expect(formatFileSize(512)).toBe("512 B");
    expect(formatFileSize(2048)).toBe("2.00 KB");
    expect(formatFileSize(3 * 1024 * 1024)).toBe("3.00 MB");

    expect(extractFilenameFromDisposition('attachment; filename="paper.pdf"')).toBe("paper.pdf");
    expect(
      extractFilenameFromDisposition("attachment; filename*=UTF-8''my%20book.epub"),
    ).toBe("my book.epub");

    expect(buildEpubThemeCss("dark", 120)).toContain("#1E1D1B");
    expect(buildEpubThemeCss("sepia", 100)).toContain("#FBF6EA");
    expect(buildSnapshotOverrideCss("dark", 110)).toContain("zoom: 1.10");
  });

  test("extension/reader/index.html enforces MV3 CSP and loads zn-bridge.js before reader.js", () => {
    const htmlPath = join(import.meta.dir, "..", "reader", "index.html");
    const html = readFileSync(htmlPath, "utf-8");

    // zn-bridge.js must load first as a classic script, before reader.js
    const bridgeIdx = html.indexOf('<script src="zn-bridge.js"></script>');
    const readerIdx = html.indexOf('src="reader.js"');
    expect(bridgeIdx).toBeGreaterThan(-1);
    expect(readerIdx).toBeGreaterThan(bridgeIdx);

    // Zero inline scripts or inline event handlers (MV3 CSP)
    const inlineScriptMatch = /<script(?![^>]*\bsrc=)[^>]*>/i.exec(html);
    expect(inlineScriptMatch).toBeNull();
    const inlineHandlerMatch = /\s+on[a-z]+\s*=/i.exec(html);
    expect(inlineHandlerMatch).toBeNull();
  });
});

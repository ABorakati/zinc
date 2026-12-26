// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import {
  buildCollectionOptions,
  extractHost,
  formatBatchSummary,
  formatCandidateSubtitle,
  formatItemType,
  formatMultiSaveLabel,
  formatRelativeTime,
  getAvailableUpdateVersion,
  getStatusBadgeInfo,
  initPopup,
  isSavableUrl,
  normalizeIdentifier,
  parseTags,
} from "../src/popup/popup";
import {
  DEFAULT_SETTINGS,
  formatTranslatorStatus,
  validateSettings,
} from "../src/options/options";

const EXT_ROOT = resolve(import.meta.dir, "..");

describe("buildCollectionOptions", () => {
  test("flattens nested collections with alphabetical sibling order and indentation", () => {
    const result = buildCollectionOptions([
      { key: "sub2", name: "Protocols", parentKey: "rootA" },
      { key: "rootB", name: "Surgery" },
      { key: "rootA", name: "Clinical Trials" },
      { key: "sub1", name: "Phase III", parentKey: "rootA" },
      { key: "deep", name: "Randomization", parentKey: "sub1" },
    ]);

    expect(result).toEqual([
      { key: "rootA", name: "Clinical Trials", depth: 0, label: "Clinical Trials" },
      { key: "sub1", name: "Phase III", depth: 1, label: "\u00A0\u00A0└ Phase III" },
      {
        key: "deep",
        name: "Randomization",
        depth: 2,
        label: "\u00A0\u00A0\u00A0\u00A0└ Randomization",
      },
      { key: "sub2", name: "Protocols", depth: 1, label: "\u00A0\u00A0└ Protocols" },
      { key: "rootB", name: "Surgery", depth: 0, label: "Surgery" },
    ]);
  });

  test("treats dangling or null parents as top-level roots", () => {
    const result = buildCollectionOptions([
      { key: "orphan", name: "Orphan Folder", parentKey: "missing-key" },
      { key: "nullParent", name: "Null Parent", parentKey: null },
    ]);
    expect(result).toEqual([
      { key: "nullParent", name: "Null Parent", depth: 0, label: "Null Parent" },
      { key: "orphan", name: "Orphan Folder", depth: 0, label: "Orphan Folder" },
    ]);
  });

  test("handles self-references and mutual cycles without looping infinitely", () => {
    const result = buildCollectionOptions([
      { key: "self", name: "Self", parentKey: "self" },
      { key: "a", name: "Alpha", parentKey: "b" },
      { key: "b", name: "Beta", parentKey: "a" },
    ]);
    expect(result.map((c) => c.key).sort()).toEqual(["a", "b", "self"]);
  });

  test("returns empty array for empty input", () => {
    expect(buildCollectionOptions([])).toEqual([]);
  });
});

describe("parseTags", () => {
  test("splits commas, trims/collapses spaces, skips blanks, and deduplicates case-insensitively", () => {
    expect(parseTags("  clinical ,  Review, , clinical ,  meta   analysis , REVIEW ")).toEqual([
      "clinical",
      "Review",
      "meta analysis",
    ]);
  });

  test("returns empty list for blank string", () => {
    expect(parseTags("   , , ")).toEqual([]);
    expect(parseTags("")).toEqual([]);
  });
});

describe("normalizeIdentifier", () => {
  test("normalizes DOI formats", () => {
    expect(normalizeIdentifier("10.1038/s41586-020-2649-2")).toEqual({
      valid: true,
      normalized: "10.1038/s41586-020-2649-2",
      kind: "doi",
    });
    expect(normalizeIdentifier("DOI: 10.1056/NEJMoa2034577.")).toEqual({
      valid: true,
      normalized: "10.1056/NEJMoa2034577",
      kind: "doi",
    });
    expect(normalizeIdentifier("https://doi.org/10.1126/science.abc1234;")).toEqual({
      valid: true,
      normalized: "10.1126/science.abc1234",
      kind: "doi",
    });
    expect(normalizeIdentifier("http://dx.doi.org/10.1016/j.cell.2021.01.001")).toEqual({
      valid: true,
      normalized: "10.1016/j.cell.2021.01.001",
      kind: "doi",
    });
  });

  test("normalizes arXiv formats", () => {
    expect(normalizeIdentifier("2401.12345v2")).toEqual({
      valid: true,
      normalized: "2401.12345v2",
      kind: "arxiv",
    });
    expect(normalizeIdentifier("arXiv:2305.01234")).toEqual({
      valid: true,
      normalized: "2305.01234",
      kind: "arxiv",
    });
    expect(normalizeIdentifier("https://arxiv.org/pdf/2402.09999v1.pdf")).toEqual({
      valid: true,
      normalized: "2402.09999v1",
      kind: "arxiv",
    });
    expect(normalizeIdentifier("hep-th/9901001")).toEqual({
      valid: true,
      normalized: "hep-th/9901001",
      kind: "arxiv",
    });
  });

  test("normalizes PMID and PMCID formats", () => {
    expect(normalizeIdentifier("PMID: 33301246")).toEqual({
      valid: true,
      normalized: "33301246",
      kind: "pmid",
    });
    expect(normalizeIdentifier("https://pubmed.ncbi.nlm.nih.gov/33301246/")).toEqual({
      valid: true,
      normalized: "33301246",
      kind: "pmid",
    });
    expect(normalizeIdentifier("33301246")).toEqual({
      valid: true,
      normalized: "33301246",
      kind: "pmid",
    });
    expect(normalizeIdentifier("pmc7745181")).toEqual({
      valid: true,
      normalized: "PMC7745181",
      kind: "pmcid",
    });
  });

  test("normalizes ISBN-13 and ISBN-10 formats", () => {
    expect(normalizeIdentifier("ISBN-13: 978-0-14-044913-6")).toEqual({
      valid: true,
      normalized: "9780140449136",
      kind: "isbn",
    });
    expect(normalizeIdentifier("0-306-40615-2")).toEqual({
      valid: true,
      normalized: "0306406152",
      kind: "isbn",
    });
    expect(normalizeIdentifier("ISBN: 0-8044-2957-x")).toEqual({
      valid: true,
      normalized: "080442957X",
      kind: "isbn",
    });
  });

  test("rejects blank identifier", () => {
    const res = normalizeIdentifier("   ");
    expect(res.valid).toBe(false);
    expect(res.error).toBeTruthy();
  });
});

describe("formatRelativeTime", () => {
  const now = Date.parse("2026-12-09T12:00:00Z");

  test("formats seconds, minutes, hours, days, weeks, and older dates", () => {
    expect(formatRelativeTime("2026-12-09T11:59:30Z", now)).toBe("Just now");
    expect(formatRelativeTime("2026-12-09T11:55:00Z", now)).toBe("5m ago");
    expect(formatRelativeTime("2026-12-09T09:00:00Z", now)).toBe("3h ago");
    expect(formatRelativeTime("2026-12-08T11:00:00Z", now)).toBe("Yesterday");
    expect(formatRelativeTime("2026-12-05T12:00:00Z", now)).toBe("4d ago");
    expect(formatRelativeTime("2026-11-25T12:00:00Z", now)).toBe("2w ago");
    expect(formatRelativeTime("2026-10-14T12:00:00Z", now)).toBe("Oct 14");
    expect(formatRelativeTime("2025-07-04T12:00:00Z", now)).toBe("Jul 4, 2025");
  });

  test("accepts numeric Unix epoch timestamps and returns empty string on invalid timestamps", () => {
    expect(formatRelativeTime(now - 2 * 60 * 1000, now)).toBe("2m ago");
    expect(formatRelativeTime("not-a-date", now)).toBe("");
    expect(formatRelativeTime(Number.NaN, now)).toBe("");
  });
});

describe("getStatusBadgeInfo", () => {
  test("maps all connection modes cleanly", () => {
    expect(getStatusBadgeInfo("desktop", "0.9.4")).toEqual({
      label: "Desktop",
      tone: "desktop",
      className: "status-badge status-desktop",
      title: "Connected to Zinc Desktop v0.9.4",
    });
    expect(getStatusBadgeInfo("desktop")).toEqual({
      label: "Desktop",
      tone: "desktop",
      className: "status-badge status-desktop",
      title: "Connected to Zinc Desktop",
    });
    expect(getStatusBadgeInfo("native")).toEqual({
      label: "Native Host",
      tone: "native",
      className: "status-badge status-native",
      title: "Connected via Zinc Native Host",
    });
    expect(getStatusBadgeInfo("browser")).toEqual({
      label: "Browser Library",
      tone: "browser",
      className: "status-badge status-browser",
      title: "Saving locally to Browser Library",
    });
    expect(getStatusBadgeInfo("offline")).toEqual({
      label: "Offline",
      tone: "offline",
      className: "status-badge status-offline",
      title: "Not connected to Zinc",
    });
  });
});

describe("formatItemType, extractHost, and isSavableUrl", () => {
  test("formats known and fallback item types", () => {
    expect(formatItemType("journalArticle")).toBe("Article");
    expect(formatItemType("bookSection")).toBe("Chapter");
    expect(formatItemType("preprint")).toBe("Preprint");
    expect(formatItemType("customCaseReport")).toBe("Custom Case Report");
    expect(formatItemType("")).toBe("Reference");
    expect(formatItemType(undefined, "10.1038/s41586")).toBe("Identifier");
  });

  test("extracts hostnames and identifies savable URLs", () => {
    expect(extractHost("https://www.nature.com/articles/s41586")).toBe("nature.com");
    expect(extractHost("file:///tmp/paper.pdf")).toBe("Local file");
    expect(extractHost("chrome://extensions")).toBe("chrome");
    expect(extractHost("")).toBe("");

    expect(isSavableUrl("https://pubmed.ncbi.nlm.nih.gov/12345")).toBe(true);
    expect(isSavableUrl("file:///home/user/study.pdf")).toBe(true);
    expect(isSavableUrl("chrome://settings")).toBe(false);
    expect(isSavableUrl("about:blank")).toBe(false);
    expect(isSavableUrl(undefined)).toBe(false);
  });
});

describe("validateSettings", () => {
  test("accepts defaults and valid overrides", () => {
    const res = validateSettings({
      mode: "native",
      desktopPort: 23120,
      nativeHostName: "org.zinc.connector_host",
      defaultCollectionKey: "COL123",
      autoAttachPdf: false,
      showPageToast: true,
      autoDownloadTranslators: true,
    });
    expect(res).toEqual({
      ok: true,
      settings: {
        mode: "native",
        desktopPort: 23120,
        nativeHostName: "org.zinc.connector_host",
        defaultCollectionKey: "COL123",
        autoAttachPdf: false,
        showPageToast: true,
        autoDownloadTranslators: true,
      },
    });

    expect(validateSettings({})).toEqual({
      ok: true,
      settings: DEFAULT_SETTINGS,
    });
    expect(DEFAULT_SETTINGS.nativeHostName).toBe("org.zinc.connector_host");
    expect(DEFAULT_SETTINGS.autoDownloadTranslators).toBe(false);
  });

  test("migrates legacy default nativeHostName while preserving custom host names", () => {
    const migrated = validateSettings({
      nativeHostName: "com.zotero_next.connector_host",
    });
    expect(migrated).toEqual({
      ok: true,
      settings: {
        ...DEFAULT_SETTINGS,
        nativeHostName: "org.zinc.connector_host",
      },
    });

    const custom = validateSettings({
      nativeHostName: "org.example.custom_host",
    });
    expect(custom).toEqual({
      ok: true,
      settings: {
        ...DEFAULT_SETTINGS,
        nativeHostName: "org.example.custom_host",
      },
    });
  });

  test("rejects out-of-range ports and invalid host names", () => {
    expect(validateSettings({ desktopPort: 80 }).ok).toBe(false);
    expect(validateSettings({ desktopPort: 70000 }).ok).toBe(false);
    expect(validateSettings({ desktopPort: 23119.5 }).ok).toBe(false);
    expect(validateSettings({ nativeHostName: "   " }).ok).toBe(false);
    expect(validateSettings({ nativeHostName: "bad host name!" }).ok).toBe(false);
    expect(validateSettings({ mode: "invalid" as never }).ok).toBe(false);
  });

  test("formatTranslatorStatus renders not-installed and synced summaries cleanly", () => {
    expect(formatTranslatorStatus(null)).toEqual({
      summary: "Not installed",
      meta: "0 cached · 0 B",
    });
    expect(
      formatTranslatorStatus({
        installed: true,
        availableCount: 742,
        indexedCount: 3,
        cachedCount: 2,
        commitSha: "abcdef1234567890",
        updatedAt: Date.parse("2026-12-10T10:00:00Z"),
        cacheBytes: 15_360,
        stale: false,
      }),
    ).toEqual({
      summary: "Synced 742 translators (2 cached)",
      meta: "commit abcdef1 · 2026-12-10 · 15.0 KB",
    });
  });
});

describe("MV3 CSP compliance & icon assets", () => {
  for (const [relPath, expectedScript] of [
    ["src/popup/popup.html", "popup.js"],
    ["src/options/options.html", "options.js"],
  ] as const) {
    test(`${relPath} has zero inline scripts or inline event handlers`, () => {
      const html = readFileSync(resolve(EXT_ROOT, relPath), "utf8");
      // No inline event handlers like onclick=, onchange=, onload=
      expect(html).not.toMatch(/\son[a-z]+\s*=/i);

      // Every <script> tag must reference an external src and have empty inline content
      const scripts = [...html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)];
      expect(scripts.length).toBe(1);
      expect(scripts[0][1]).toContain(`type="module"`);
      expect(scripts[0][1]).toContain(`src="${expectedScript}"`);
      expect(scripts[0][2].trim()).toBe("");
    });
  }

  for (const size of [16, 32, 48, 128] as const) {
    test(`assets/icon-${size}.png is a valid ${size}x${size} PNG`, () => {
      const buf = readFileSync(resolve(EXT_ROOT, `assets/icon-${size}.png`));
      // PNG signature
      expect(buf.subarray(0, 8)).toEqual(
        Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
      );
      // IHDR width & height (big-endian u32 at offsets 16 and 20)
      expect(buf.readUInt32BE(16)).toBe(size);
      expect(buf.readUInt32BE(20)).toBe(size);
    });
  }
});

describe("popup save forms", () => {
  type FakeNode = Record<string, any>;
  const originalDocument = (globalThis as { document?: unknown }).document;
  const originalChrome = (globalThis as { chrome?: unknown }).chrome;

  afterEach(() => {
    (globalThis as { document?: unknown }).document = originalDocument;
    (globalThis as { chrome?: unknown }).chrome = originalChrome;
  });

  async function mountPopup(saveResponse: Record<string, unknown>) {
    const sent: Array<Record<string, unknown>> = [];
    const settings = { ...DEFAULT_SETTINGS, defaultCollectionKey: "C1" };
    (globalThis as { chrome?: unknown }).chrome = {
      runtime: {
        lastError: undefined,
        sendMessage: (msg: Record<string, unknown>, cb: (res: unknown) => void) => {
          sent.push(msg);
          switch (msg.type) {
            case "zinc:getSettings":
              return cb({ ok: true, settings });
            case "zinc:getState":
              return cb({
                ok: true,
                mode: "desktop",
                collections: [{ key: "C1", name: "Reads" }, { key: "C2", name: "Later" }],
                recentSaves: [],
                activeTab: { id: 7, url: "https://journal.example/study", title: "Study" },
                settings,
              });
            default:
              return cb(saveResponse);
          }
        },
      },
      tabs: { query: (_info: unknown, cb: (tabs: Array<{ id: number }>) => void) => cb([{ id: 7 }]) },
    };

    const nodes: Record<string, FakeNode> = {};
    const makeNode = (): FakeNode => ({
      value: "",
      className: "",
      textContent: "",
      classList: { toggle() {}, add() {}, remove() {} },
      addEventListener(name: string, fn: unknown) {
        this[name] = fn;
      },
      replaceChildren() {},
      appendChild(child: FakeNode) {
        if (child.selected) this.value = child.value;
      },
      focus() {},
    });
    (globalThis as { document?: unknown }).document = {
      getElementById: (id: string) => (nodes[id] ??= makeNode()),
      createElement: makeNode,
      addEventListener() {},
    };

    await initPopup();
    const submit = async (form: string, type: string) => {
      const before = sent.filter((m) => m.type === type).length;
      nodes[form]!.submit({ preventDefault() {} });
      for (let i = 0; i < 200 && sent.filter((m) => m.type === type).length === before; i++) {
        await Bun.sleep(5);
      }
      await Bun.sleep(5);
      return sent.filter((m) => m.type === type).at(-1)!;
    };
    return { nodes, submit };
  }

  test("choosing My Library sends an explicit empty collectionKey from both forms, even with a default collection", async () => {
    const { nodes, submit } = await mountPopup({ ok: true, key: "K1", title: "Study", mode: "desktop" });
    expect(nodes["collection-select"]!.value).toBe("C1");

    nodes["collection-select"]!.value = "";
    const page = await submit("save-page-form", "zinc:saveCurrentTab");
    expect(page).toHaveProperty("collectionKey", "");

    nodes["identifier-input"]!.value = "10.1000/xyz123";
    const identifier = await submit("identifier-form", "zinc:saveIdentifier");
    expect(identifier).toHaveProperty("collectionKey", "");
  });

  test("a concrete collection is sent unchanged from both forms", async () => {
    const { nodes, submit } = await mountPopup({ ok: true, key: "K1", title: "Study", mode: "desktop" });
    nodes["collection-select"]!.value = "C2";
    expect(await submit("save-page-form", "zinc:saveCurrentTab")).toHaveProperty("collectionKey", "C2");
    nodes["identifier-input"]!.value = "10.1000/xyz123";
    expect(await submit("identifier-form", "zinc:saveIdentifier")).toHaveProperty("collectionKey", "C2");
  });

  test("the save banner distinguishes an attached PDF, a PDF failure, and a plain save", async () => {
    const attached = await mountPopup({
      ok: true,
      key: "K1",
      title: "Study",
      mode: "desktop",
      pdfAttached: true,
    });
    await attached.submit("save-page-form", "zinc:saveCurrentTab");
    expect(attached.nodes["save-feedback"]!.className).toBe("feedback feedback-success");
    expect(attached.nodes["save-feedback"]!.textContent).toBe("Saved to Desktop: Study (PDF attached)");

    const failed = await mountPopup({
      ok: true,
      key: "K1",
      title: "Study",
      mode: "desktop",
      pdfAttached: false,
      pdfError: "PDF download failed: not found (HTTP 404)",
    });
    await failed.submit("save-page-form", "zinc:saveCurrentTab");
    expect(failed.nodes["save-feedback"]!.className).toBe("feedback feedback-warning");
    expect(failed.nodes["save-feedback"]!.textContent).toBe(
      "Saved to Desktop: Study (PDF not attached: PDF download failed: not found (HTTP 404))",
    );

    const plain = await mountPopup({ ok: true, key: "K1", title: "Study", mode: "desktop" });
    await plain.submit("save-page-form", "zinc:saveCurrentTab");
    expect(plain.nodes["save-feedback"]!.textContent).toBe("Saved to Desktop: Study");
  });
});

describe("popup in-library banner", () => {
  type FakeNode = Record<string, any>;
  const originalDocument = (globalThis as { document?: unknown }).document;
  const originalChrome = (globalThis as { chrome?: unknown }).chrome;

  afterEach(() => {
    (globalThis as { document?: unknown }).document = originalDocument;
    (globalThis as { chrome?: unknown }).chrome = originalChrome;
  });

  const PDF_ATTACHMENT = {
    key: "ATT1",
    title: "PDF",
    contentType: "application/pdf",
    hasFile: true,
  };

  async function mountPopup(
    activeTab: Record<string, unknown>,
    replies: Record<string, unknown> = {},
  ) {
    const sent: Array<Record<string, unknown>> = [];
    const settings = { ...DEFAULT_SETTINGS };
    (globalThis as { chrome?: unknown }).chrome = {
      runtime: {
        lastError: undefined,
        sendMessage: (msg: Record<string, unknown>, cb: (res: unknown) => void) => {
          sent.push(msg);
          switch (msg.type) {
            case "zinc:getSettings":
              return cb({ ok: true, settings });
            case "zinc:getState":
              return cb({
                ok: true,
                mode: "desktop",
                collections: [],
                recentSaves: [],
                activeTab,
                settings,
              });
            default:
              return cb(replies[String(msg.type)] ?? { ok: true });
          }
        },
      },
      tabs: { query: (_info: unknown, cb: (tabs: Array<{ id: number }>) => void) => cb([{ id: 7 }]) },
    };

    const nodes: Record<string, FakeNode> = {};
    const makeNode = (): FakeNode => {
      const classes = new Set<string>();
      return {
        value: "",
        className: "",
        textContent: "",
        disabled: false,
        classList: {
          toggle(name: string, force?: boolean) {
            const on = force ?? !classes.has(name);
            if (on) classes.add(name);
            else classes.delete(name);
          },
          add: (name: string) => classes.add(name),
          remove: (name: string) => classes.delete(name),
          contains: (name: string) => classes.has(name),
        },
        addEventListener(name: string, fn: unknown) {
          this[name] = fn;
        },
        replaceChildren() {},
        appendChild() {},
        focus() {},
      };
    };
    (globalThis as { document?: unknown }).document = {
      getElementById: (id: string) => (nodes[id] ??= makeNode()),
      createElement: makeNode,
      addEventListener() {},
    };

    await initPopup();
    const hidden = (id: string): boolean => nodes[id]!.classList.contains("hidden");
    const sentOf = (type: string) => sent.filter((m) => m.type === type);
    const settle = async (type: string, count = 1) => {
      for (let i = 0; i < 200 && sentOf(type).length < count; i++) await Bun.sleep(5);
      await Bun.sleep(5);
    };
    return { nodes, hidden, sentOf, settle };
  }

  test("a page already in the library shows the banner with Attach PDF, which then becomes Open PDF", async () => {
    const { nodes, hidden, sentOf } = await mountPopup(
      {
        id: 7,
        url: "https://journal.example/paper.pdf",
        title: "Paper",
        isPdf: true,
        existingItem: { key: "K1", title: "Paper", itemType: "journalArticle", collections: [] },
      },
      { "zinc:attachPdfToExisting": { ok: true, pdfAttachmentKey: "ATT2" } },
    );

    expect(hidden("existing-banner")).toBe(false);
    expect(nodes["existing-status-text"]!.textContent).toBe("In your library");
    expect(hidden("existing-pdf-badge")).toBe(true);
    expect(hidden("open-pdf-btn")).toBe(true);
    expect(hidden("attach-pdf-btn")).toBe(false);
    expect(nodes["save-btn-label"]!.textContent).toBe("Save another copy");

    await nodes["attach-pdf-btn"]!.click();
    expect(sentOf("zinc:attachPdfToExisting")).toEqual([
      { type: "zinc:attachPdfToExisting", tabId: 7, itemKey: "K1" },
    ]);
    expect(hidden("attach-pdf-btn")).toBe(true);
    expect(hidden("open-pdf-btn")).toBe(false);
    expect(hidden("existing-pdf-badge")).toBe(false);

    nodes["open-pdf-btn"]!.click();
    expect(sentOf("zinc:openPdf")).toEqual([
      { type: "zinc:openPdf", itemKey: "K1", attachmentKey: "ATT2" },
    ]);
  });

  test("an item with an attached PDF offers Open PDF and Open in Zinc, never Attach PDF", async () => {
    const { nodes, hidden, sentOf, settle } = await mountPopup({
      id: 7,
      url: "https://journal.example/paper",
      title: "Paper",
      hasPdf: true,
      existingItem: {
        key: "K1",
        title: "Paper",
        itemType: "journalArticle",
        collections: [],
        pdfAttachment: PDF_ATTACHMENT,
      },
    });
    expect(hidden("open-pdf-btn")).toBe(false);
    expect(hidden("attach-pdf-btn")).toBe(true);
    expect(hidden("existing-pdf-badge")).toBe(false);

    nodes["reveal-item-btn"]!.click();
    await settle("zinc:revealItem");
    expect(sentOf("zinc:revealItem")).toEqual([
      { type: "zinc:revealItem", itemKey: "K1", attachmentKey: "ATT1" },
    ]);

    expect(hidden("open-in-web-btn")).toBe(false);
    nodes["open-in-web-btn"]!.click();
    await settle("zinc:openLibrary");
    expect(sentOf("zinc:openLibrary")).toEqual([
      { type: "zinc:openLibrary", itemKey: "K1", attachmentKey: "ATT1" },
    ]);
  });

  test("clicking Open in Web sends zinc:openLibrary with existing itemKey and surfaces errors", async () => {
    const { nodes, hidden, sentOf, settle } = await mountPopup(
      {
        id: 7,
        url: "https://journal.example/paper",
        title: "Paper",
        existingItem: {
          key: "ABCD1234",
          title: "Paper",
          itemType: "journalArticle",
          collections: [],
        },
      },
      { "zinc:openLibrary": { ok: false, error: "Tabs API is unavailable" } },
    );
    expect(hidden("existing-banner")).toBe(false);
    expect(hidden("open-in-web-btn")).toBe(false);

    nodes["open-in-web-btn"]!.click();
    await settle("zinc:openLibrary");
    expect(sentOf("zinc:openLibrary")).toEqual([
      { type: "zinc:openLibrary", itemKey: "ABCD1234" },
    ]);
    expect(nodes["save-feedback"]!.className).toBe("feedback feedback-error");
    expect(nodes["save-feedback"]!.textContent).toBe("Tabs API is unavailable");
  });

  test("a page not in the library hides the banner and keeps the plain save label", async () => {
    const { nodes, hidden } = await mountPopup({
      id: 7,
      url: "https://journal.example/new",
      title: "New",
    });
    expect(hidden("existing-banner")).toBe(true);
    expect(nodes["save-btn-label"]!.textContent).toBe("Save to Zinc");
  });

  test("saves from the popup are marked fromPopup, and the banner shows Open PDF straight after a save that attached one", async () => {
    const { nodes, hidden, sentOf, settle } = await mountPopup(
      { id: 7, url: "https://journal.example/new.pdf", title: "New", isPdf: true },
      {
        "zinc:saveCurrentTab": {
          ok: true,
          key: "K9",
          title: "New",
          mode: "desktop",
          itemType: "journalArticle",
          pdfAttached: true,
          pdfAttachmentKey: "ATT9",
        },
        "zinc:saveIdentifier": { ok: true, key: "K8", title: "By DOI", mode: "desktop" },
      },
    );
    expect(hidden("existing-banner")).toBe(true);

    nodes["save-page-form"]!.submit({ preventDefault() {} });
    await settle("zinc:saveCurrentTab");
    expect(sentOf("zinc:saveCurrentTab")[0]).toHaveProperty("fromPopup", true);
    // getState does not report the item yet; the save result alone drives the banner.
    expect(hidden("existing-banner")).toBe(false);
    expect(hidden("open-pdf-btn")).toBe(false);
    expect(hidden("attach-pdf-btn")).toBe(true);

    nodes["open-pdf-btn"]!.click();
    expect(sentOf("zinc:openPdf")[0]).toMatchObject({ itemKey: "K9", attachmentKey: "ATT9" });

    nodes["identifier-input"]!.value = "10.1000/xyz123";
    nodes["identifier-form"]!.submit({ preventDefault() {} });
    await settle("zinc:saveIdentifier");
    expect(sentOf("zinc:saveIdentifier")[0]).toHaveProperty("fromPopup", true);
  });
});

describe("popup.html in-library banner markup and styles", () => {
  const html = readFileSync(resolve(EXT_ROOT, "src/popup/popup.html"), "utf8");
  const css = readFileSync(resolve(EXT_ROOT, "src/popup/popup.css"), "utf8");

  test("the banner sits between the page meta and the save form, hidden by default", () => {
    const meta = html.indexOf('class="page-meta"');
    const banner = html.indexOf('id="existing-banner"');
    const form = html.indexOf('id="save-page-form"');
    expect(meta).toBeGreaterThan(-1);
    expect(banner).toBeGreaterThan(meta);
    expect(form).toBeGreaterThan(banner);
    expect(html).toMatch(/id="existing-banner"\s+class="existing-banner hidden"/);
    for (const id of [
      "existing-status-text",
      "existing-pdf-badge",
      "open-pdf-btn",
      "attach-pdf-btn",
      "reveal-item-btn",
      "open-in-web-btn",
    ]) {
      expect(html).toContain(`id="${id}"`);
    }
    expect(html).toMatch(/id="reveal-item-btn"[^>]*>Open in Zinc</);
    expect(html).toMatch(/id="open-in-web-btn"[^>]*>Open in Web</);
  });

  test("the MV3 CSP allows no inline styles or handlers, and the banner has light and dark styling", () => {
    expect(html).not.toMatch(/\sstyle\s*=/i);
    expect(html).not.toMatch(/\son[a-z]+\s*=/i);
    for (const selector of [".existing-banner", ".existing-actions", ".btn-pdf", ".pill-attached"]) {
      expect(css).toContain(selector);
    }
    // Colors come from theme variables that the dark-mode block redefines.
    const banner = css.slice(css.indexOf(".existing-banner {"));
    expect(banner.slice(0, banner.indexOf("}"))).toContain("var(--success-bg)");
    const dark = css.slice(css.indexOf("@media (prefers-color-scheme: dark)"));
    expect(dark.slice(0, dark.indexOf("}\n}"))).toContain("--success-bg");
  });
});

describe("popup multi-item picker", () => {
  type FakeNode = Record<string, any>;
  const originalDocument = (globalThis as { document?: unknown }).document;
  const originalChrome = (globalThis as { chrome?: unknown }).chrome;

  afterEach(() => {
    (globalThis as { document?: unknown }).document = originalDocument;
    (globalThis as { chrome?: unknown }).chrome = originalChrome;
  });

  const RESULTS = [
    { id: "r1", title: "Array programming with NumPy", authors: "Harris CR", year: "2020", identifier: "PMID:1" },
    { id: "r2", title: "SciPy 1.0", url: "https://example.org/scipy", pdfUrl: "https://example.org/scipy.pdf" },
    { id: "r3", title: "Matplotlib", url: "https://example.org/mpl" },
  ];
  const SEARCH_TAB = {
    id: 7,
    url: "https://scholar.google.com/scholar?q=numpy",
    title: "numpy - Google Scholar",
    detectedItemType: "multiple",
  };

  async function mountPicker(
    activeTab: Record<string, unknown>,
    replies: Record<string, unknown> = {},
  ) {
    const sent: Array<Record<string, any>> = [];
    const settings = { ...DEFAULT_SETTINGS };
    (globalThis as { chrome?: unknown }).chrome = {
      runtime: {
        lastError: undefined,
        sendMessage: (msg: Record<string, unknown>, cb: (res: unknown) => void) => {
          sent.push(msg);
          switch (msg.type) {
            case "zinc:getSettings":
              return cb({ ok: true, settings });
            case "zinc:getState":
              return cb({ ok: true, mode: "desktop", collections: [], recentSaves: [], activeTab, settings });
            default:
              return cb(replies[String(msg.type)] ?? { ok: true });
          }
        },
      },
      tabs: { query: (_info: unknown, cb: (tabs: Array<{ id: number }>) => void) => cb([{ id: 7 }]) },
    };

    const nodes: Record<string, FakeNode> = {};
    const makeNode = (): FakeNode => {
      const classes = new Set<string>();
      return {
        value: "",
        className: "",
        textContent: "",
        disabled: false,
        classList: {
          toggle(name: string, force?: boolean) {
            const on = force ?? !classes.has(name);
            if (on) classes.add(name);
            else classes.delete(name);
          },
          add: (name: string) => classes.add(name),
          remove: (name: string) => classes.delete(name),
          contains: (name: string) => classes.has(name),
        },
        addEventListener(name: string, fn: unknown) {
          this[name] = fn;
        },
        replaceChildren() {},
        appendChild() {},
        focus() {},
      };
    };
    (globalThis as { document?: unknown }).document = {
      getElementById: (id: string) => (nodes[id] ??= makeNode()),
      createElement: makeNode,
      addEventListener() {},
    };

    await initPopup();
    const sentOf = (type: string) => sent.filter((m) => m.type === type);
    // The fake runtime answers synchronously, so microtask turns are enough to drain the popup.
    const flush = async () => {
      for (let i = 0; i < 50; i++) await Promise.resolve();
    };
    const settle = async (check: () => boolean) => {
      for (let i = 0; i < 200 && !check(); i++) await flush();
      expect(check()).toBe(true);
    };
    const hidden = (id: string): boolean => nodes[id]!.classList.contains("hidden");
    return { nodes, sentOf, settle, hidden, flush };
  }

  test("a multiple-items page loads the results, starts with nothing ticked, and gates the save button on the selection", async () => {
    const { nodes, sentOf, settle, hidden, flush } = await mountPicker(SEARCH_TAB, {
      "zinc:getSearchResults": { ok: true, items: RESULTS },
    });
    await settle(() => !hidden("multi-picker"));

    expect(sentOf("zinc:getSearchResults")).toEqual([{ type: "zinc:getSearchResults", tabId: 7 }]);
    expect(nodes["multi-selected-count"]!.textContent).toBe("0 selected");
    expect(nodes["multi-toggle-all-btn"]!.textContent).toBe("Select all");
    expect(nodes["save-btn-label"]!.textContent).toBe("Save selected to Zinc");
    expect(nodes["save-btn"]!.disabled).toBe(true);

    nodes["multi-toggle-all-btn"]!.click();
    expect(nodes["multi-selected-count"]!.textContent).toBe("3 selected");
    expect(nodes["multi-toggle-all-btn"]!.textContent).toBe("Deselect all");
    expect(nodes["save-btn-label"]!.textContent).toBe("Save 3 selected to Zinc");
    expect(nodes["save-btn"]!.disabled).toBe(false);

    nodes["multi-toggle-all-btn"]!.click();
    expect(nodes["multi-selected-count"]!.textContent).toBe("0 selected");
    expect(nodes["save-btn"]!.disabled).toBe(true);

    // Submitting with nothing ticked sends nothing.
    nodes["save-page-form"]!.submit({ preventDefault() {} });
    await flush();
    expect(sentOf("zinc:saveBatchItems")).toHaveLength(0);
    expect(sentOf("zinc:saveCurrentTab")).toHaveLength(0);
  });

  test("submitting sends the ticked items with collection, tags, PDF choice, and fromPopup, then reports the summary", async () => {
    const { nodes, sentOf, settle, hidden } = await mountPicker(SEARCH_TAB, {
      "zinc:getSearchResults": { ok: true, items: RESULTS },
      "zinc:saveBatchItems": {
        ok: true,
        saved: 2,
        duplicates: 1,
        failed: 0,
        pdfsAttached: 1,
        results: RESULTS.map((r, i) => ({ id: r.id, title: r.title, ok: true, duplicate: i === 2 })),
      },
    });
    await settle(() => !hidden("multi-picker"));

    nodes["collection-select"]!.value = "C2";
    nodes["tags-input"]!.value = "numpy, python";
    nodes["multi-toggle-all-btn"]!.click();
    nodes["save-page-form"]!.submit({ preventDefault() {} });
    await settle(() => sentOf("zinc:saveBatchItems").length === 1);

    expect(sentOf("zinc:saveBatchItems")[0]).toEqual({
      type: "zinc:saveBatchItems",
      tabId: 7,
      items: RESULTS,
      collectionKey: "C2",
      tags: ["numpy", "python"],
      includePdf: true,
      fromPopup: true,
    });
    await settle(() => nodes["save-feedback"]!.className === "feedback feedback-success");
    expect(nodes["save-feedback"]!.textContent).toBe("Saved 2 items (1 PDF attached) · 1 already in library");
    // Everything succeeded, so nothing stays ticked and the label resets.
    await settle(() => nodes["save-btn-label"]!.textContent === "Save selected to Zinc");
    expect(nodes["multi-selected-count"]!.textContent).toBe("0 selected");
    // Recent saves are refreshed from the background after the batch.
    expect(sentOf("zinc:getState").length).toBeGreaterThanOrEqual(2);
  });

  test("failed rows stay ticked for a retry and the feedback names the failure count", async () => {
    const { nodes, sentOf, settle, hidden } = await mountPicker(SEARCH_TAB, {
      "zinc:getSearchResults": { ok: true, items: RESULTS },
      "zinc:saveBatchItems": {
        ok: true,
        saved: 1,
        duplicates: 0,
        failed: 2,
        pdfsAttached: 0,
        results: [
          { id: "r1", title: "A", ok: true },
          { id: "r2", title: "B", ok: false, error: "boom" },
          { id: "r3", title: "C", ok: false, error: "boom" },
        ],
      },
    });
    await settle(() => !hidden("multi-picker"));
    nodes["multi-toggle-all-btn"]!.click();
    nodes["save-page-form"]!.submit({ preventDefault() {} });
    await settle(() => nodes["save-feedback"]!.className === "feedback feedback-warning");
    expect(nodes["save-feedback"]!.textContent).toBe("Saved 1 item · 2 failed");
    expect(nodes["multi-selected-count"]!.textContent).toBe("2 selected");
    expect(nodes["save-btn-label"]!.textContent).toBe("Save 2 selected to Zinc");
    expect(sentOf("zinc:saveBatchItems")).toHaveLength(1);
  });

  test("the single-webpage fallback restores the plain label and saves the page itself", async () => {
    const { nodes, sentOf, settle, hidden } = await mountPicker(SEARCH_TAB, {
      "zinc:getSearchResults": { ok: true, items: RESULTS },
      "zinc:saveCurrentTab": { ok: true, key: "K1", title: "Search page", mode: "desktop" },
    });
    await settle(() => !hidden("multi-picker"));
    expect(nodes["save-btn"]!.disabled).toBe(true);

    nodes["multi-fallback-single-btn"]!.click();
    expect(hidden("multi-list")).toBe(true);
    expect(hidden("multi-picker")).toBe(false);
    expect(nodes["save-btn-label"]!.textContent).toBe("Save to Zinc");
    expect(nodes["save-btn"]!.disabled).toBe(false);

    nodes["save-page-form"]!.submit({ preventDefault() {} });
    await settle(() => sentOf("zinc:saveCurrentTab").length === 1);
    // The saved page now counts as in the library, like any single-page save.
    await settle(() => nodes["save-btn-label"]!.textContent === "Save another copy");
    expect(sentOf("zinc:saveBatchItems")).toHaveLength(0);

    // The same button switches back to picking items.
    nodes["multi-fallback-single-btn"]!.click();
    expect(hidden("multi-list")).toBe(false);
    expect(nodes["save-btn-label"]!.textContent).toBe("Save selected to Zinc");
  });

  test("ordinary pages never request results, and a page with no readable rows keeps the single save", async () => {
    const plain = await mountPicker({ id: 7, url: "https://journal.example/a", title: "A" });
    await plain.flush();
    expect(plain.sentOf("zinc:getSearchResults")).toHaveLength(0);
    expect(plain.nodes["save-btn-label"]!.textContent).toBe("Save to Zinc");

    const empty = await mountPicker(SEARCH_TAB, { "zinc:getSearchResults": { ok: true, items: [] } });
    await empty.settle(() => empty.sentOf("zinc:getSearchResults").length === 1);
    await empty.flush();
    expect(empty.nodes["save-btn-label"]!.textContent).toBe("Save to Zinc");
    expect(empty.nodes["save-btn"]!.disabled).toBe(false);
  });

  test("pure helpers format subtitles, labels, and batch summaries", () => {
    expect(formatCandidateSubtitle({ id: "r1", title: "T", authors: "Doe J", venue: "Nature", year: "2020" })).toBe(
      "Doe J · Nature · 2020",
    );
    expect(formatCandidateSubtitle({ id: "r1", title: "T", year: "2020", authors: "  " })).toBe("2020");
    expect(formatMultiSaveLabel(0)).toBe("Save selected to Zinc");
    expect(formatMultiSaveLabel(4)).toBe("Save 4 selected to Zinc");

    const base = { ok: true as const, saved: 0, duplicates: 0, failed: 0, pdfsAttached: 0, results: [] };
    expect(formatBatchSummary({ ...base, saved: 3, pdfsAttached: 2 })).toEqual({
      tone: "success",
      message: "Saved 3 items (2 PDFs attached)",
    });
    expect(formatBatchSummary({ ...base, duplicates: 2 })).toEqual({
      tone: "duplicate",
      message: "2 already in library",
    });
    expect(
      formatBatchSummary({
        ...base,
        failed: 2,
        results: [{ id: "r1", title: "A", ok: false, error: "Zinc is unavailable" }],
      }),
    ).toEqual({ tone: "error", message: "2 failed: Zinc is unavailable" });
    expect(formatBatchSummary({ ...base, saved: 1, failed: 1 }).tone).toBe("warning");
  });
});

describe("popup.html multi-item picker markup and styles", () => {
  const html = readFileSync(resolve(EXT_ROOT, "src/popup/popup.html"), "utf8");
  const css = readFileSync(resolve(EXT_ROOT, "src/popup/popup.css"), "utf8");

  test("the picker sits at the top of the save form, hidden until results arrive", () => {
    const form = html.indexOf('id="save-page-form"');
    const picker = html.indexOf('id="multi-picker"');
    const collection = html.indexOf('id="collection-select"');
    expect(form).toBeGreaterThan(-1);
    expect(picker).toBeGreaterThan(form);
    expect(collection).toBeGreaterThan(picker);
    expect(html).toMatch(/id="multi-picker"\s+class="multi-picker hidden"/);
    expect(html).toContain("Select items to save");
    expect(html).toMatch(/<ul id="multi-list" class="multi-list"/);
    expect(html).toMatch(/id="multi-selected-count"/);
    expect(html).toMatch(/id="multi-toggle-all-btn" type="button" class="link-btn">Select all</);
    expect(html).toMatch(/id="multi-fallback-single-btn" type="button" class="link-btn link-muted"/);
    expect(html).toContain("Save this search page as a single webpage instead");
  });

  test("the MV3 CSP allows no inline script, style, handler, or eval", () => {
    expect(html).not.toMatch(/<style[\s>]/i);
    expect(html).not.toMatch(/\sstyle\s*=/i);
    expect(html).not.toMatch(/\son[a-z]+\s*=/i);
    expect(html).not.toMatch(/<script(?![^>]*\ssrc=)[^>]*>/i);
    const source = readFileSync(resolve(EXT_ROOT, "src/popup/popup.ts"), "utf8");
    expect(source).not.toMatch(/\beval\s*\(|new Function\s*\(|\.innerHTML\s*=/);
  });

  test("the list scrolls at about 200px and draws only from theme variables that dark mode redefines", () => {
    const list = css.slice(css.indexOf(".multi-list {"));
    expect(list.slice(0, list.indexOf("}"))).toContain("max-height: 200px");
    const picker = css.slice(css.indexOf("/* Multi-item picker"), css.indexOf("/* Spinner */"));
    expect(picker).not.toMatch(/#[0-9a-f]{3,8}\b|rgba?\(/i);
    for (const selector of [".multi-row", ".link-btn", ".link-muted", ".multi-item-sub", ".is-selected"]) {
      expect(picker).toContain(selector);
    }
    expect(css).toContain("@media (prefers-color-scheme: dark)");
  });
});

describe("getAvailableUpdateVersion", () => {
  test("returns null when version and version_name match", () => {
    expect(getAvailableUpdateVersion({ version: "0.9.4" }, { version: "0.9.4" })).toBeNull();
    expect(
      getAvailableUpdateVersion(
        { version: "0.9.4", version_name: "0.9.4-beta.1" },
        { version: "0.9.4", version_name: "0.9.4-beta.1" },
      ),
    ).toBeNull();
  });

  test("returns the disk short version when version differs", () => {
    expect(getAvailableUpdateVersion({ version: "0.9.3" }, { version: "0.9.4" })).toBe("0.9.4");
    expect(
      getAvailableUpdateVersion(
        { version: "0.9.3" },
        { version: "0.9.4.1", version_name: "0.9.4-beta.1" },
      ),
    ).toBe("0.9.4.1");
  });

  test("returns the disk short version when only version_name differs", () => {
    expect(
      getAvailableUpdateVersion(
        { version: "0.9.4", version_name: "0.9.4-beta.1" },
        { version: "0.9.4", version_name: "0.9.4-beta.2" },
      ),
    ).toBe("0.9.4");
    expect(
      getAvailableUpdateVersion(
        { version: "0.9.4", version_name: "0.9.4-beta.1" },
        { version: "0.9.4" },
      ),
    ).toBe("0.9.4");
  });

  test("returns null for malformed manifests", () => {
    expect(getAvailableUpdateVersion(null, { version: "0.9.4" })).toBeNull();
    expect(getAvailableUpdateVersion({ version: "0.9.4" }, null)).toBeNull();
    expect(getAvailableUpdateVersion({ version: "0.9.4" }, {})).toBeNull();
    expect(getAvailableUpdateVersion({ version: "0.9.4" }, { version: 123 })).toBeNull();
  });
});

describe("popup update notice", () => {
  type FakeNode = Record<string, any>;
  const originalDocument = (globalThis as { document?: unknown }).document;
  const originalChrome = (globalThis as { chrome?: unknown }).chrome;
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    (globalThis as { document?: unknown }).document = originalDocument;
    (globalThis as { chrome?: unknown }).chrome = originalChrome;
    globalThis.fetch = originalFetch;
  });

  async function mountWithManifest(
    runningManifest: unknown,
    fetchImpl: () => Promise<unknown>,
  ) {
    let reloads = 0;
    const settings = { ...DEFAULT_SETTINGS };
    globalThis.fetch = fetchImpl as typeof fetch;
    (globalThis as { chrome?: unknown }).chrome = {
      runtime: {
        lastError: undefined,
        getManifest: () => runningManifest,
        getURL: (p: string) => `chrome-extension://test/${p}`,
        reload: () => {
          reloads += 1;
        },
        sendMessage: (msg: Record<string, unknown>, cb: (res: unknown) => void) => {
          if (msg.type === "zinc:getSettings") return cb({ ok: true, settings });
          if (msg.type === "zinc:getState") {
            return cb({
              ok: true,
              mode: "desktop",
              collections: [],
              recentSaves: [],
              activeTab: { id: 7, url: "https://journal.example/paper", title: "Paper" },
              settings,
            });
          }
          return cb({ ok: true });
        },
      },
      tabs: { query: (_info: unknown, cb: (tabs: Array<{ id: number }>) => void) => cb([{ id: 7 }]) },
    };

    const nodes: Record<string, FakeNode> = {};
    const makeNode = (id = ""): FakeNode => {
      const classes = new Set<string>(id === "update-notice" ? ["update-notice", "hidden"] : []);
      return {
        value: "",
        className: "",
        textContent: "",
        disabled: false,
        classList: {
          toggle(name: string, force?: boolean) {
            const on = force ?? !classes.has(name);
            if (on) classes.add(name);
            else classes.delete(name);
          },
          add: (name: string) => classes.add(name),
          remove: (name: string) => classes.delete(name),
          contains: (name: string) => classes.has(name),
        },
        addEventListener(name: string, fn: unknown) {
          this[name] = fn;
        },
        replaceChildren() { },
        appendChild() { },
        focus() { },
      };
    };
    (globalThis as { document?: unknown }).document = {
      getElementById: (id: string) => (nodes[id] ??= makeNode(id)),
      createElement: () => makeNode(),
      addEventListener() { },
    };

    await initPopup();
    for (let i = 0; i < 20; i++) await Promise.resolve();
    const hidden = (id: string): boolean => nodes[id]!.classList.contains("hidden");
    return { nodes, hidden, getReloads: () => reloads };
  }

  test("shows notice when disk manifest differs and Reload calls chrome.runtime.reload", async () => {
    const { nodes, hidden, getReloads } = await mountWithManifest(
      { version: "0.9.3" },
      async () => ({ ok: true, json: async () => ({ version: "0.9.4" }) }),
    );
    expect(hidden("update-notice")).toBe(false);
    expect(nodes["update-notice-text"]!.textContent).toBe("Zinc Web 0.9.4 is ready.");
    expect(nodes["update-reload-btn"]!.disabled).toBe(false);

    nodes["update-reload-btn"]!.click();
    expect(getReloads()).toBe(1);
  });

  test("stays hidden when manifests match", async () => {
    const { hidden } = await mountWithManifest(
      { version: "0.9.4" },
      async () => ({ ok: true, json: async () => ({ version: "0.9.4" }) }),
    );
    expect(hidden("update-notice")).toBe(true);
  });

  test("stays hidden when fetch fails or returns bad JSON", async () => {
    const failed = await mountWithManifest(
      { version: "0.9.3" },
      async () => {
        throw new Error("network error");
      },
    );
    expect(failed.hidden("update-notice")).toBe(true);

    const badJson = await mountWithManifest(
      { version: "0.9.3" },
      async () => ({
        ok: true,
        json: async () => {
          throw new SyntaxError("invalid json");
        },
      }),
    );
    expect(badJson.hidden("update-notice")).toBe(true);
  });
});

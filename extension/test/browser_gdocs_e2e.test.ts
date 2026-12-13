// SPDX-License-Identifier: Apache-2.0

/**
 * Real-browser end-to-end UI tests for Zinc citation workflows in Chromium over CDP.
 *
 * Covers:
 * 1. Real Chromium Google Docs editor harness running the compiled Chrome MV3 `gdocs_cite.js`
 *    bundle (shadow-DOM floating pill, Cite picker modal, Ctrl+Alt+C shortcut, live `/api/cite/*`
 *    search & formatting, `#zn-cite:v1:` anchor insertion, reordering, APA -> Vancouver restyling,
 *    and `#zn-bib:start`..`#zn-bib:end` bibliography rendering).
 * 2. Real Chromium rich-text browser editor (`contenteditable`, Gmail/Notion-style) proving
 *    browser DOM serialization preserves `#zn-cite:v1:` anchors across reorder & refresh, plus
 *    plain-text Notepad (`<textarea>`) paste verifying clean plain text with zero HTML tags.
 */

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

import { buildExtension } from "../build.ts";
import {
	formatCitationPreviewLocal,
	normalizePreviewRefType,
	type GdocsCiteItem,
} from "../src/gdocs_cite_core.ts";
import { DEFAULT_SETTINGS, type CiteSearchItem, type CiteStyleSummary } from "../src/types.ts";

const EXT_ROOT = resolve(import.meta.dir, "..");

// ---------------------------------------------------------------------------
// Chromium Binary Discovery
// ---------------------------------------------------------------------------

export function findChromiumBinary(): string | null {
	const candidates = [
		process.env.CHROME_BIN,
		"/usr/bin/microsoft-edge-stable",
		"/usr/bin/google-chrome",
		"/usr/bin/chromium",
		"/snap/bin/chromium",
	];
	for (const candidate of candidates) {
		if (candidate && candidate.trim().length > 0 && existsSync(candidate.trim())) {
			return candidate.trim();
		}
	}
	return null;
}

const CHROMIUM_BIN = findChromiumBinary();

// ---------------------------------------------------------------------------
// Minimal Pure-Bun CDP Client (Zero External Dependencies)
// ---------------------------------------------------------------------------

interface CdpMessage {
	id?: number;
	method?: string;
	params?: Record<string, unknown>;
	result?: Record<string, unknown>;
	error?: { code?: number; message?: string };
}

class CdpSession {
	private ws: WebSocket;
	private nextId = 0;
	private pending = new Map<
		number,
		{ resolve: (val: Record<string, unknown>) => void; reject: (err: Error) => void }
	>();
	private eventListeners = new Map<string, Array<(params: Record<string, unknown>) => void>>();

	private constructor(ws: WebSocket) {
		this.ws = ws;
		ws.onmessage = (ev) => {
			const msg = JSON.parse(String(ev.data)) as CdpMessage;
			if (typeof msg.id === "number") {
				const entry = this.pending.get(msg.id);
				if (!entry) return;
				this.pending.delete(msg.id);
				if (msg.error) {
					entry.reject(new Error(`CDP error (${msg.error.code ?? "?"}): ${msg.error.message ?? "unknown"}`));
				} else {
					entry.resolve(msg.result ?? {});
				}
				return;
			}
			if (msg.method) {
				const listeners = this.eventListeners.get(msg.method);
				if (listeners) {
					for (const listener of listeners) {
						listener(msg.params ?? {});
					}
				}
			}
		};
	}

	static async connect(wsUrl: string): Promise<CdpSession> {
		const ws = new WebSocket(wsUrl);
		await new Promise<void>((res, rej) => {
			const timer = setTimeout(() => rej(new Error(`Timed out connecting to CDP: ${wsUrl}`)), 10_000);
			ws.onopen = () => {
				clearTimeout(timer);
				res();
			};
			ws.onerror = (err) => {
				clearTimeout(timer);
				rej(new Error(`CDP WebSocket error: ${String(err)}`));
			};
		});
		return new CdpSession(ws);
	}

	on(method: string, listener: (params: Record<string, unknown>) => void): () => void {
		const existing = this.eventListeners.get(method) ?? [];
		existing.push(listener);
		this.eventListeners.set(method, existing);
		return () => {
			const list = this.eventListeners.get(method);
			if (!list) return;
			const idx = list.indexOf(listener);
			if (idx !== -1) list.splice(idx, 1);
		};
	}

	send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>> {
		const id = ++this.nextId;
		return new Promise((res, rej) => {
			const timer = setTimeout(() => {
				this.pending.delete(id);
				rej(new Error(`CDP command timed out: ${method}`));
			}, 15_000);
			this.pending.set(id, {
				resolve: (v) => {
					clearTimeout(timer);
					res(v);
				},
				reject: (e) => {
					clearTimeout(timer);
					rej(e);
				},
			});
			this.ws.send(JSON.stringify({ id, method, params: params ?? {} }));
		});
	}

	async evaluate<T = unknown>(expression: string, awaitPromise = true): Promise<T> {
		const res = await this.send("Runtime.evaluate", {
			expression,
			awaitPromise,
			returnByValue: true,
		});
		const exceptionDetails = res.exceptionDetails as
			| { text?: string; exception?: { description?: string } }
			| undefined;
		if (exceptionDetails) {
			const msg =
				exceptionDetails.exception?.description ??
				exceptionDetails.text ??
				"Unknown Runtime.evaluate exception";
			throw new Error(`Browser Runtime.evaluate failed: ${msg}`);
		}
		const resultObj = res.result as { value?: T } | undefined;
		return resultObj?.value as T;
	}

	async waitFor<T>(
		predicateExpr: string,
		timeoutMs = 8_000,
		label = "condition",
	): Promise<T> {
		const deadline = Date.now() + timeoutMs;
		let lastErr: unknown = null;
		while (Date.now() < deadline) {
			try {
				const value = await this.evaluate<T>(predicateExpr);
				if (value) return value;
			} catch (err) {
				lastErr = err;
			}
			await Bun.sleep(60);
		}
		throw new Error(
			`Timed out waiting for ${label} after ${timeoutMs}ms${lastErr ? ` (${String(lastErr)})` : ""}`,
		);
	}

	close(): void {
		for (const [, entry] of this.pending) {
			entry.reject(new Error("CDP session closed"));
		}
		this.pending.clear();
		try {
			this.ws.close();
		} catch {
			// ignore close error
		}
	}
}

interface LaunchedBrowser {
	cdp: CdpSession;
	close: () => Promise<void>;
}

async function launchHeadlessBrowser(binaryPath: string): Promise<LaunchedBrowser> {
	const userDataDir = mkdtempSync(join(tmpdir(), "zinc-cdp-profile-"));
	const proc = Bun.spawn(
		[
			binaryPath,
			"--headless=new",
			"--no-sandbox",
			"--disable-gpu",
			"--disable-dev-shm-usage",
			"--no-first-run",
			"--no-default-browser-check",
			"--remote-debugging-port=0",
			`--user-data-dir=${userDataDir}`,
			"about:blank",
		],
		{ stdout: "pipe", stderr: "pipe" },
	);

	try {
		const reader = proc.stderr.getReader();
		const decoder = new TextDecoder();
		let stderrBuf = "";
		let browserWsUrl = "";
		const deadline = Date.now() + 15_000;

		while (!browserWsUrl && Date.now() < deadline) {
			const remaining = Math.max(100, deadline - Date.now());
			const chunk = await Promise.race([
				reader.read(),
				new Promise<{ done: true; value: undefined }>((res) =>
					setTimeout(() => res({ done: true, value: undefined }), remaining),
				),
			]);
			if (chunk.value) {
				stderrBuf += decoder.decode(chunk.value, { stream: true });
				const match = stderrBuf.match(/DevTools listening on (ws:\/\/\S+)/);
				if (match) {
					browserWsUrl = match[1]!;
					break;
				}
			}
			if (chunk.done) break;
		}
		reader.releaseLock();

		if (!browserWsUrl) {
			throw new Error(`Chromium did not emit DevTools WebSocket URL. Stderr:\n${stderrBuf}`);
		}

		const httpBase = browserWsUrl.replace(/^ws:/, "http:").replace(/\/devtools\/browser\/.*$/, "");
		let pageWsUrl = "";
		for (let attempt = 0; attempt < 25; attempt++) {
			const resp = await fetch(`${httpBase}/json/list`);
			const targets = (await resp.json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
			const page = targets.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
			if (page?.webSocketDebuggerUrl) {
				pageWsUrl = page.webSocketDebuggerUrl;
				break;
			}
			await Bun.sleep(80);
		}
		if (!pageWsUrl) {
			throw new Error(`No page target exposed at ${httpBase}/json/list`);
		}

		const cdp = await CdpSession.connect(pageWsUrl);
		await cdp.send("Page.enable");
		await cdp.send("Runtime.enable");
		await cdp.send("Emulation.setDeviceMetricsOverride", {
			width: 1280,
			height: 820,
			deviceScaleFactor: 1,
			mobile: false,
		});

		const close = async () => {
			cdp.close();
			try {
				proc.kill("SIGTERM");
			} catch {
				// already exited
			}
			await Promise.race([proc.exited, Bun.sleep(3_000)]);
			try {
				proc.kill("SIGKILL");
			} catch {
				// already exited
			}
			rmSync(userDataDir, { recursive: true, force: true });
		};

		return { cdp, close };
	} catch (err) {
		try {
			proc.kill("SIGKILL");
		} catch {
			// ignore
		}
		await Promise.race([proc.exited, Bun.sleep(1_000)]);
		rmSync(userDataDir, { recursive: true, force: true });
		throw err;
	}
}

// ---------------------------------------------------------------------------
// Realistic Local Citation Backend & Test Harness Pages
// ---------------------------------------------------------------------------

interface SampleRef extends CiteSearchItem {
	authorShort: string;
	apaBib: string;
	vancouverBib: string;
}

const SAMPLE_REFS: SampleRef[] = [
	{
		key: "SMITH2020",
		title: "Clinical Outcomes of Normothermic Machine Perfusion",
		itemType: "journalArticle",
		creators: "Smith, A.",
		authorShort: "Smith",
		year: "2020",
		publication: "The Lancet",
		citekey: "smith2020a",
		apaBib: "Smith, A. (2020). Clinical Outcomes of Normothermic Machine Perfusion. <i>The Lancet</i>, 395(10224), 412–420.",
		vancouverBib: "Smith A. Clinical Outcomes of Normothermic Machine Perfusion. Lancet. 2020;395(10224):412-420.",
	},
	{
		key: "JONES2021",
		title: "Biostatistical Methods for Longitudinal Clinical Trials",
		itemType: "journalArticle",
		creators: "Jones, B.",
		authorShort: "Jones",
		year: "2021",
		publication: "NEJM",
		citekey: "jones2021",
		apaBib: "Jones, B. (2021). Biostatistical Methods for Longitudinal Clinical Trials. <i>NEJM</i>, 384(12), 1105–1114.",
		vancouverBib: "Jones B. Biostatistical Methods for Longitudinal Clinical Trials. NEJM. 2021;384(12):1105-1114.",
	},
	{
		key: "PATEL2023",
		title: "Adaptive Trial Designs in Modern Surgery",
		itemType: "journalArticle",
		creators: "Patel, R.",
		authorShort: "Patel",
		year: "2023",
		publication: "BMJ",
		citekey: "patel2023",
		apaBib: "Patel, R. (2023). Adaptive Trial Designs in Modern Surgery. <i>BMJ</i>, 381, e074102.",
		vancouverBib: "Patel R. Adaptive Trial Designs in Modern Surgery. BMJ. 2023;381:e074102.",
	},
];

const SAMPLE_STYLES: CiteStyleSummary[] = [
	{ id: "apa", title: "APA 7th edition", category: "author-date" },
	{ id: "vancouver", title: "Vancouver", category: "numeric" },
	{ id: "nature", title: "Nature", category: "numeric" },
	{ id: "ieee", title: "IEEE", category: "numeric" },
];

function lookupRef(keyOrId: string): SampleRef | undefined {
	const needle = keyOrId.trim().toLowerCase();
	return SAMPLE_REFS.find(
		(r) => r.key.toLowerCase() === needle || (r.citekey?.toLowerCase() ?? "") === needle,
	);
}

interface RawClusterInput {
	id?: string;
	items?: Array<GdocsCiteItem & { id?: string }>;
}

function formatDocumentCitations(body: {
	style?: string;
	wantBibliography?: boolean;
	citations?: Array<RawClusterInput | GdocsCiteItem[]>;
	clusters?: Array<RawClusterInput | GdocsCiteItem[]>;
}): {
	citations: string[];
	bibliography: string;
	style: string;
	engine: string;
	citationCount: number;
} {
	const style = (body.style ?? "apa").trim().toLowerCase() || "apa";
	const rawClusters = body.citations ?? body.clusters ?? [];
	const normalized: Array<Array<{ key: string; locator?: string }>> = rawClusters.map((entry) => {
		const list = Array.isArray(entry) ? entry : (entry.items ?? []);
		return list
			.map((it) => ({
				key: String(it.key ?? it.id ?? "").trim(),
				locator: it.locator,
			}))
			.filter((it) => it.key.length > 0);
	});

	const appearanceOrder: SampleRef[] = [];
	const numberByKey = new Map<string, number>();

	for (const cluster of normalized) {
		for (const item of cluster) {
			const ref = lookupRef(item.key);
			if (ref && !numberByKey.has(ref.key)) {
				appearanceOrder.push(ref);
				numberByKey.set(ref.key, appearanceOrder.length);
			}
		}
	}

	const isNumeric = style === "vancouver" || style === "ieee" || style === "nature";
	const citations = normalized.map((cluster) => {
		if (isNumeric) {
			const nums = cluster
				.map((it) => {
					const ref = lookupRef(it.key);
					return ref ? numberByKey.get(ref.key) ?? 0 : 0;
				})
				.filter((n) => n > 0);
			return `[${nums.join(", ")}]`;
		}
		const parts = cluster.map((it) => {
			const ref = lookupRef(it.key);
			if (!ref) return it.key;
			return it.locator ? `${ref.authorShort}, ${ref.year}, p. ${it.locator}` : `${ref.authorShort}, ${ref.year}`;
		});
		return `(${parts.join("; ")})`;
	});

	let bibliography = "";
	if (body.wantBibliography !== false && appearanceOrder.length > 0) {
		if (isNumeric) {
			const entries = appearanceOrder
				.map((ref, idx) => `<div class="csl-entry">${idx + 1}. ${ref.vancouverBib}</div>`)
				.join("");
			bibliography = `<div class="csl-bib-body"><h3>References</h3>${entries}</div>`;
		} else {
			const sorted = [...appearanceOrder].sort((a, b) => a.authorShort.localeCompare(b.authorShort));
			const entries = sorted
				.map((ref) => `<div class="csl-entry">${ref.apaBib}</div>`)
				.join("");
			bibliography = `<div class="csl-bib-body"><h3>References</h3>${entries}</div>`;
		}
	}

	return {
		citations,
		bibliography,
		style,
		engine: "citeproc-rs",
		citationCount: citations.length,
	};
}

function buildGoogleDocsHarnessHtml(): string {
	return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Clinical Trial Manuscript — Google Docs</title>
<style>
  body { margin: 0; font-family: "Segoe UI", Roboto, Arial, sans-serif; background: #f1f3f4; color: #202124; }
  .docs-chrome { background: #ffffff; border-bottom: 1px solid #dadce0; padding: 12px 24px; display: flex; align-items: center; gap: 14px; }
  .docs-logo { width: 28px; height: 28px; border-radius: 6px; background: #4285f4; color: #fff; font-weight: 700; display: grid; place-items: center; }
  .docs-title { font-size: 16px; font-weight: 600; }
  .docs-badge { font-size: 11px; color: #5f6368; background: #f1f3f4; border-radius: 999px; padding: 3px 10px; }
  .docs-canvas { display: flex; justify-content: center; padding: 28px 16px 96px; }
  .kix-appview-editor {
    width: 780px;
    min-height: 540px;
    background: #ffffff;
    border: 1px solid #dadce0;
    box-shadow: 0 2px 10px rgba(0,0,0,0.06);
    padding: 56px 64px;
    font-size: 15px;
    line-height: 1.65;
    outline: none;
  }
  .kix-appview-editor h1 { font-size: 22px; margin-top: 0; }
  .kix-appview-editor .csl-bib-body { margin-top: 28px; padding-top: 14px; border-top: 1px solid #e0e0e0; font-size: 13.5px; }
  .kix-appview-editor .csl-entry { margin: 6px 0; }
  iframe.docs-texteventtarget-iframe { position: fixed; left: -9999px; top: 0; width: 2px; height: 2px; border: 0; }
</style>
</head>
<body>
  <header class="docs-chrome">
    <div class="docs-logo">D</div>
    <div class="docs-title">Clinical Trial Manuscript</div>
    <span class="docs-badge">Google Docs Harness · Zinc E2E</span>
  </header>
  <main class="docs-canvas">
    <div id="editor" class="kix-appview-editor" contenteditable="true">
      <h1>Normothermic Machine Perfusion Outcomes</h1>
      <p id="p1">Early organ preservation trials demonstrated significant graft survival benefits </p>
      <p id="p2">Subsequent longitudinal statistical analyses confirmed durable clinical gains </p>
    </div>
  </main>
  <iframe class="docs-texteventtarget-iframe" aria-hidden="true"></iframe>

  <script>
    (function () {
      // 1. In-page rich clipboard bridge backing navigator.clipboard.write / read deterministically.
      const clipStore = { html: "", text: "" };
      window.__zincTestClipboard = clipStore;

      class BridgeClipboardItem {
        constructor(items) {
          this._items = items;
          this.types = Object.keys(items);
        }
        async getType(type) {
          const v = this._items[type];
          if (!v) throw new Error("Missing clipboard type: " + type);
          return v instanceof Blob ? v : new Blob([String(v)], { type });
        }
      }
      window.ClipboardItem = BridgeClipboardItem;

      const clipboardBridge = {
        async write(items) {
          const first = Array.isArray(items) ? items[0] : null;
          if (!first) return;
          if (first.types.includes("text/html")) {
            clipStore.html = await (await first.getType("text/html")).text();
          }
          if (first.types.includes("text/plain")) {
            clipStore.text = await (await first.getType("text/plain")).text();
          }
        },
        async read() {
          const map = {};
          if (clipStore.html) map["text/html"] = new Blob([clipStore.html], { type: "text/html" });
          if (clipStore.text) map["text/plain"] = new Blob([clipStore.text], { type: "text/plain" });
          return Object.keys(map).length > 0 ? [new BridgeClipboardItem(map)] : [];
        },
        async writeText(text) {
          clipStore.text = String(text ?? "");
        },
        async readText() {
          return clipStore.text;
        },
      };
      Object.defineProperty(navigator, "clipboard", {
        value: clipboardBridge,
        configurable: true,
      });

      // 2. Wire Google Docs texteventtarget iframe paste -> visible .kix-appview-editor surface.
      const editor = document.getElementById("editor");
      const iframe = document.querySelector("iframe.docs-texteventtarget-iframe");
      const iDoc = iframe.contentDocument;
      iDoc.open();
      iDoc.write('<!doctype html><html><body contenteditable="true"></body></html>');
      iDoc.close();

      window.__zincTargetParagraph = "p1";
      window.__zincFullDocSelected = false;

      window.__zincSelectAllAndCopy = async function () {
        window.__zincFullDocSelected = true;
        document.querySelectorAll(".kix-selection-overlay").forEach((el) => el.remove());
        for (let i = 0; i < 2; i++) {
          const overlay = document.createElement("div");
          overlay.className = "kix-selection-overlay";
          overlay.style.display = "none";
          document.body.appendChild(overlay);
        }
        clipStore.html = editor.innerHTML;
        clipStore.text = editor.innerText;
        return clipStore.html;
      };

      const applyPastedHtml = (html, plain) => {
        if (window.__zincFullDocSelected) {
          editor.innerHTML = html || plain;
          window.__zincFullDocSelected = false;
          document.querySelectorAll(".kix-selection-overlay").forEach((el) => el.remove());
          return true;
        }
        const target = document.getElementById(window.__zincTargetParagraph) || editor.lastElementChild || editor;
        const tpl = document.createElement("template");
        tpl.innerHTML = html || plain;
        target.appendChild(tpl.content);
        return true;
      };

      iDoc.body.addEventListener("paste", (ev) => {
        const html = ev.clipboardData?.getData("text/html") || clipStore.html;
        const plain = ev.clipboardData?.getData("text/plain") || clipStore.text;
        if (html || plain) {
          ev.preventDefault();
          applyPastedHtml(html, plain);
        }
      });

      // 3. Lightweight chrome.runtime.sendMessage + chrome.storage.local bridge -> HTTP /api/cite/* & /api/ui/theme
      const storageState = {};
      const storageListeners = new Set();
      window.__zincRpcCalls = [];
      window.__zincStorageState = storageState;
      window.__zincEmitStorageChange = function (key, newValue) {
        const oldValue = storageState[key];
        storageState[key] = newValue;
        for (const cb of storageListeners) {
          cb({ [key]: { oldValue, newValue } }, "local");
        }
      };

      window.chrome = {
        storage: {
          local: {
            async get(keys) {
              if (typeof keys === "string") {
                return { [keys]: storageState[keys] };
              }
              return { ...storageState };
            },
            async set(items) {
              const changes = {};
              for (const [k, v] of Object.entries(items)) {
                changes[k] = { oldValue: storageState[k], newValue: v };
                storageState[k] = v;
              }
              for (const cb of storageListeners) {
                cb(changes, "local");
              }
            },
            async remove(keys) {
              const list = Array.isArray(keys) ? keys : [keys];
              const changes = {};
              for (const k of list) {
                changes[k] = { oldValue: storageState[k], newValue: undefined };
                delete storageState[k];
              }
              for (const cb of storageListeners) {
                cb(changes, "local");
              }
            },
          },
          onChanged: {
            addListener(cb) { storageListeners.add(cb); },
            removeListener(cb) { storageListeners.delete(cb); },
          },
        },
        runtime: {
          id: "zinc-e2e-chrome-mv3",
          async sendMessage(msg) {
            window.__zincRpcCalls.push(msg);
            if (!msg || typeof msg !== "object") {
              return { ok: false, error: "Invalid message" };
            }
            if (msg.type === "zinc:gdocs:uiTheme") {
              const resp = await fetch("/api/ui/theme");
              const data = await resp.json();
              return { ok: resp.ok, mode: "desktop", data };
            }
            if (msg.type === "zinc:gdocs:citeStyles") {
              const resp = await fetch("/api/cite/styles");
              const styles = await resp.json();
              return { ok: resp.ok, mode: "desktop", data: { styles } };
            }
            if (msg.type === "zinc:gdocs:citeSearch") {
              const q = encodeURIComponent(String(msg.query ?? ""));
              const limit = encodeURIComponent(String(msg.limit ?? 20));
              const resp = await fetch("/api/cite/search?q=" + q + "&limit=" + limit);
              const data = await resp.json();
              return { ok: resp.ok, mode: "desktop", data };
            }
            if (msg.type === "zinc:gdocs:citeDocument") {
              const resp = await fetch("/api/cite/document", {
                method: "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify({
                  style: msg.style,
                  format: msg.format ?? "html",
                  wantBibliography: msg.wantBibliography ?? true,
                  citations: msg.citations ?? msg.clusters ?? [],
                }),
              });
              const data = await resp.json();
              return { ok: resp.ok, mode: "desktop", data };
            }
            return { ok: false, error: "Unsupported message type: " + String(msg.type) };
          },
        },
      };
    })();
  </script>
</body>
</html>`;
}

function buildRichEditorHarnessHtml(coreBundleJs: string): string {
	return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Webmail & Rich Browser Editor — Zinc E2E</title>
<style>
  body { font-family: system-ui, sans-serif; margin: 24px; background: #fafafa; }
  #rich-editor { min-height: 240px; border: 1px solid #cbd5e1; border-radius: 8px; padding: 16px; background: #fff; }
</style>
</head>
<body>
  <h2>Rich Browser Editor (Gmail / Notion-style)</h2>
  <div id="rich-editor" contenteditable="true"></div>
  <script type="module">
${coreBundleJs}
window.__zincCiteCore = {
  wrapCitationHtmlWithAnchor,
  extractCitationAnchorsFromHtml,
  refreshHtmlWithFormattedClusters,
  htmlToPlainText,
};
  </script>
</body>
</html>`;
}

function buildNotepadHarnessHtml(): string {
	return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Plain-Text Notepad — Zinc E2E</title>
<style>
  body { font-family: monospace; margin: 24px; }
  #notepad { width: 100%; height: 260px; font-family: monospace; font-size: 14px; padding: 12px; }
</style>
</head>
<body>
  <h2>Plain-Text Notepad</h2>
  <textarea id="notepad" placeholder="Write plain text notes..."></textarea>
  <script>
    const ta = document.getElementById("notepad");
    ta.addEventListener("paste", (ev) => {
      const plain = ev.clipboardData?.getData("text/plain");
      if (typeof plain === "string") {
        ev.preventDefault();
        const start = ta.selectionStart ?? ta.value.length;
        const end = ta.selectionEnd ?? ta.value.length;
        ta.value = ta.value.slice(0, start) + plain + ta.value.slice(end);
      }
    });
  </script>
</body>
</html>`;
}

// ---------------------------------------------------------------------------
// Test Suite
// ---------------------------------------------------------------------------

const describeChromium = CHROMIUM_BIN ? describe : describe.skip;

const DESKTOP_LIGHT_THEME = {
	available: true,
	dark: false,
	name: "Quiet Paper",
	canvas: "#f7f6f3",
	topbar: "#f1efea",
	card: "#ffffff",
	page: "#fbfaf8",
	muted: "#f4f2ee",
	ink: "#23221f",
	ink2: "#4a4740",
	ink3: "#6b675f",
	border: "#e4e1da",
	borderSoft: "#ece9e3",
	input: "#d2cec5",
	secondary: "#f1efea",
	secondaryHover: "#e7e4dc",
	secondaryInk: "#3b3934",
	primary: "#2b5fa8",
	primaryDeep: "#1d467f",
	onPrimary: "#ffffff",
	primarySoft: "#eef3fa",
	primaryTint: "#e3ecf9",
	primaryLine: "#c9d7ec",
	journal: "#1f7a62",
	ruleTop: "#c0532e",
	errorSoft: "#fbe9e8",
	errorInk: "#b32a24",
};

const DESKTOP_DARK_THEME = {
	available: true,
	dark: true,
	name: "Rosé Pine",
	canvas: "#191724",
	topbar: "#1f1d2e",
	card: "#26233a",
	page: "#1f1d2e",
	muted: "#2a273f",
	ink: "#e0def4",
	ink2: "#c4c0dc",
	ink3: "#908caa",
	border: "#403d52",
	borderSoft: "#312e45",
	input: "#524f67",
	secondary: "#26233a",
	secondaryHover: "#312e45",
	secondaryInk: "#e0def4",
	primary: "#c4a7e7",
	primaryDeep: "#d9c2f4",
	onPrimary: "#191724",
	primarySoft: "#2d2842",
	primaryTint: "#393354",
	primaryLine: "#564d7a",
	journal: "#9ccfd8",
	ruleTop: "#eb6f92",
	errorSoft: "#3d2230",
	errorInk: "#eb6f92",
};

describeChromium("Real Chromium CDP E2E — Google Docs, Rich Browser Editor & Notepad", () => {
	let tmpDir = "";
	let gdocsBundleJs = "";
	let coreBundleJs = "";
	let server: ReturnType<typeof Bun.serve> | null = null;
	let serverPort = 0;
	let activeDesktopTheme: Record<string, unknown> = DESKTOP_LIGHT_THEME;

	beforeAll(async () => {
		tmpDir = mkdtempSync(join(tmpdir(), "zinc-browser-e2e-"));
		const extOutDir = join(tmpDir, "chrome-mv3");

		// 1. Build the REAL Chrome MV3 extension bundle (gdocs_cite.js + background.js + manifest.json).
		await buildExtension({
			outDir: extOutDir,
			readerOnly: false,
			firefox: false,
			minify: false,
		});

		expect(existsSync(join(extOutDir, "gdocs_cite.js"))).toBe(true);
		expect(existsSync(join(extOutDir, "background.js"))).toBe(true);
		expect(existsSync(join(extOutDir, "manifest.json"))).toBe(true);
		gdocsBundleJs = readFileSync(join(extOutDir, "gdocs_cite.js"), "utf8");

		// 2. Bundle `gdocs_cite_core.ts` as browser ESM for the rich-editor DOM test.
		const coreBuild = await Bun.build({
			entrypoints: [join(EXT_ROOT, "src", "gdocs_cite_core.ts")],
			target: "browser",
			format: "esm",
			minify: false,
		});
		expect(coreBuild.success).toBe(true);
		coreBundleJs = await coreBuild.outputs[0]!.text();

		// 3. Start real local HTTP server on 127.0.0.1:0.
		server = Bun.serve({
			hostname: "127.0.0.1",
			port: 0,
			async fetch(req) {
				const url = new URL(req.url);
				const path = url.pathname;

				if (path === "/document/d/test-e2e-doc/edit") {
					return new Response(buildGoogleDocsHarnessHtml(), {
						status: 200,
						headers: { "Content-Type": "text/html; charset=utf-8" },
					});
				}
				if (path === "/rich-editor") {
					return new Response(buildRichEditorHarnessHtml(coreBundleJs), {
						status: 200,
						headers: { "Content-Type": "text/html; charset=utf-8" },
					});
				}
				if (path === "/options/options.html") {
					const rawHtml = readFileSync(join(extOutDir, "options", "options.html"), "utf8");
					const shim = `<script>
window.chrome = {
  runtime: {
    sendMessage: async (msg) => {
      if (!msg || typeof msg !== "object") return { ok: false };
      if (msg.type === "zinc:getSettings") {
        return { ok: true, settings: window.__zincMockSettings };
      }
      if (msg.type === "zinc:saveSettings") {
        window.__zincMockSettings = { ...window.__zincMockSettings, ...msg.settings };
        return { ok: true, settings: window.__zincMockSettings };
      }
      if (msg.type === "zinc:getState") {
        return { ok: true, mode: "desktop", desktopVersion: "0.6.0", collections: [], recentSaves: [] };
      }
      if (msg.type === "zinc:getTranslatorStatus") {
        return { ok: true, status: { installed: false, availableCount: 0, indexedCount: 0, cachedCount: 0, cacheBytes: 0, stale: false } };
      }
      if (msg.type === "zinc:options:citeStyles") {
        const res = await fetch("/api/cite/styles");
        return { ok: true, mode: "desktop", data: { styles: await res.json() } };
      }
      if (msg.type === "zinc:options:citePreview") {
        const res = await fetch("/api/options/preview", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ style: msg.style, engine: msg.engine, refType: msg.refType }),
        });
        return { ok: true, mode: "desktop", data: await res.json() };
      }
      return { ok: true };
    },
  },
};
window.__zincMockSettings = ${JSON.stringify({ ...DEFAULT_SETTINGS, citeEngine: "citeproc-rs", citeStyle: "apa" })};
</script>`;
					return new Response(rawHtml.replace('<script type="module" src="options.js"></script>', `${shim}\n    <script type="module" src="options.js"></script>`), {
						status: 200,
						headers: { "Content-Type": "text/html; charset=utf-8" },
					});
				}
				if (path === "/options/options.css") {
					return new Response(readFileSync(join(extOutDir, "options", "options.css"), "utf8"), {
						status: 200,
						headers: { "Content-Type": "text/css; charset=utf-8" },
					});
				}
				if (path === "/options/options.js") {
					return new Response(readFileSync(join(extOutDir, "options", "options.js"), "utf8"), {
						status: 200,
						headers: { "Content-Type": "application/javascript; charset=utf-8" },
					});
				}
				if (path === "/api/options/preview" && req.method === "POST") {
					const body = (await req.json()) as {
						style?: string;
						engine?: string;
						refType?: string;
					};
					const style = typeof body.style === "string" && body.style.trim() ? body.style.trim() : "apa";
					const engine =
						body.engine === "citeproc-js" || body.engine === "hayagriva" || body.engine === "citeproc-rs"
							? body.engine
							: "citeproc-rs";
					const refType = normalizePreviewRefType(body.refType);
					const preview = formatCitationPreviewLocal(style, undefined, refType);
					return Response.json({ ...preview, engine });
				}
				if (path === "/notepad") {
					return new Response(buildNotepadHarnessHtml(), {
						status: 200,
						headers: { "Content-Type": "text/html; charset=utf-8" },
					});
				}
				if (path === "/api/ui/theme") {
					return Response.json(activeDesktopTheme);
				}
				if (path === "/api/cite/styles") {
					return Response.json(SAMPLE_STYLES);
				}
				if (path === "/api/cite/search") {
					const q = (url.searchParams.get("q") ?? "").trim().toLowerCase();
					const limit = Number(url.searchParams.get("limit") ?? "20") || 20;
					const filtered = SAMPLE_REFS.filter((r) => {
						if (!q) return true;
						return (
							r.title.toLowerCase().includes(q) ||
							(r.creators?.toLowerCase() ?? "").includes(q) ||
							(r.year ?? "").includes(q) ||
							(r.citekey?.toLowerCase() ?? "").includes(q)
						);
					}).slice(0, limit);
					return Response.json({
						query: q,
						total: filtered.length,
						items: filtered.map(({ key, title, itemType, creators, year, publication, citekey }) => ({
							key,
							title,
							itemType,
							creators,
							year,
							publication,
							citekey,
						})),
					});
				}
				if (path === "/api/cite/document" && req.method === "POST") {
					const body = (await req.json()) as {
						style?: string;
						wantBibliography?: boolean;
						citations?: Array<RawClusterInput | GdocsCiteItem[]>;
						clusters?: Array<RawClusterInput | GdocsCiteItem[]>;
					};
					return Response.json(formatDocumentCitations(body));
				}

				return new Response("Not Found", { status: 404 });
			},
		});
		serverPort = server.port;
	}, 20_000);

	afterAll(() => {
		server?.stop(true);
		server = null;
		if (tmpDir) {
			rmSync(tmpDir, { recursive: true, force: true });
		}
	});

	test("Google Docs UI: mounts real gdocs_cite.js, inserts 2 citations, reorders, switches to Vancouver, and refreshes bibliography", async () => {
		const browser = await launchHeadlessBrowser(CHROMIUM_BIN!);
		const uncaughtErrors: string[] = [];

		try {
			const { cdp } = browser;

			cdp.on("Runtime.exceptionThrown", (params) => {
				const details = params.exceptionDetails as
					| { text?: string; exception?: { description?: string } }
					| undefined;
				uncaughtErrors.push(details?.exception?.description ?? details?.text ?? "Unknown exception");
			});

			// Intercept https://docs.google.com/* via CDP Fetch and proxy directly to our local Bun.serve server
			// so window.location.href is a true https://docs.google.com/document/d/... URL with zero network calls.
			await cdp.send("Fetch.enable", {
				patterns: [{ urlPattern: "https://docs.google.com/*" }],
			});
			cdp.on("Fetch.requestPaused", (params) => {
				void (async () => {
					const requestId = String(params.requestId ?? "");
					const req = params.request as {
						url: string;
						method: string;
						headers?: Record<string, string>;
						postData?: string;
					};
					try {
						const parsed = new URL(req.url);
						const localUrl = `http://127.0.0.1:${serverPort}${parsed.pathname}${parsed.search}`;
						const resp = await fetch(localUrl, {
							method: req.method,
							headers: req.headers,
							body: req.postData,
						});
						const bodyBuf = Buffer.from(await resp.arrayBuffer());
						const responseHeaders: Array<{ name: string; value: string }> = [];
						resp.headers.forEach((value, name) => {
							responseHeaders.push({ name, value });
						});
						await cdp.send("Fetch.fulfillRequest", {
							requestId,
							responseCode: resp.status,
							responseHeaders,
							body: bodyBuf.toString("base64"),
						});
					} catch {
						await cdp.send("Fetch.failRequest", { requestId, errorReason: "Failed" }).catch(() => {});
					}
				})();
			});

			// Navigate to the Google Docs URL.
			await cdp.send("Page.navigate", {
				url: "https://docs.google.com/document/d/test-e2e-doc/edit",
			});
			await cdp.waitFor<boolean>(
				`document.readyState === "complete" && !!document.getElementById("editor")`,
				10_000,
				"Google Docs harness DOM load",
			);

			// Inject the REAL compiled Chrome MV3 `gdocs_cite.js` bundle!
			await cdp.evaluate(gdocsBundleJs, false);

			// Verify shadow-DOM floating Zinc pill mounted with zero uncaught errors.
			const pillState = await cdp.waitFor<{
				mounted: boolean;
				citeLabel: string;
				refreshLabel: string;
			}>(
				`(() => {
					const host = document.getElementById("zinc-gdocs-cite-host");
					const sr = host && host.shadowRoot;
					if (!sr) return null;
					const buttons = Array.from(sr.querySelectorAll(".zn-pill-btn")).map((b) => b.textContent?.trim());
					if (!buttons.includes("Cite") || !buttons.includes("Refresh")) return null;
					return { mounted: true, citeLabel: "Cite", refreshLabel: "Refresh" };
				})()`,
				5_000,
				"Zinc Google Docs shadow-DOM pill mount",
			);
			expect(pillState.mounted).toBe(true);
			expect(uncaughtErrors).toEqual([]);

			// Verify Ctrl+Alt+C keyboard shortcut opens the Cite picker modal, and Escape closes it.
			await cdp.evaluate(`(() => {
				window.dispatchEvent(new KeyboardEvent("keydown", {
					key: "c",
					ctrlKey: true,
					altKey: true,
					bubbles: true,
					cancelable: true,
				}));
			})()`);
			const openedViaShortcut = await cdp.waitFor<boolean>(
				`!!document.getElementById("zinc-gdocs-cite-host")?.shadowRoot?.querySelector(".zn-backdrop.open")`,
				4_000,
				"Cite modal open via Ctrl+Alt+C",
			);
			expect(openedViaShortcut).toBe(true);

			await cdp.evaluate(`(() => {
				window.dispatchEvent(new KeyboardEvent("keydown", {
					key: "Escape",
					bubbles: true,
					cancelable: true,
				}));
			})()`);
			const closedAfterEsc = await cdp.waitFor<boolean>(
				`!document.getElementById("zinc-gdocs-cite-host")?.shadowRoot?.querySelector(".zn-backdrop.open")`,
				4_000,
				"Cite modal close via Escape",
			);
			expect(closedAfterEsc).toBe(true);

			// Helper to open picker by clicking Cite pill, search query, select first result, and insert.
			const insertCitationViaPicker = async (query: string, targetParagraphId: string) => {
				await cdp.evaluate(`(() => {
					window.__zincTargetParagraph = ${JSON.stringify(targetParagraphId)};
					const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
					const citeBtn = Array.from(sr.querySelectorAll(".zn-pill-btn")).find((b) => b.textContent.trim() === "Cite");
					citeBtn.click();
				})()`);

				await cdp.waitFor<boolean>(
					`!!document.getElementById("zinc-gdocs-cite-host")?.shadowRoot?.querySelector(".zn-backdrop.open")`,
					4_000,
					"Cite modal open via Cite pill click",
				);

				// Type search query into search input and trigger input event.
				await cdp.evaluate(`(() => {
					const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
					const input = sr.querySelector(".zn-search-input");
					input.value = ${JSON.stringify(query)};
					input.dispatchEvent(new Event("input", { bubbles: true }));
				})()`);

				// Wait for debounced live /api/cite/search results matching query.
				const matchedTitle = await cdp.waitFor<string>(
					`(() => {
						const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
						const row = sr.querySelector(".zn-result-row");
						if (!row) return "";
						const text = row.textContent || "";
						return text.toLowerCase().includes(${JSON.stringify(query.toLowerCase())}) ? text : "";
					})()`,
					5_000,
					`live search result for "${query}"`,
				);
				expect(matchedTitle.toLowerCase()).toContain(query.toLowerCase());

				// Click first search result row, then click Insert Citation.
				await cdp.evaluate(`(() => {
					const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
					sr.querySelector(".zn-result-row").click();
				})()`);

				await cdp.waitFor<boolean>(
					`(() => {
						const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
						const btn = Array.from(sr.querySelectorAll(".zn-modal-footer button"))
							.find((b) => b.textContent.trim() === "Insert Citation");
						return !!btn && !btn.disabled;
					})()`,
					3_000,
					"Insert Citation button enabled",
				);

				await cdp.evaluate(`(() => {
					const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
					const btn = Array.from(sr.querySelectorAll(".zn-modal-footer button"))
						.find((b) => b.textContent.trim() === "Insert Citation");
					btn.click();
				})()`);

				await cdp.waitFor<boolean>(
					`!document.getElementById("zinc-gdocs-cite-host")?.shadowRoot?.querySelector(".zn-backdrop.open")`,
					5_000,
					`modal closed after inserting ${query}`,
				);
			};

			// Insert Citation 1: Smith (APA) into paragraph 1.
			await insertCitationViaPicker("Smith", "p1");
			const afterFirst = await cdp.evaluate<string>(`document.getElementById("p1").innerHTML`);
			expect(afterFirst).toContain("#zn-cite:v1:SMITH2020");
			expect(afterFirst).toContain("(Smith, 2020)");

			// Insert Citation 2: Jones (APA) into paragraph 2.
			await insertCitationViaPicker("Jones", "p2");
			const afterSecond = await cdp.evaluate<string>(`document.getElementById("p2").innerHTML`);
			expect(afterSecond).toContain("#zn-cite:v1:JONES2021");
			expect(afterSecond).toContain("(Jones, 2021)");

			// Reorder the two paragraphs/citations in the editor DOM (move p2/Jones before p1/Smith).
			await cdp.evaluate(`(() => {
				const editor = document.getElementById("editor");
				const p1 = document.getElementById("p1");
				const p2 = document.getElementById("p2");
				editor.insertBefore(p2, p1);
			})()`);

			// Switch the style dropdown to "vancouver" inside the Cite modal and close it.
			await cdp.evaluate(`(() => {
				const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
				const citeBtn = Array.from(sr.querySelectorAll(".zn-pill-btn")).find((b) => b.textContent.trim() === "Cite");
				citeBtn.click();
			})()`);
			await cdp.waitFor<boolean>(
				`!!document.getElementById("zinc-gdocs-cite-host")?.shadowRoot?.querySelector('.zn-style-select option[value="vancouver"]')`,
				4_000,
				"vancouver style option rendered",
			);
			await cdp.evaluate(`(() => {
				const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
				const select = sr.querySelector(".zn-style-select");
				select.value = "vancouver";
				select.dispatchEvent(new Event("change", { bubbles: true }));
				sr.querySelector(".zn-close-btn").click();
			})()`);

			// Copy editor HTML to clipboard (Ctrl+A / Ctrl+C equivalent) and click Refresh.
			await cdp.evaluate(`window.__zincSelectAllAndCopy()`);
			await cdp.evaluate(`(() => {
				const sr = document.getElementById("zinc-gdocs-cite-host").shadowRoot;
				const refreshBtn = Array.from(sr.querySelectorAll(".zn-pill-btn")).find((b) => b.textContent.trim() === "Refresh");
				refreshBtn.click();
			})()`);

			// Wait for the refreshed bibliography markers and renumbered Vancouver citations.
			const refreshed = await cdp.waitFor<{
				html: string;
				anchors: Array<{ href: string; text: string }>;
				bibText: string;
			}>(
				`(() => {
					const editor = document.getElementById("editor");
					if (!editor || !editor.innerHTML.includes("#zn-bib:start")) return null;
					const anchors = Array.from(editor.querySelectorAll("a[href]"))
						.filter((a) => (a.getAttribute("href") || "").includes("#zn-cite:v1:"))
						.map((a) => ({ href: a.getAttribute("href") || "", text: (a.textContent || "").trim() }));
					const bib = editor.querySelector(".csl-bib-body");
					if (!bib || anchors.length < 2) return null;
					return { html: editor.innerHTML, anchors, bibText: bib.textContent || "" };
				})()`,
				6_000,
				"Vancouver refresh + bibliography render",
			);

			expect(refreshed.anchors).toEqual([
				{ href: "#zn-cite:v1:JONES2021", text: "[1]" },
				{ href: "#zn-cite:v1:SMITH2020", text: "[2]" },
			]);
			expect(refreshed.html).toContain("#zn-bib:start");
			expect(refreshed.html).toContain("#zn-bib:end");
			expect(refreshed.bibText).toContain("1. Jones B.");
			expect(refreshed.bibText).toContain("2. Smith A.");
			expect(refreshed.bibText.indexOf("Jones B.")).toBeLessThan(
				refreshed.bibText.indexOf("Smith A."),
			);
			expect(uncaughtErrors).toEqual([]);

			// Verify Zinc Desktop-style non-green popover toast (white card surface + Lucide icon, never solid green)
			const lightToast = await cdp.evaluate<{
				visible: boolean;
				bg: string;
				hasIcon: boolean;
				text: string;
			}>(`(() => {
				const sr = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
				const toast = sr?.querySelector(".zn-toast");
				if (!toast) return { visible: false, bg: "", hasIcon: false, text: "" };
				return {
					visible: toast.classList.contains("visible"),
					bg: getComputedStyle(toast).backgroundColor,
					hasIcon: !!toast.querySelector(".zn-toast-icon svg"),
					text: (toast.textContent || "").trim(),
				};
			})()`);
			expect(lightToast.visible).toBe(true);
			expect(lightToast.bg).toBe("rgb(255, 255, 255)");
			expect(lightToast.hasIcon).toBe(true);
			expect(lightToast.text).toContain("Refreshed 2 citations");

			// Optional real PNG screenshot capture via CDP `Page.captureScreenshot` (Light closed + non-green toast).
			const screenshotPath = process.env.ZN_GDOCS_SCREENSHOT?.trim();
			if (screenshotPath) {
				const shot = await cdp.send("Page.captureScreenshot", { format: "png" });
				const data = String(shot.data ?? "");
				expect(data.length).toBeGreaterThan(100);
				mkdirSync(dirname(screenshotPath), { recursive: true });
				writeFileSync(screenshotPath, Buffer.from(data, "base64"));
				expect(existsSync(screenshotPath)).toBe(true);
			}

			// Optional screenshot with the right-edge Citation Sidebar expanded alongside the doc (Light).
			const openShotPath = process.env.ZN_GDOCS_OPEN_SCREENSHOT?.trim();
			if (openShotPath) {
				await cdp.evaluate(`(() => {
					const root = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
					const citeBtn = root?.querySelector(".zn-pill-wrap .zn-pill-btn.primary");
					if (citeBtn) citeBtn.click();
				})()`);
				await cdp.waitFor(
					`(() => {
						const root = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
						const rows = root?.querySelectorAll(".zn-result-row") ?? [];
						return rows.length >= 2 ? rows.length : null;
					})()`,
					4_000,
					"open sidebar results",
				);
				// Verify subtle backend pill displays "Desktop"
				const pillLabel = await cdp.evaluate<string>(`(() => {
					const root = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
					return (root?.querySelector(".zn-backend-pill")?.textContent || "").trim();
				})()`);
				expect(pillLabel).toBe("Desktop");

				await cdp.evaluate(`(() => {
					const root = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
					const firstRow = root?.querySelector(".zn-result-row");
					if (firstRow) firstRow.click();
				})()`);
				await new Promise((r) => setTimeout(r, 140));
				const openShot = await cdp.send("Page.captureScreenshot", { format: "png" });
				const openData = String(openShot.data ?? "");
				expect(openData.length).toBeGreaterThan(100);
				mkdirSync(dirname(openShotPath), { recursive: true });
				writeFileSync(openShotPath, Buffer.from(openData, "base64"));
				expect(existsSync(openShotPath)).toBe(true);
			}

			// Live Desktop Dark theme sync via GET /api/ui/theme (Rosé Pine dark tokens) + dark non-green toast
			activeDesktopTheme = DESKTOP_DARK_THEME;
			await cdp.evaluate(`(() => {
				const sr = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
				sr?.querySelector(".zn-close-btn")?.click();
			})()`);
			await cdp.evaluate(`(() => {
				const sr = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
				const citeBtn = sr?.querySelector(".zn-pill-wrap .zn-pill-btn.primary");
				if (citeBtn) citeBtn.click();
			})()`);
			const darkApplied = await cdp.waitFor<{
				themeAttr: string;
				canvasVar: string;
				modalBg: string;
			}>(
				`(() => {
					const host = document.getElementById("zinc-gdocs-cite-host");
					const sr = host?.shadowRoot;
					if (!host || !sr) return null;
					if (host.getAttribute("data-zn-theme") !== "dark") return null;
					const canvasVar = host.style.getPropertyValue("--canvas").trim();
					if (canvasVar !== "#191724") return null;
					const modal = sr.querySelector(".zn-modal");
					return {
						themeAttr: host.getAttribute("data-zn-theme"),
						canvasVar,
						modalBg: modal ? getComputedStyle(modal).backgroundColor : "",
					};
				})()`,
				5_000,
				"Desktop dark theme sync via /api/ui/theme",
			);
			expect(darkApplied.themeAttr).toBe("dark");
			expect(darkApplied.canvasVar).toBe("#191724");
			expect(darkApplied.modalBg).toBe("rgb(25, 23, 36)");

			// Trigger a live refresh toast in dark mode and verify dark popover surface (NOT solid green)
			await cdp.evaluate(`window.__zincSelectAllAndCopy()`);
			await cdp.evaluate(`(() => {
				const sr = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
				const rows = sr?.querySelectorAll(".zn-result-row") ?? [];
				if (rows[0]) rows[0].click();
				const refreshBtn = sr?.querySelector(".zn-modal-header .zn-pill-btn");
				if (refreshBtn) refreshBtn.click();
			})()`);
			const darkToast = await cdp.waitFor<{
				bg: string;
				hasIcon: boolean;
				text: string;
			}>(
				`(() => {
					const sr = document.getElementById("zinc-gdocs-cite-host")?.shadowRoot;
					const toast = sr?.querySelector(".zn-toast.visible.success");
					if (!toast) return null;
					return {
						bg: getComputedStyle(toast).backgroundColor,
						hasIcon: !!toast.querySelector(".zn-toast-icon svg"),
						text: (toast.textContent || "").trim(),
					};
				})()`,
				5_000,
				"Dark mode non-green popover toast",
			);
			expect(darkToast.bg).toBe("rgb(38, 35, 58)"); // #26233a (--card in Rosé Pine)
			expect(darkToast.hasIcon).toBe(true);
			expect(darkToast.text).toContain("Refreshed");

			const darkShotPath = process.env.ZN_GDOCS_DARK_SCREENSHOT?.trim();
			if (darkShotPath) {
				await new Promise((r) => setTimeout(r, 140));
				const darkShot = await cdp.send("Page.captureScreenshot", { format: "png" });
				const darkData = String(darkShot.data ?? "");
				expect(darkData.length).toBeGreaterThan(100);
				mkdirSync(dirname(darkShotPath), { recursive: true });
				writeFileSync(darkShotPath, Buffer.from(darkData, "base64"));
				expect(existsSync(darkShotPath)).toBe(true);
			}

			// Verify live settings reactivity via chrome.storage.onChanged (hide/show sidebar & explicit light theme)
			await cdp.evaluate(`window.__zincEmitStorageChange("zincSettings", { gdocsSidebarEnabled: false, gdocsTheme: "light" })`);
			const hiddenState = await cdp.evaluate<{ display: string; theme: string }>(`(() => {
				const host = document.getElementById("zinc-gdocs-cite-host");
				return { display: host?.style.display || "", theme: host?.getAttribute("data-zn-theme") || "" };
			})()`);
			expect(hiddenState.display).toBe("none");
			expect(hiddenState.theme).toBe("light");

			await cdp.evaluate(`window.__zincEmitStorageChange("zincSettings", { gdocsSidebarEnabled: true, gdocsTheme: "auto", citeEngine: "citeproc-js", citeStyle: "ieee" })`);
			const restoredState = await cdp.evaluate<{ display: string; citeEngine: string }>(`(() => {
				const host = document.getElementById("zinc-gdocs-cite-host");
				return { display: host?.style.display || "", citeEngine: host?.dataset?.citeEngine || "" };
			})()`);
			expect(restoredState.display).toBe("");
			expect(restoredState.citeEngine).toBe("citeproc-js");

			activeDesktopTheme = DESKTOP_LIGHT_THEME;
			expect(uncaughtErrors).toEqual([]);
		} finally {
			await browser.close();
		}
	}, 30_000);

	test("Rich Browser Editor (contenteditable) & Notepad (<textarea>) in real Chromium DOM", async () => {
		const browser = await launchHeadlessBrowser(CHROMIUM_BIN!);
		const uncaughtErrors: string[] = [];

		try {
			const { cdp } = browser;
			cdp.on("Runtime.exceptionThrown", (params) => {
				const details = params.exceptionDetails as
					| { text?: string; exception?: { description?: string } }
					| undefined;
				uncaughtErrors.push(details?.exception?.description ?? details?.text ?? "Unknown exception");
			});

			// Part A: Rich Browser Editor (Gmail/Notion-style contenteditable)
			await cdp.send("Page.navigate", { url: `http://127.0.0.1:${serverPort}/rich-editor` });
			await cdp.waitFor<boolean>(
				`document.readyState === "complete" && !!window.__zincCiteCore && !!document.getElementById("rich-editor")`,
				10_000,
				"Rich editor harness ready",
			);

			const richResult = await cdp.evaluate<{
				anchorsAfterPaste: Array<{ key: string; text: string }>;
				anchorsAfterRefresh: Array<{ href: string; text: string }>;
				hasBibStart: boolean;
				hasBibEnd: boolean;
				bibText: string;
			}>(`(async () => {
				const core = window.__zincCiteCore;
				const editor = document.getElementById("rich-editor");

				// 1. Paste two rich-HTML #zn-cite:v1: anchors (Smith first, Jones second).
				const a1 = core.wrapCitationHtmlWithAnchor("(Smith, 2020)", [{ key: "SMITH2020" }]);
				const a2 = core.wrapCitationHtmlWithAnchor("(Jones, 2021)", [{ key: "JONES2021" }]);
				editor.innerHTML = '<p id="r1">Perfusion findings ' + a1 + '.</p><p id="r2">Trial statistics ' + a2 + '.</p>';

				// Read back Chromium-normalized HTML to prove #zn-cite:v1: survives browser DOM serialization.
				const parsedPaste = core.extractCitationAnchorsFromHtml(editor.innerHTML);
				const anchorsAfterPaste = parsedPaste.map((a) => ({
					key: a.items[0].key,
					text: a.innerHtml,
				}));

				// 2. Reorder paragraphs inside live contenteditable DOM (Jones before Smith).
				const r1 = document.getElementById("r1");
				const r2 = document.getElementById("r2");
				editor.insertBefore(r2, r1);

				// 3. Extract reordered anchors from live Chromium innerHTML and refresh via /api/cite/document (Vancouver).
				const reordered = core.extractCitationAnchorsFromHtml(editor.innerHTML);
				const resp = await fetch("/api/cite/document", {
					method: "POST",
					headers: { "Content-Type": "application/json" },
					body: JSON.stringify({
						style: "vancouver",
						format: "html",
						wantBibliography: true,
						citations: reordered.map((a, idx) => ({ id: "c" + idx, items: a.items })),
					}),
				});
				const formatted = await resp.json();
				const refreshed = core.refreshHtmlWithFormattedClusters(
					editor.innerHTML,
					formatted.citations,
					formatted.bibliography,
				);
				editor.innerHTML = refreshed.html;

				const anchorsAfterRefresh = Array.from(editor.querySelectorAll("a[href]"))
					.filter((a) => (a.getAttribute("href") || "").includes("#zn-cite:v1:"))
					.map((a) => ({ href: a.getAttribute("href") || "", text: (a.textContent || "").trim() }));

				return {
					anchorsAfterPaste,
					anchorsAfterRefresh,
					hasBibStart: editor.innerHTML.includes("#zn-bib:start"),
					hasBibEnd: editor.innerHTML.includes("#zn-bib:end"),
					bibText: editor.querySelector(".csl-bib-body")?.textContent || "",
				};
			})()`);

			expect(richResult.anchorsAfterPaste).toEqual([
				{ key: "SMITH2020", text: "(Smith, 2020)" },
				{ key: "JONES2021", text: "(Jones, 2021)" },
			]);
			expect(richResult.anchorsAfterRefresh).toEqual([
				{ href: "#zn-cite:v1:JONES2021", text: "[1]" },
				{ href: "#zn-cite:v1:SMITH2020", text: "[2]" },
			]);
			expect(richResult.hasBibStart).toBe(true);
			expect(richResult.hasBibEnd).toBe(true);
			expect(richResult.bibText.indexOf("Jones B.")).toBeLessThan(
				richResult.bibText.indexOf("Smith A."),
			);

			// Part B: Plain-Text Notepad (<textarea>)
			await cdp.send("Page.navigate", { url: `http://127.0.0.1:${serverPort}/notepad` });
			await cdp.waitFor<boolean>(
				`document.readyState === "complete" && !!document.getElementById("notepad")`,
				10_000,
				"Notepad harness ready",
			);

			const notepadValue = await cdp.evaluate<string>(`(() => {
				const ta = document.getElementById("notepad");
				ta.focus();
				const dt = new DataTransfer();
				dt.setData("text/html", '<a href="#zn-cite:v1:SMITH2020">(Smith, 2020)</a>');
				dt.setData("text/plain", "Perfusion evidence [@smith2020a] confirms prior results (Smith, 2020).");
				ta.dispatchEvent(new ClipboardEvent("paste", {
					bubbles: true,
					cancelable: true,
					clipboardData: dt,
				}));
				return ta.value;
			})()`);

			expect(notepadValue).toContain("[@smith2020a]");
			expect(notepadValue).toContain("(Smith, 2020)");
			expect(notepadValue).not.toMatch(/<[a-z][^>]*>/i);
			expect(notepadValue).not.toContain("#zn-cite:v1:");
			expect(uncaughtErrors).toEqual([]);
		} finally {
			await browser.close();
		}
	}, 30_000);

	test("Options UI: renders Citations & Web Sidebar card with live APA -> Vancouver preview in real Chromium (Light & Dark)", async () => {
		const browser = await launchHeadlessBrowser(CHROMIUM_BIN!);
		const uncaughtErrors: string[] = [];

		try {
			const { cdp } = browser;
			cdp.on("Runtime.exceptionThrown", (params) => {
				const details = params.exceptionDetails as
					| { text?: string; exception?: { description?: string } }
					| undefined;
				uncaughtErrors.push(details?.exception?.description ?? details?.text ?? "Unknown exception");
			});

			await cdp.send("Emulation.setDeviceMetricsOverride", {
				width: 920,
				height: 980,
				deviceScaleFactor: 2,
				mobile: false,
			});
			await cdp.send("Emulation.setEmulatedMedia", {
				features: [{ name: "prefers-color-scheme", value: "light" }],
			});

			await cdp.send("Page.navigate", { url: `http://127.0.0.1:${serverPort}/options/options.html` });
			await cdp.waitFor<boolean>(
				`document.readyState === "complete" && (document.getElementById("cite-preview-intext")?.textContent || "").includes("Smith")`,
				10_000,
				"Options live APA preview rendered",
			);

			const initialState = await cdp.evaluate<{
				heading: string;
				badge: string;
				intext: string;
				bibEntries: number;
				hasItalic: boolean;
				engineChecked: string;
				styleValue: string;
			}>(`(() => {
				const card = document.getElementById("citations-card");
				const checked = document.querySelector('input[name="citeEngine"]:checked');
				return {
					heading: card?.querySelector("#citations-heading")?.textContent?.trim() || "",
					badge: document.getElementById("cite-preview-badge")?.textContent?.trim() || "",
					intext: document.getElementById("cite-preview-intext")?.textContent?.trim() || "",
					bibEntries: document.querySelectorAll("#cite-preview-bib .cite-preview-entry").length,
					hasItalic: document.querySelectorAll("#cite-preview-bib i").length >= 2,
					engineChecked: checked ? checked.value : "",
					styleValue: document.getElementById("cite-style-select")?.value || "",
				};
			})()`);

			expect(initialState.heading).toBe("Citations & Web Sidebar");
			expect(initialState.badge).toBe("citeproc-rs · Live");
			expect(initialState.intext).toContain("Smith et al., 2020");
			expect(initialState.intext).toContain("Jones, 2021");
			expect(initialState.bibEntries).toBe(2);
			expect(initialState.hasItalic).toBe(true);
			expect(initialState.engineChecked).toBe("citeproc-rs");
			expect(initialState.styleValue).toBe("apa");

			// Switch style from APA -> Vancouver and verify live preview updates immediately
			await cdp.evaluate(`(() => {
				const sel = document.getElementById("cite-style-select");
				sel.value = "vancouver";
				sel.dispatchEvent(new Event("change", { bubbles: true }));
			})()`);
			await cdp.waitFor<boolean>(
				`(document.getElementById("cite-preview-intext")?.textContent || "").trim() === "(1, 2)"`,
				5_000,
				"Options live Vancouver preview rendered",
			);
			const vancouverBib = await cdp.evaluate<string>(
				`document.getElementById("cite-preview-bib")?.textContent || ""`,
			);
			expect(vancouverBib).toContain("1. Smith A, Patel R, Chen L.");
			expect(vancouverBib).toContain("2. Jones B.");

			// Switch back to APA and verify Reference Type switcher chips (Book, Webpage, All, then Article)
			await cdp.evaluate(`(() => {
				const sel = document.getElementById("cite-style-select");
				sel.value = "apa";
				sel.dispatchEvent(new Event("change", { bubbles: true }));
			})()`);
			await cdp.waitFor<boolean>(
				`(document.getElementById("cite-preview-intext")?.textContent || "").includes("Smith et al.")`,
				5_000,
				"Options APA preview restored",
			);

			// Click Book chip
			await cdp.evaluate(`document.querySelector('.cite-type-chip[data-ref-type="book"]')?.click()`);
			await cdp.waitFor<boolean>(
				`(document.getElementById("cite-preview-bib")?.textContent || "").includes("Oxford University Press")`,
				5_000,
				"Book preview rendered",
			);
			const bookText = await cdp.evaluate<string>(
				`document.getElementById("cite-preview-intext")?.textContent || ""`,
			);
			expect(bookText).toContain("Williams & Chen, 2022");

			// Click Webpage chip
			await cdp.evaluate(`document.querySelector('.cite-type-chip[data-ref-type="webpage"]')?.click()`);
			await cdp.waitFor<boolean>(
				`(document.getElementById("cite-preview-bib")?.textContent || "").includes("WHO Clinical Trials Registry")`,
				5_000,
				"Webpage preview rendered",
			);

			// Click All chip (4 combined entries)
			await cdp.evaluate(`document.querySelector('.cite-type-chip[data-ref-type="all"]')?.click()`);
			await cdp.waitFor<boolean>(
				`document.querySelectorAll("#cite-preview-bib .cite-preview-entry").length === 4`,
				5_000,
				"All types 4-entry preview rendered",
			);

			// Return to Article chip (default) for crisp Light & Dark screenshots showing chips + live preview
			await cdp.evaluate(`document.querySelector('.cite-type-chip[data-ref-type="journalArticle"]')?.click()`);
			await cdp.waitFor<boolean>(
				`document.querySelectorAll("#cite-preview-bib .cite-preview-entry").length === 2 && (document.getElementById("cite-preview-intext")?.textContent || "").includes("Smith et al.")`,
				5_000,
				"Article preview restored",
			);

			const lightShotPath = process.env.ZN_OPTIONS_LIGHT_SCREENSHOT?.trim();
			const darkShotPath = process.env.ZN_OPTIONS_DARK_SCREENSHOT?.trim();
			if (lightShotPath || darkShotPath) {
				await cdp.evaluate(`(() => {
					const card = document.getElementById("citations-card");
					card?.scrollIntoView({ block: "center", inline: "center" });
				})()`);
				await new Promise((r) => setTimeout(r, 120));

				if (lightShotPath) {
					const shot = await cdp.send("Page.captureScreenshot", { format: "png" });
					const data = String(shot.data ?? "");
					expect(data.length).toBeGreaterThan(100);
					mkdirSync(dirname(lightShotPath), { recursive: true });
					writeFileSync(lightShotPath, Buffer.from(data, "base64"));
					expect(existsSync(lightShotPath)).toBe(true);
				}

				if (darkShotPath) {
					await cdp.send("Emulation.setEmulatedMedia", {
						features: [{ name: "prefers-color-scheme", value: "dark" }],
					});
					await new Promise((r) => setTimeout(r, 140));
					const shot = await cdp.send("Page.captureScreenshot", { format: "png" });
					const data = String(shot.data ?? "");
					expect(data.length).toBeGreaterThan(100);
					mkdirSync(dirname(darkShotPath), { recursive: true });
					writeFileSync(darkShotPath, Buffer.from(data, "base64"));
					expect(existsSync(darkShotPath)).toBe(true);
				}
			}

			expect(uncaughtErrors).toEqual([]);
		} finally {
			await browser.close();
		}
	}, 30_000);
});

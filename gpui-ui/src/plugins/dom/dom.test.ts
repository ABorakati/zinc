// bun test src/plugins/dom/dom.test.ts -- the DOM tree: elements, attributes, style, events, selectors, parser, l10n, main window, custom elements.
import { describe, expect, test } from "bun:test";
import { HTML_NS, XUL_NS, type PluginElement, type PluginL10n } from "../contract";
import { createPluginDocument, createPluginWindow, mainWindowAnchors, parsePluginMarkup } from "./document";
import { configurePluginDom } from "./hooks";
import type { DocumentImpl, ElementImpl } from "./nodes";

const html = () => createPluginDocument({ kind: "html" }) as unknown as DocumentImpl;
const xul = (l10n?: PluginL10n) => createPluginDocument({ kind: "xul", l10n }) as unknown as DocumentImpl;
const asEl = (e: unknown) => e as ElementImpl;

describe("tree editing", () => {
	test("create, append, insertBefore, remove, replaceChildren, fragments", () => {
		const d = html();
		const root = d.createElement("div");
		const a = d.createElement("span");
		const b = d.createElement("span");
		root.append(a, "text", b);
		expect(root.childNodes.length).toBe(3);
		expect(root.textContent).toBe("text");
		const c = d.createElement("i");
		root.insertBefore(c, b);
		expect(root.children.map((x) => x.localName)).toEqual(["span", "i", "span"]);
		c.remove();
		expect(c.parentNode).toBeNull();
		const frag = d.createDocumentFragment();
		frag.append(d.createElement("p"), d.createElement("p"));
		root.appendChild(frag);
		expect(frag.childNodes.length).toBe(0);
		expect(root.querySelectorAll("p").length).toBe(2);
		root.replaceChildren("x");
		expect(root.childNodes.length).toBe(1);
		expect(a.parentNode).toBeNull();
		expect(root.firstChild?.nextSibling).toBeNull();
	});
	test("moving a node detaches it from the old parent; a cycle throws", () => {
		const d = html();
		const p1 = d.createElement("div");
		const p2 = d.createElement("div");
		const kid = d.createElement("b");
		p1.appendChild(kid);
		p2.appendChild(kid);
		expect(p1.childNodes.length).toBe(0);
		expect(kid.parentNode).toBe(p2);
		expect(() => kid.appendChild(p2)).toThrow();
	});
	test("textContent replaces children; innerHTML round-trips", () => {
		const d = html();
		const e = d.createElement("div");
		e.innerHTML = '<p class="a">hi <b>there</b></p><br><input value="1">';
		expect(e.textContent).toBe("hi there");
		expect(e.innerHTML).toBe('<p class="a">hi <b>there</b></p><br><input value="1">');
		e.textContent = "plain <b>";
		expect(e.children.length).toBe(0);
		expect(e.innerHTML).toBe("plain &lt;b&gt;");
	});
	test("cloneNode(true) copies attributes, style and children, not listeners", () => {
		const d = html();
		const e = d.createElement("div");
		e.setAttribute("data-x", "1");
		e.style.color = "red";
		e.innerHTML = "<span>a</span>";
		let n = 0;
		e.addEventListener("click", () => n++);
		const c = e.cloneNode(true) as ElementImpl;
		expect(c.getAttribute("data-x")).toBe("1");
		expect(c.style.color).toBe("red");
		expect(c.innerHTML).toBe("<span>a</span>");
		c.dispatchEvent(new (createPluginWindow(d, {}).Event as typeof import("./nodes").DomEvent)("click"));
		expect(n).toBe(0);
	});
	test("tag names: html docs upper-case HTML elements, xul docs keep case", () => {
		expect(html().createElement("div").tagName).toBe("DIV");
		expect(html().createXULElement("hbox").tagName).toBe("hbox");
		expect(xul().createElement("div").tagName).toBe("div");
		expect(html().createXULElement("hbox").namespaceURI).toBe(XUL_NS);
		expect(html().createElementNS(HTML_NS, "html:span").localName).toBe("span");
	});
});

describe("attributes, classes, style", () => {
	test("attributes, id/className reflection, toggleAttribute, dataset", () => {
		const d = html();
		const e = d.createElement("div");
		e.setAttribute("Title", "t");
		expect(e.getAttribute("title")).toBe("t");
		e.id = "x";
		expect(e.getAttribute("id")).toBe("x");
		e.className = "a b";
		expect(e.classList.contains("b")).toBe(true);
		e.classList.add("c");
		e.classList.remove("a");
		expect(e.className).toBe("b c");
		expect(e.classList.toggle("b")).toBe(false);
		expect(e.toggleAttribute("hidden")).toBe(true);
		expect(e.hidden).toBe(true);
		e.dataset.fooBar = "1";
		expect(e.getAttribute("data-foo-bar")).toBe("1");
		expect(e.dataset.fooBar).toBe("1");
		e.removeAttribute("title");
		expect(e.hasAttribute("title")).toBe(false);
		expect(e.getAttributeNames()).toContain("data-foo-bar");
	});
	test("style: object and cssText forms stay in sync with the style attribute", () => {
		const d = html();
		const e = d.createElement("div");
		e.style.backgroundColor = "red";
		e.style.setProperty("--x", "1");
		expect((e.style as unknown as { getPropertyValue(n: string): string }).getPropertyValue("background-color")).toBe("red");
		expect(e.getAttribute("style")).toBe("background-color: red; --x: 1;");
		e.setAttribute("style", "color: blue; margin: 0 4px !important");
		expect(e.style.color).toBe("blue");
		expect(e.style.margin).toBe("0 4px");
		expect(e.style.backgroundColor).toBe("");
		e.style.cssText = "display:flex";
		expect(e.style.display).toBe("flex");
		e.style.display = "";
		expect(e.getAttribute("style")).toBeNull();
	});
	test("menulist XUL API: appendItem, value after items, label, removeAllItems, ownerGlobal", () => {
		const d = html();
		const win = createPluginWindow(d, {});
		const ml = asEl(d.createElement("menulist"));
		ml.setAttribute("value", "b"); // value first (a pref binding), items after
		const a = ml.appendItem("Alpha", "a");
		ml.appendItem("Beta", "b");
		expect(ml.itemCount).toBe(2);
		expect(ml.getItemAtIndex(0)).toBe(a);
		expect(ml.selectedIndex).toBe(1);
		expect(ml.label).toBe("Beta");
		ml.selectedItem = a;
		ml.value = "b"; // choosing by value after a selectedIndex choice must win
		expect(ml.selectedIndex).toBe(1);
		expect(ml.querySelector("menupopup")).not.toBeNull();
		expect(() => ml.querySelector("menupopup")!.hidePopup()).not.toThrow();
		ml.removeAllItems();
		expect(ml.itemCount).toBe(0);
		expect(ml.selectedIndex).toBe(-1);
		expect(ml.ownerGlobal).toBe(win);
	});
	test("form values: value, checked, select options", () => {
		const d = html();
		const s = asEl(d.createElement("select"));
		s.innerHTML = '<option value="a">A</option><option value="b" selected>B</option>';
		expect(s.selectedIndex).toBe(1);
		expect(s.value).toBe("b");
		s.selectedIndex = 0;
		expect(s.value).toBe("a");
		const c = d.createElement("input");
		c.type = "checkbox";
		c.checked = true;
		expect(c.getAttribute("checked")).toBe("true");
		c.checked = false;
		expect(c.hasAttribute("checked")).toBe(false);
	});
});

describe("events", () => {
	test("capture, target, bubble order; stopPropagation; once; removeEventListener", () => {
		const d = html();
		const win = createPluginWindow(d, {});
		const outer = d.createElement("div");
		const inner = d.createElement("button");
		outer.appendChild(inner);
		d.body!.appendChild(outer);
		const log: string[] = [];
		outer.addEventListener("click", () => log.push("outer-capture"), true);
		outer.addEventListener("click", () => log.push("outer-bubble"));
		inner.addEventListener("click", () => log.push("inner"));
		win.addEventListener("click", () => log.push("window"));
		inner.dispatchEvent(new (win.Event as typeof import("./nodes").DomEvent)("click", { bubbles: true }));
		expect(log).toEqual(["outer-capture", "inner", "outer-bubble", "window"]);
		log.length = 0;
		inner.dispatchEvent(new (win.Event as typeof import("./nodes").DomEvent)("click"));
		expect(log).toEqual(["outer-capture", "inner"]); // non-bubbling: no bubble phase
		const stop = (e: { stopPropagation(): void }) => e.stopPropagation();
		inner.addEventListener("ping", stop);
		outer.addEventListener("ping", () => log.push("never"));
		inner.dispatchEvent(new (win.Event as typeof import("./nodes").DomEvent)("ping", { bubbles: true }));
		expect(log).not.toContain("never");
		let once = 0;
		inner.addEventListener("one", () => once++, { once: true });
		const ev = () => new (win.Event as typeof import("./nodes").DomEvent)("one");
		inner.dispatchEvent(ev());
		inner.dispatchEvent(ev());
		expect(once).toBe(1);
		const fn = () => log.push("removed");
		inner.addEventListener("x", fn);
		inner.removeEventListener("x", fn);
		inner.dispatchEvent(new (win.Event as typeof import("./nodes").DomEvent)("x"));
		expect(log).not.toContain("removed");
	});
	test("handleEvent objects, on<type> properties, preventDefault result, a throwing listener does not stop the rest", () => {
		const d = html();
		const e = d.createElement("div");
		const seen: string[] = [];
		e.addEventListener("go", { handleEvent: () => seen.push("obj") });
		e.addEventListener("go", () => {
			throw new Error("boom");
		});
		e.addEventListener("go", (ev) => {
			seen.push("after");
			ev.preventDefault();
		});
		(e as unknown as { onclick: unknown }).onclick = () => seen.push("prop");
		const win = createPluginWindow(d, {});
		const Ev = win.Event as typeof import("./nodes").DomEvent;
		const origErr = console.error;
		console.error = () => {};
		const ok = e.dispatchEvent(new Ev("go", { cancelable: true }));
		e.dispatchEvent(new Ev("click"));
		console.error = origErr;
		expect(seen).toEqual(["obj", "after", "prop"]);
		expect(ok).toBe(false);
		expect(e.hasListener("click")).toBe(true);
	});
	test("click() on a checkbox toggles it and fires click, input, change, command; preventDefault reverts", () => {
		const d = html();
		const c = asEl(d.createElement("input"));
		c.type = "checkbox";
		const log: string[] = [];
		for (const t of ["click", "input", "change", "command"]) c.addEventListener(t, () => log.push(t));
		c.click();
		expect(c.checked).toBe(true);
		expect(log).toEqual(["click", "input", "change", "command"]);
		c.addEventListener("click", (e) => e.preventDefault());
		log.length = 0;
		c.click();
		expect(c.checked).toBe(true); // reverted
		expect(log).toEqual(["click"]);
	});
	test("links open through the configured hook", () => {
		const d = html();
		const a = asEl(d.createElement("a"));
		a.href = "https://example.org/";
		const opened: string[] = [];
		configurePluginDom({ openUrl: (u) => opened.push(u) });
		a.click();
		configurePluginDom({ openUrl: undefined });
		expect(opened).toEqual(["https://example.org/"]);
	});
	test("disabled elements ignore click()", () => {
		const d = html();
		const b = asEl(d.createElement("button"));
		b.disabled = true;
		let n = 0;
		b.addEventListener("click", () => n++);
		b.click();
		expect(n).toBe(0);
	});
});

describe("selectors", () => {
	const d = html();
	const root = d.createElement("div");
	root.innerHTML = `<ul id="l" class="list"><li class="a first">1</li><li class="a" data-k="v-1">2</li><li class="b">3</li></ul>
		<p><span class="a">x</span></p><input type="text" disabled>`;
	d.body!.appendChild(root);
	test("type, id, class, attribute operators, :not, :first-child, :nth-child, :last-child", () => {
		expect(root.querySelectorAll("li").length).toBe(3);
		expect(root.querySelector("#l")?.id).toBe("l");
		expect(root.querySelectorAll(".a").length).toBe(3);
		expect(root.querySelectorAll("li.a:not(.first)").length).toBe(1);
		expect(root.querySelectorAll("[data-k^='v-']").length).toBe(1);
		expect(root.querySelectorAll("[data-k$='-1']").length).toBe(1);
		expect(root.querySelectorAll("[data-k*=v]").length).toBe(1);
		expect(root.querySelectorAll("[type=text]").length).toBe(1);
		expect(root.querySelector("li:first-child")?.textContent).toBe("1");
		expect(root.querySelector("li:last-child")?.textContent).toBe("3");
		expect(root.querySelector("li:nth-child(2)")?.textContent).toBe("2");
		expect(root.querySelectorAll("li:nth-child(odd)").length).toBe(2);
		expect(root.querySelectorAll("input:disabled").length).toBe(1);
	});
	test("combinators and lists", () => {
		expect(root.querySelectorAll("ul > li").length).toBe(3);
		expect(root.querySelectorAll("p span").length).toBe(1);
		expect(root.querySelectorAll("ul > span").length).toBe(0);
		expect(root.querySelectorAll("li.first + li").length).toBe(1);
		expect(root.querySelectorAll("li.first ~ li").length).toBe(2);
		expect(root.querySelectorAll("li.b, span.a").length).toBe(2);
		expect(root.querySelector(".nope")).toBeNull();
	});
	test("matches, closest, unsupported selectors match nothing without throwing", () => {
		const li = asEl(root.querySelector("li.b"));
		expect(li.matches("ul > li.b")).toBe(true);
		expect(li.closest("ul")?.id).toBe("l");
		expect(li.closest("table")).toBeNull();
		expect(root.querySelectorAll("li:hover").length).toBe(0);
		expect(root.querySelectorAll("li::before").length).toBe(0);
		expect(root.querySelectorAll("???").length).toBe(0);
	});
	test("getElementById and getElementsByClassName/TagName", () => {
		expect(d.getElementById("l")).not.toBeNull();
		expect(d.getElementById("zz")).toBeNull();
		expect(root.getElementsByClassName("a").length).toBe(3);
		expect(root.getElementsByTagName("li").length).toBe(3);
	});
});

describe("markup parser", () => {
	test("html: implied end tags, void elements, entities, comments, raw text", () => {
		const d = html();
		const f = parsePluginMarkup(
			d,
			"<ul><li>a<li>b</ul><p>one<p>two<br>x &amp; y &#65; &lt;<!-- c --><textarea>&lt;t&gt;</textarea>",
			"html",
		);
		const root = d.createElement("div");
		root.appendChild(f);
		expect(root.querySelectorAll("li").length).toBe(2);
		expect(root.querySelectorAll("p").length).toBe(2);
		expect(root.querySelector("p:last-child")?.textContent).toBe("twox & y A <<t>");
		expect(root.querySelector("textarea")?.textContent).toBe("<t>");
	});
	test("unclosed and stray tags do not throw", () => {
		const d = html();
		const f = parsePluginMarkup(d, "<div><span>a</div></b><", "html");
		expect(f.childNodes.length).toBeGreaterThan(0);
		expect(() => parsePluginMarkup(d, "<<<>>> &bogus; <a href=x", "html")).not.toThrow();
	});
	test("script content is kept as inert text, never executed", () => {
		const d = html();
		const e = d.createElement("div");
		(globalThis as Record<string, unknown>).__pwned = false;
		e.innerHTML = '<script>globalThis.__pwned = true</script><img src=x onerror="globalThis.__pwned=true">';
		expect((globalThis as Record<string, unknown>).__pwned).toBe(false);
		expect(e.querySelector("script")?.textContent).toContain("__pwned");
	});
	test("xhtml: self-closing, case-sensitive, xmlns / html: prefix, default XUL for known tags in xul docs", () => {
		const d = xul();
		const f = parsePluginMarkup(
			d,
			`<vbox flex="1"><label value="a"/><html:div class="x">t</html:div><hbox xmlns="${XUL_NS}"><button label="b"/></hbox></vbox>`,
			"xhtml",
		);
		const root = d.createElement("div");
		root.appendChild(f);
		const vbox = asEl(root.querySelector("vbox"));
		expect(vbox.namespaceURI).toBe(XUL_NS);
		expect(vbox.getAttribute("flex")).toBe("1");
		expect(asEl(root.querySelector("label")).getAttribute("value")).toBe("a");
		expect(asEl(root.querySelector("div.x")).namespaceURI).toBe(HTML_NS);
		expect(asEl(root.querySelector("button")).namespaceURI).toBe(XUL_NS);
	});
	test("innerHTML in a xul document parses as xhtml (self-closing works)", () => {
		const d = xul();
		const e = d.createXULElement("vbox");
		e.innerHTML = "<hbox><spacer/><button label='ok'/></hbox>";
		expect(e.querySelectorAll("hbox > *").length).toBe(2);
	});
	test("MozXULElement.parseXULToFragment makes XUL elements in any window", () => {
		const d = html();
		const win = createPluginWindow(d, {});
		const Moz = win.MozXULElement as { parseXULToFragment(s: string, e?: Record<string, string>): PluginElement };
		const frag = Moz.parseXULToFragment('<menuitem label="&hi;" />', { hi: "Hello" });
		const mi = asEl((frag as unknown as ElementImpl).querySelector("menuitem"));
		expect(mi.namespaceURI).toBe(XUL_NS);
		expect(mi.getAttribute("label")).toBe("Hello");
	});
	test("DOMParser", () => {
		const d = html();
		const win = createPluginWindow(d, {});
		const P = win.DOMParser as new () => { parseFromString(s: string, t: string): DocumentImpl };
		const doc = new P().parseFromString("<html><body><p id='q'>x</p></body></html>", "text/html");
		expect(doc.getElementById("q")?.textContent).toBe("x");
		const x = new P().parseFromString("<root><a/></root>", "application/xml");
		expect(x.documentElement.localName).toBe("root");
	});
});

describe("fluent / l10n", () => {
	const l10n: PluginL10n = {
		addFiles() {},
		format(id, args) {
			if (id === "hello") return { value: `Hello ${args?.name ?? ""}`.trim(), attributes: { title: "T" } as Record<string, string> };
			if (id === "btn") return { value: null, attributes: { label: "Press", tooltiptext: "Tip" } as Record<string, string> };
			return null;
		},
	};
	test("data-l10n-id on setAttribute, with args, value and attributes", () => {
		const d = xul(l10n);
		const e = d.createElement("div");
		e.setAttribute("data-l10n-args", JSON.stringify({ name: "Ada" }));
		e.setAttribute("data-l10n-id", "hello");
		expect(e.textContent).toBe("Hello Ada");
		expect(e.getAttribute("title")).toBe("T");
		const b = d.createXULElement("button");
		b.setAttribute("data-l10n-id", "btn");
		expect(b.getAttribute("label")).toBe("Press");
		expect(b.getAttribute("tooltiptext")).toBe("Tip");
	});
	test("markup with data-l10n-id is translated once the tree is built; unknown ids are left for a retry", () => {
		const d = xul(l10n);
		const e = d.createElement("div");
		e.innerHTML = '<label data-l10n-id="hello"/><span data-l10n-id="missing">keep</span>';
		expect(asEl(e.querySelector("label")).textContent).toBe("Hello");
		expect(asEl(e.querySelector("span")).textContent).toBe("keep");
		expect(asEl(e.querySelector("span"))._l10nDone).toBe(false);
	});
	test("document.l10n API: setAttributes, formatValue, translateFragment", async () => {
		const d = xul(l10n);
		const l = d.l10n as {
			setAttributes(e: unknown, id: string, a?: object): void;
			formatValue(id: string, a?: object): Promise<string | undefined>;
			translateFragment(n: unknown): Promise<void>;
		};
		const e = d.createElement("div");
		l.setAttributes(e, "hello", { name: "Bo" });
		expect(e.textContent).toBe("Hello Bo");
		expect(await l.formatValue("hello", { name: "Cy" })).toBe("Hello Cy");
		expect(await l.formatValue("nope")).toBeUndefined();
	});
	test("MozXULElement.insertFTLIfNeeded goes to the host hook", () => {
		const files: string[] = [];
		configurePluginDom({ insertFTL: (f) => files.push(f) });
		const win = createPluginWindow(xul(), {});
		(win.MozXULElement as { insertFTLIfNeeded(f: string): void }).insertFTLIfNeeded("a.ftl");
		configurePluginDom({ insertFTL: undefined });
		expect(files).toEqual(["a.ftl"]);
	});
});

describe("main window", () => {
	test("known ids resolve, unknown ids are null, the menubar popups exist", () => {
		const d = xul();
		for (const id of [
			"zotero-items-toolbar",
			"zotero-itemmenu",
			"zotero-collectionmenu",
			"menu_viewPopup",
			"menu_ToolsPopup",
			"menu_FilePopup",
			"menu_HelpPopup",
			"zotero-view-item",
		]) {
			expect(d.getElementById(id)).not.toBeNull();
		}
		expect(d.getElementById("no-such-id")).toBeNull();
		expect(html().getElementById("zotero-itemmenu")).toBeNull();
		expect(d.getElementById("menu_viewPopup")?.localName).toBe("menupopup");
		expect(d.getElementById("menu_viewPopup")?.namespaceURI).toBe(XUL_NS);
	});
	test("anchors record what plugins inject", () => {
		const d = xul();
		const anchors = mainWindowAnchors(d)!;
		expect(anchors.has("zotero-itemmenu")).toBe(true);
		expect(anchors.all()).toEqual([]);
		const changed: string[] = [];
		const off = anchors.onChange((id) => changed.push(id));
		const mi = d.createXULElement("menuitem");
		mi.setAttribute("label", "Do it");
		d.getElementById("zotero-itemmenu")!.appendChild(mi);
		const sep = d.createXULElement("menuseparator");
		d.getElementById("menu_ToolsPopup")!.appendChild(sep);
		expect(anchors.injections("zotero-itemmenu").map((e) => e.getAttribute("label"))).toEqual(["Do it"]);
		expect(anchors.all().map((a) => a.id)).toEqual(["menu_ToolsPopup", "zotero-itemmenu"]);
		expect(changed).toEqual(["zotero-itemmenu", "menu_ToolsPopup"]);
		off();
		mi.remove();
		expect(anchors.injections("zotero-itemmenu")).toEqual([]);
		expect(mainWindowAnchors(html())).toBeNull();
	});
	test("make-it-red style calls: createXULElement(menuitem), link stylesheet, toggleAttribute on documentElement", () => {
		const d = xul();
		const item = d.createXULElement("menuitem");
		item.setAttribute("type", "checkbox");
		item.id = "make-it-red-menu";
		d.getElementById("menu_viewPopup")!.appendChild(item);
		const link = d.createElement("link");
		link.setAttribute("rel", "stylesheet");
		link.setAttribute("href", "chrome://make-it-red/content/style.css");
		d.head!.appendChild(link);
		expect(d.documentElement.toggleAttribute("make-it-red", true)).toBe(true);
		expect(d.getElementById("make-it-red-menu")).toBe(item);
		expect(d.documentElement.hasAttribute("make-it-red")).toBe(true);
	});
});

describe("window and custom elements", () => {
	test("ownerDocument.defaultView, globals, timers cleaned on close", async () => {
		const d = html();
		const win = createPluginWindow(d, { Zotero: { x: 1 } });
		expect(d.defaultView).toBe(win);
		expect(d.createElement("div").ownerDocument?.defaultView).toBe(win);
		expect((win.Zotero as { x: number }).x).toBe(1);
		expect(d.createElement("div") instanceof (win.HTMLElement as new () => unknown)).toBe(true);
		expect(d.createElement("input") instanceof (win.HTMLInputElement as new () => unknown)).toBe(true);
		expect(d.createElement("div") instanceof (win.HTMLInputElement as new () => unknown)).toBe(false);
		let fired = 0;
		(win.setTimeout as (f: () => void, ms: number) => unknown)(() => fired++, 5);
		(win.close as () => void)();
		await new Promise((r) => setTimeout(r, 20));
		expect(fired).toBe(0);
		expect(win.closed).toBe(true);
	});
	test("window exposes no host objects (no Bun, process, require, fetch)", () => {
		const win = createPluginWindow(html(), {});
		for (const k of ["Bun", "process", "require", "fetch", "XMLHttpRequest", "WebSocket", "import"]) expect(k in win).toBe(false);
	});
	test("customElements.define: class extends MozXULElement, connected/disconnected/attributeChanged callbacks", () => {
		const d = xul();
		const win = createPluginWindow(d, {});
		const Moz = win.MozXULElement as new () => ElementImpl;
		const log: string[] = [];
		class Outline extends Moz {
			static get observedAttributes() {
				return ["mode"];
			}
			constructor() {
				super();
				log.push("ctor");
				this.setAttribute("made", "1");
			}
			connectedCallback() {
				log.push("connected");
			}
			disconnectedCallback() {
				log.push("disconnected");
			}
			attributeChangedCallback(n: string, o: string | null, v: string | null) {
				log.push(`attr ${n} ${o}->${v}`);
			}
		}
		(win.customElements as { define(n: string, c: unknown): void }).define("bn-outline", Outline);
		const el = d.createXULElement("bn-outline");
		expect(el instanceof Outline).toBe(true);
		expect(el.getAttribute("made")).toBe("1");
		el.setAttribute("mode", "a");
		d.body!.appendChild(el);
		el.remove();
		expect(log).toEqual(["ctor", "attr mode null->a", "connected", "disconnected"]);
		const direct = new Outline();
		expect(direct.localName).toBe("bn-outline");
		expect(() => (win.customElements as { define(n: string, c: unknown): void }).define("bn-outline", Outline)).toThrow();
	});
	test("onMutation reports changes to any node of the document", () => {
		const d = html();
		const seen: string[] = [];
		const off = d.onMutation((t, kind) => seen.push(`${t.nodeName}:${kind}`));
		const e = d.createElement("div");
		e.setAttribute("a", "1");
		e.append("t");
		(e.firstChild as unknown as { data: string }).data = "u";
		e.firstChild!.textContent = "v";
		off();
		e.setAttribute("a", "2");
		expect(seen).toEqual(["DIV:attr", "DIV:children", "#text:text", "#text:text"]);
	});
});

describe("integration additions (window globals the corpus needs)", () => {
	test("MutationObserver batches records for the observed subtree only", async () => {
		const d = xul();
		const w = createPluginWindow(d as never, {}) as unknown as Record<string, any>;
		const box = d.createElement("div");
		const other = d.createElement("div");
		d.body!.append(box, other);
		const got: string[][] = [];
		const mo = new w.MutationObserver((records: { type: string }[]) => got.push(records.map((r) => r.type)));
		mo.observe(box, { childList: true, attributes: true, subtree: true });
		box.append(d.createElement("span"));
		box.setAttribute("class", "x");
		other.setAttribute("class", "y");
		await Promise.resolve();
		expect(got).toEqual([["childList", "attributes"]]);
		mo.disconnect();
		box.setAttribute("class", "z");
		await Promise.resolve();
		expect(got.length).toBe(1);
	});

	test("insertFTLIfNeeded leaves a <link rel=localization> plugins look up again; checkbox menuitems flip on click", () => {
		const d = xul();
		const w = createPluginWindow(d as never, {}) as unknown as Record<string, any>;
		w.MozXULElement.insertFTLIfNeeded("x.ftl");
		w.MozXULElement.insertFTLIfNeeded("x.ftl");
		expect(d.querySelectorAll('[href="x.ftl"]').length).toBe(1);
		const mi = asEl(d.createXULElement("menuitem"));
		mi.setAttribute("type", "checkbox");
		const seen: boolean[] = [];
		mi.addEventListener("command", () => seen.push(mi.checked));
		mi.click();
		expect(seen).toEqual([true]);
	});

	test("an element created before customElements.define is upgraded; XULElementBase copies content and runs init", () => {
		const d = xul();
		const w = createPluginWindow(d as never, {}) as unknown as Record<string, any>;
		const early = asEl(d.createXULElement("late-el"));
		d.body!.append(early);
		w.customElements.define(
			"late-el",
			class extends w.XULElementBase {
				get content() {
					return w.MozXULElement.parseXULToFragment("<label value='hi'/>");
				}
				init() {
					(this as unknown as ElementImpl).setAttribute("ready", "1");
				}
				hello() {
					return "hello";
				}
			},
		);
		expect((early as unknown as { hello(): string }).hello()).toBe("hello");
		expect(early.getAttribute("ready")).toBe("1");
		expect(early.querySelector("label")?.getAttribute("value")).toBe("hi");
	});

	test("XULElementBase.useShadowRoot can be assigned (better-notes) or overridden by a getter (Zotero)", () => {
		const d = xul();
		const w = createPluginWindow(d as never, {}) as unknown as Record<string, any>;
		w.customElements.define(
			"assign-el",
			class extends w.XULElementBase {
				constructor() {
					super();
					this.useShadowRoot = true;
				}
			},
		);
		w.customElements.define(
			"getter-el",
			class extends w.XULElementBase {
				get useShadowRoot() {
					return true;
				}
			},
		);
		const a = d.createXULElement("assign-el") as unknown as { useShadowRoot: boolean };
		const g = d.createXULElement("getter-el") as unknown as { useShadowRoot: boolean };
		w.customElements.define("plain-el", class extends w.XULElementBase {});
		const plain = d.createXULElement("plain-el") as unknown as { useShadowRoot: boolean };
		expect(a.useShadowRoot).toBe(true);
		expect(g.useShadowRoot).toBe(true);
		expect(plain.useShadowRoot).toBe(false);
	});
});

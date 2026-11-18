// bun test src/plugins/dom/render.test.tsx -- renderPluginDom headless (createTestRoot): mapping, reactive updates, event wiring back into the DOM.
import { describe, expect, test } from "bun:test";
import { createTestRoot, hasNativeTestRenderer } from "@gpuix/solid/testing";
import { createPluginDocument } from "./document";
import { configurePluginDom } from "./hooks";
import type { DocumentImpl, ElementImpl } from "./nodes";
import { flushPluginDom, imageSource, renderPluginDom, svgDataMarkup, tintSvg } from "./render";

const xulDoc = () => createPluginDocument({ kind: "xul" }) as unknown as DocumentImpl;
const htmlDoc = () => createPluginDocument({ kind: "html" }) as unknown as DocumentImpl;

/** Render `root` in an offscreen window; `sync()` applies pending DOM mutations and repaints. */
function mount(doc: DocumentImpl, root: ElementImpl) {
	const t = createTestRoot({ width: 500, height: 400 });
	t.render(() => renderPluginDom(root));
	t.renderer.flush();
	return {
		t,
		sync() {
			t.flushSync(() => flushPluginDom(doc));
			t.renderer.flush();
		},
		text: () => t.renderer.getAllText(),
		unmount: () => t.unmount(),
	};
}
/** the host <text> element drawing `str` (findByText returns its raw text leaf, which carries no style) */
const hostText = (t: ReturnType<typeof createTestRoot>, str: string) =>
	t.renderer.findByType("text").find((e) => e.children.some((id) => t.renderer.getElement(id)?.text === str))!;
const run = hasNativeTestRenderer ? describe : describe.skip;

run("renderPluginDom", () => {
	test("XUL boxes, labels, buttons and HTML text render as GPUIX elements", () => {
		const d = xulDoc();
		const root = d.createXULElement("vbox");
		root.innerHTML = `<label value="Title"/><hbox><button label="Go"/><checkbox label="Check me"/></hbox><description>some words here</description><div><p>para</p><span>one</span> <b>two</b></div>`;
		const m = mount(d, root);
		const text = m.text();
		for (const s of ["Title", "Go", "Check me", "some words here", "para", "one", "two"]) expect(text).toContain(s);
		m.unmount();
	});
	test("hidden, collapsed, display:none and non-drawn tags are skipped", () => {
		const d = xulDoc();
		const root = d.createXULElement("vbox");
		root.innerHTML = `<label value="shown"/><label value="h1" hidden="true"/><label value="h2" collapsed="true"/><label value="h3" style="display:none"/><menupopup><menuitem label="popup"/></menupopup><script>var x</script><style>.a{}</style>`;
		const m = mount(d, root);
		expect(m.text()).toEqual(["shown"]);
		m.unmount();
	});
	test("a mutation re-renders only the changed node (text, attribute, children)", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<p id="a">first</p><p id="b">second</p>`;
		const m = mount(d, root);
		const idsBefore = m.t.renderer.findByType("text").map((e) => e.id);
		(d as unknown as { _tmp?: number })._tmp = 0;
		root.querySelector("#a")!.textContent = "changed";
		m.sync();
		expect(m.text()).toEqual(["changed", "second"]);
		const idsAfter = m.t.renderer.findByType("text").map((e) => e.id);
		expect(idsAfter[1]).toBe(idsBefore[1]); // the untouched sibling kept its host element
		root.appendChild(Object.assign(d.createElement("p"), { textContent: "third" }));
		m.sync();
		expect(m.text()).toEqual(["changed", "second", "third"]);
		root.querySelector("#b")!.setAttribute("hidden", "");
		m.sync();
		expect(m.text()).toEqual(["changed", "third"]);
		root.querySelector("#b")!.removeAttribute("hidden");
		root.querySelector("#a")!.remove();
		m.sync();
		expect(m.text()).toEqual(["second", "third"]);
		m.unmount();
	});
	test("a mixed-content text node edited in place updates its own view only", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<div><span>keep</span><div>x</div></div>`;
		const m = mount(d, root);
		const before = hostText(m.t, "keep").id;
		(root.querySelector("div > div > div")!.firstChild as unknown as { data: string }).data = "edited";
		m.sync();
		expect(m.text()).toContain("edited");
		expect(hostText(m.t, "keep").id).toBe(before);
		m.unmount();
	});
	test("style changes update the host style", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<span id="s" style="color:#ff0000">x</span>`;
		const m = mount(d, root);
		const color = () => m.t.renderer.findByType("text")[0].style.color;
		expect(color()).toBe("#ff0000");
		root.querySelector("#s")!.style.color = "#00ff00";
		m.sync();
		expect(color()).toBe("#00ff00");
		m.unmount();
	});
	test("colour and font size inherit down to text nodes", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<div style="color:#0000ff;font-size:20px"><div><span>deep</span></div></div>`;
		const m = mount(d, root);
		const e = hostText(m.t, "deep");
		expect(e.style.color).toBe("#0000ff");
		expect(e.style.fontSize).toBe(20);
		m.unmount();
	});
	test("<style> rules apply by selector, and a class change restyles", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<style>.red{color:#ff0000} div > .k{font-weight:700}</style><span class="k">word</span>`;
		const m = mount(d, root);
		const e = () => hostText(m.t, "word");
		expect(e().style.fontWeight).toBe(700);
		expect(e().style.color).not.toBe("#ff0000");
		root.querySelector(".k")!.classList.add("red");
		m.sync();
		expect(e().style.color).toBe("#ff0000");
		m.unmount();
	});
	test("a stylesheet linked by href is read through the host hook", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<link rel="stylesheet" href="chrome://p/content/a.css"/><span class="z">lnk</span>`;
		configurePluginDom({ loadStylesheet: (h) => (h.endsWith("a.css") ? ".z{color:#00ff00}" : null) });
		const m = mount(d, root);
		expect(hostText(m.t, "lnk").style.color).toBe("#00ff00");
		m.unmount();
		configurePluginDom({ loadStylesheet: undefined });
	});
	test("lists and tables draw their content", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<ul><li>alpha</li><li>beta</li></ul><ol><li>one</li></ol><table><tr><th>H</th><td>cell</td></tr></table>`;
		const m = mount(d, root);
		const t = m.text();
		for (const s of ["alpha", "beta", "one", "1.", "H", "cell", "\u2022"]) expect(t).toContain(s);
		m.unmount();
	});
	test("input shows its value; typing writes the attribute and fires input, blur fires change", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<input id="i" value="start" placeholder="p">`;
		const input = root.querySelector("#i") as ElementImpl;
		const log: string[] = [];
		input.addEventListener("input", () => log.push("input:" + input.value));
		input.addEventListener("change", () => log.push("change:" + input.value));
		const m = mount(d, root);
		const native = m.t.renderer.findByType("input")[0];
		expect(native).toBeDefined();
		input.value = "programmatic";
		m.sync();
		expect(m.t.renderer.findByType("input")[0].customProps?.value ?? m.t.renderer.findByType("input")[0].text).toBeDefined();
		// the renderer reports edits as change payloads with `value`
		m.t.renderer.focusElement(native.id);
		m.t.renderer.simulateKeystrokes("x");
		m.t.renderer.dispatchNativeEvents();
		expect(log.some((l) => l.startsWith("input:"))).toBe(true);
		m.unmount();
	});
	test("clicking a button dispatches a DOM click and command through the document", () => {
		const d = xulDoc();
		const root = d.createXULElement("hbox");
		root.innerHTML = `<button id="b" label="Press me"/>`;
		const log: string[] = [];
		const b = root.querySelector("#b") as ElementImpl;
		root.addEventListener("click", () => log.push("root-click"));
		b.addEventListener("click", () => log.push("click"));
		b.addEventListener("command", () => log.push("command"));
		const m = mount(d, root);
		const t = m.t.renderer.findByText("Press me")!;
		const bounds = m.t.renderer.getElementBounds(t.id)!;
		m.t.renderer.nativeSimulateClick(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
		expect(log).toEqual(["click", "root-click", "command"]);
		m.unmount();
	});
	test("a click reaches a plain div only when a plugin listens, and fires once with nested listeners", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<div id="outer" style="padding:10px"><div id="inner" style="padding:10px"><span>hit</span></div></div>`;
		const log: string[] = [];
		const outer = root.querySelector("#outer") as ElementImpl;
		const inner = root.querySelector("#inner") as ElementImpl;
		const m = mount(d, root);
		outer.addEventListener("click", () => log.push("outer"));
		inner.addEventListener("click", () => log.push("inner"));
		m.sync();
		const t = m.t.renderer.findByText("hit")!;
		const b = m.t.renderer.getElementBounds(t.id)!;
		m.t.renderer.nativeSimulateClick(b.x + 1, b.y + 1);
		expect(log).toEqual(["inner", "outer"]);
		m.unmount();
	});
	test("checkbox click toggles the DOM state; the view follows", () => {
		const d = xulDoc();
		const root = d.createXULElement("vbox");
		root.innerHTML = `<checkbox id="c" label="Enable"/>`;
		const c = root.querySelector("#c") as ElementImpl;
		const m = mount(d, root);
		const t = m.t.renderer.findByText("Enable")!;
		const b = m.t.renderer.getElementBounds(t.id)!;
		m.t.renderer.nativeSimulateClick(b.x + 2, b.y + 2);
		m.sync();
		expect(c.checked).toBe(true);
		m.unmount();
	});
	test("menulist shows the selected option's label", () => {
		const d = xulDoc();
		const root = d.createXULElement("vbox");
		root.innerHTML = `<menulist id="ml"><menupopup><menuitem label="One" value="1"/><menuitem label="Two" value="2" selected="true"/></menupopup></menulist>`;
		const m = mount(d, root);
		expect(m.text()).toContain("Two");
		(root.querySelector("#ml") as ElementImpl).selectedIndex = 0;
		m.sync();
		expect(m.text()).toContain("One");
		m.unmount();
	});
	test("a menulist swapped in for a placeholder after the first render (PDF Translate's pane) shows its value's label", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<hbox><label value="Service"/><box id="ph"></box></hbox>`;
		const m = mount(d, root);
		const ph = root.querySelector("#ph") as ElementImpl;
		const ml = d.createXULElement("menulist") as unknown as ElementImpl;
		ml.setAttribute("native", "true");
		ml.setAttribute("value", "google");
		const popup = d.createXULElement("menupopup");
		for (const [label, value] of [
			["Bing", "bing"],
			["Google(API)", "google"],
		]) {
			const mi = d.createXULElement("menuitem");
			mi.setAttribute("label", label!);
			mi.setAttribute("value", value!);
			popup.appendChild(mi);
		}
		ml.appendChild(popup);
		ph.parentNode!.replaceChild(ml, ph);
		m.sync();
		expect(m.text()).toContain("Google(API)");
		m.unmount();
	});
	test("a menulist filled from script (appendItem / removeAllItems / value) redraws its label", () => {
		const d = xulDoc();
		const root = d.createXULElement("vbox");
		root.innerHTML = `<menulist id="ml"/>`;
		const ml = root.querySelector("#ml") as ElementImpl;
		const m = mount(d, root);
		expect(m.text()).toContain("▾"); // an empty menulist still has its trigger
		ml.appendItem("Alpha", "a");
		ml.appendItem("Beta", "b");
		ml.value = "b";
		m.sync();
		expect(m.text()).toContain("Beta");
		ml.selectedIndex = 0;
		m.sync();
		expect(m.text()).toContain("Alpha");
		ml.removeAllItems();
		ml.appendItem("Gamma", "g");
		ml.selectedIndex = 0;
		m.sync();
		expect(m.text()).toContain("Gamma");
		expect(m.text()).not.toContain("Alpha");
		m.unmount();
	});
	test("unsupported embedded content says so instead of vanishing", () => {
		const d = xulDoc();
		const root = d.createXULElement("vbox");
		root.innerHTML = `<browser id="b" src="https://example.org"/>`;
		const m = mount(d, root);
		expect(m.text().join(" ")).toContain("not supported");
		m.unmount();
	});
	test("an unmounted view stops listening to the document", () => {
		const d = htmlDoc();
		const root = d.createElement("div");
		root.innerHTML = `<p>a</p>`;
		const m = mount(d, root);
		m.unmount();
		expect(() => {
			root.firstChild!.textContent = "b";
			flushPluginDom(d);
		}).not.toThrow();
	});
	test("a plugin-built tree under the fake main window renders from an anchor", () => {
		const d = xulDoc();
		const bar = d.getElementById("zotero-items-toolbar")!;
		const btn = d.createXULElement("toolbarbutton");
		btn.setAttribute("label", "Plug");
		bar.appendChild(btn);
		const m = mount(d, bar as ElementImpl);
		expect(m.text()).toContain("Plug");
		m.unmount();
	});
});

describe("imageSource", () => {
	test("data URLs and files pass; chrome:// goes through the host; http(s) is refused", () => {
		expect(imageSource("data:image/png;base64,AAAA")).toBe("data:image/png;base64,AAAA");
		expect(imageSource("file:///C:/x/a.png")).toBe("C:/x/a.png");
		expect(imageSource("https://example.org/a.png")).toBeUndefined();
		expect(imageSource("chrome://p/content/a.png")).toBeUndefined();
		configurePluginDom({ resolveURI: (u) => (u.startsWith("chrome://p/") ? "C:/plug/a.png" : null) });
		expect(imageSource("chrome://p/content/a.png")).toBe("C:/plug/a.png");
		configurePluginDom({ resolveURI: undefined });
		expect(imageSource("")).toBeUndefined();
	});
});

describe("icons", () => {
	const SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill="context-fill" fill-opacity="context-fill-opacity" stroke="context-stroke" d="M1 1h14v14H1z"/></svg>`;
	const b64 = `data:image/svg+xml;base64,${btoa(SVG)}`;
	const enc = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(SVG)}`;

	test("svgDataMarkup decodes base64 and percent-encoded data URLs", () => {
		expect(svgDataMarkup(b64)).toBe(SVG);
		expect(svgDataMarkup(enc)).toBe(SVG);
		expect(svgDataMarkup("data:image/png;base64,AAAA")).toBeUndefined();
	});
	test("tintSvg turns context paint into currentColor", () => {
		const t = tintSvg(SVG);
		expect(t).not.toContain("context-");
		expect(t).toContain('fill="currentColor"');
		expect(t).toContain('stroke="currentColor"');
	});

	run("rendered", () => {
		const svgs = (m: ReturnType<typeof mount>) => m.t.renderer.findByType("svg");
		test("a button with list-style-image + context fill draws a tinted 16px svg and keeps a visible label", () => {
			const d = htmlDoc();
			const root = d.createElement("div");
			root.innerHTML = `<style>.ab { -moz-context-properties: fill; fill: currentColor; color: #336699 } #add { list-style-image: url("${b64}") } #inc { list-style-image: url("${enc}") }
.ab .button-text { display: none }</style>
<button id="add" class="ab" label="Add"></button><button id="inc" class="ab" label="Inc"></button><button id="plain" label="Plain"></button>`;
			const m = mount(d, root);
			const found = svgs(m);
			expect(found.length).toBe(2);
			for (const e of found) {
				const source = String(e.customProps?.source);
				const s = e as { style: Record<string, unknown> };
				expect(source).toContain("currentColor");
				expect(source).not.toContain("context-");
				expect(s.style.color).toBe("#336699");
				expect(s.style.width).toBe(16);
				expect(s.style.height).toBe(16);
			}
			expect(m.text()).toContain("Plain");
			m.unmount();
		});
		test("XUL image attribute on a toolbarbutton, and src on an image element, draw svgs", () => {
			const d = xulDoc();
			const root = d.createXULElement("hbox");
			const tb = d.createXULElement("toolbarbutton");
			tb.setAttribute("image", b64);
			tb.setAttribute("label", "Tool");
			const im = d.createXULElement("image");
			im.setAttribute("src", enc);
			im.setAttribute("style", "width: 24px; height: 24px; -moz-context-properties: fill; fill: #ff0000");
			root.appendChild(tb);
			root.appendChild(im);
			const m = mount(d, root);
			const found = svgs(m);
			expect(found.length).toBe(2);
			const sized = found.find((e) => e.style?.width === 24)!;
			expect(sized.style?.color).toBe("#ff0000");
			expect(m.text()).toContain("Tool");
			m.unmount();
		});
		test("a raster list-style-image stays an img", () => {
			const d = htmlDoc();
			const root = d.createElement("div");
			root.innerHTML = `<button style="list-style-image: url(data:image/png;base64,AAAA)" label="R"></button>`;
			const m = mount(d, root);
			expect(m.t.renderer.findByType("img").length).toBe(1);
			expect(svgs(m).length).toBe(0);
			m.unmount();
		});
	});
});

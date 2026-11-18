// bun test src/plugins/dom/css.test.ts -- CSS text parsing and the CSS subset -> GPUIX style conversion.
import { describe, expect, test } from "bun:test";
import { convertDeclarations, parseColor, parseLength } from "./css";
import { parseDeclarations, parseStylesheet, splitValue } from "./cssparse";
import { matchSpecificity } from "./selector";
import { createPluginDocument } from "./document";
import type { DocumentImpl } from "./nodes";

const conv = (css: string, extra: Partial<Parameters<typeof convertDeclarations>[1]> = {}) =>
	convertDeclarations(parseDeclarations(css), { mode: "light", fontSize: 13, vars: {}, ...extra });

describe("parsing", () => {
	test("declarations: comments, !important, parens and quotes containing ; and :", () => {
		expect(parseDeclarations("a: 1; /* x: y */ b: url(data:image/png;base64,AA) !important; --c : d e;")).toEqual([
			["a", "1"],
			["b", "url(data:image/png;base64,AA)"],
			["--c", "d e"],
		]);
		expect(parseDeclarations("Color: RED")).toEqual([["color", "RED"]]);
		expect(parseDeclarations("junk; : ; a:")).toEqual([]);
	});
	test("stylesheets: rules in order, at-rules skipped", () => {
		const rules = parseStylesheet(
			`@import url(x.css); @media (min-width: 1px) { .m { color: red } } .a, .b > c { color: blue; margin: 0 } #x{padding:1px}`,
		);
		expect(rules.map((r) => r.selector)).toEqual([".a, .b > c", "#x"]);
		expect(rules[0].decls).toEqual([
			["color", "blue"],
			["margin", "0"],
		]);
		expect(rules[1].order).toBe(1);
	});
	test("splitValue keeps functions whole", () => {
		expect(splitValue("1px solid rgb(1, 2, 3)")).toEqual(["1px", "solid", "rgb(1, 2, 3)"]);
	});
	test("specificity: id beats class beats type", () => {
		const d = createPluginDocument({ kind: "html" }) as unknown as DocumentImpl;
		const e = d.createElement("div");
		e.id = "i";
		e.className = "c";
		const sel = (s: string) => matchSpecificity(e as never, s);
		expect(sel("#i")).toBeGreaterThan(sel(".c"));
		expect(sel(".c")).toBeGreaterThan(sel("div"));
		expect(sel("span")).toBe(-1);
	});
});

describe("colours and lengths", () => {
	const ctx = { mode: "light" as const, color: "#112233" };
	test("hex, rgb, hsl, names, currentColor, light-dark, system colours", () => {
		expect(parseColor("#fff", ctx)).toBe("#ffffff");
		expect(parseColor("#FF8800", ctx)).toBe("#ff8800");
		expect(parseColor("rgb(255, 0, 0)", ctx)).toBe("#ff0000");
		expect(parseColor("rgba(0, 0, 0, 0.5)", ctx)).toBe("rgba(0, 0, 0, 0.5)");
		expect(parseColor("hsl(0, 100%, 50%)", ctx)).toBe("#ff0000");
		expect(parseColor("red", ctx)).toBe("#ff0000");
		expect(parseColor("transparent", ctx)).toBe("rgba(0, 0, 0, 0)");
		expect(parseColor("currentColor", ctx)).toBe("#112233");
		expect(parseColor("light-dark(#000000, #ffffff)", ctx)).toBe("#000000");
		expect(parseColor("light-dark(#000000, #ffffff)", { ...ctx, mode: "dark" })).toBe("#ffffff");
		expect(parseColor("Canvas", ctx)).toMatch(/^#|rgba/);
		expect(parseColor("not-a-colour", ctx)).toBeUndefined();
	});
	test("lengths: px, em, %, pt, auto, calc is rejected", () => {
		expect(parseLength("12px", 13)).toBe(12);
		expect(parseLength("2em", 10)).toBe(20);
		expect(parseLength("50%", 13)).toBe("50%");
		expect(parseLength("9pt", 13)).toBe(12);
		expect(parseLength("auto", 13)).toBe("auto");
		expect(parseLength("calc(1px + 2px)", 13)).toBeUndefined();
	});
});

describe("convertDeclarations", () => {
	test("flex layout", () => {
		const { box } = conv(
			"display: flex; flex-direction: column; flex-wrap: wrap; gap: 6px; align-items: center; justify-content: space-between; flex: 1",
		);
		expect(box).toMatchObject({
			display: "flex",
			flexDirection: "column",
			flexWrap: "wrap",
			rowGap: 6,
			columnGap: 6,
			alignItems: "center",
			justifyContent: "space-between",
			flexGrow: 1,
			flexShrink: 1,
			flexBasis: 0,
		});
		expect(conv("align-items: start").box.alignItems).toBe("flex-start");
		expect(conv("flex: none").box).toMatchObject({ flexGrow: 0, flexShrink: 0 });
		expect(conv("flex: 2 0 10px").box).toMatchObject({ flexGrow: 2, flexShrink: 0, flexBasis: 10 });
	});
	test("margin and padding shorthands and sides", () => {
		expect(conv("margin: 1px 2px").box).toMatchObject({ marginTop: 1, marginRight: 2, marginBottom: 1, marginLeft: 2 });
		expect(conv("padding: 1px 2px 3px 4px").box).toMatchObject({ paddingTop: 1, paddingRight: 2, paddingBottom: 3, paddingLeft: 4 });
		expect(conv("padding: 4px; padding-left: 10px").box).toMatchObject({ paddingTop: 4, paddingLeft: 10 });
	});
	test("sizes, position, overflow, opacity", () => {
		expect(conv("width: 100%; height: 20px; min-width: 5px; max-height: 9px").box).toMatchObject({
			width: "100%",
			height: 20,
			minWidth: 5,
			maxHeight: 9,
		});
		expect(conv("position: absolute; top: 1px; left: 2px").box).toMatchObject({ position: "absolute", top: 1, left: 2 });
		expect(conv("overflow: auto").box.overflow).toBe("scroll");
		expect(conv("overflow: hidden auto").box).toMatchObject({ overflowX: "hidden", overflowY: "scroll" });
		expect(conv("opacity: 0.5").box.opacity).toBe(0.5);
	});
	test("colour, background, border, radius", () => {
		const r = conv("color: #123456; background: url(x.png) rgb(1, 2, 3) no-repeat; border: 2px dashed red; border-radius: 6px");
		expect(r.text.color).toBe("#123456");
		expect(r.box).toMatchObject({
			backgroundColor: "#010203",
			borderWidth: 2,
			borderStyle: "dashed",
			borderColor: "#ff0000",
			borderRadius: 6,
		});
		expect(conv("border-bottom: 1px solid red").box.borderBottomWidth).toBe(1);
		expect(conv("border: none").box.borderWidth).toBe(0);
		expect(conv("border-radius: 50%").box.borderRadius).toBe(9999);
		expect(conv("border-top-left-radius: 3px").box.borderTopLeftRadius).toBe(3);
	});
	test("text properties are returned separately (they inherit)", () => {
		const r = conv(
			"font-size: 2em; font-weight: bold; font-family: 'Courier New', monospace; text-align: center; line-height: 1.5; white-space: nowrap; text-decoration: underline",
		);
		expect(r.text).toMatchObject({
			fontSize: 26,
			fontWeight: 700,
			fontFamily: "Cascadia Mono",
			textAlign: "center",
			lineHeight: 39,
			whiteSpace: "nowrap",
			textDecoration: "underline",
		});
		expect(r.box.fontSize).toBeUndefined();
	});
	test("em in other properties follows the element's own font-size", () => {
		expect(conv("padding: 1em; font-size: 10px").box.paddingTop).toBe(10);
	});
	test("display:none hides; unsupported values are ignored without throwing", () => {
		expect(conv("display: none").hidden).toBe(true);
		const r = conv("width: calc(100% - 4px); background: linear-gradient(red, blue); transform: rotate(1deg); color: nonsense");
		expect(r.box.width).toBeUndefined();
		expect(r.box.backgroundColor).toBeUndefined();
		expect(r.text.color).toBeUndefined();
	});
	test("custom properties: var() with fallback, inheritance and Zotero token variables", () => {
		expect(conv("--c: #010203; color: var(--c)").text.color).toBe("#010203");
		expect(conv("color: var(--missing, #0a0b0c)").text.color).toBe("#0a0b0c");
		expect(conv("color: var(--p)", { vars: { "--p": "#111111" } }).text.color).toBe("#111111");
		expect(conv("color: var(--fill-secondary)").text.color).toBeDefined();
		expect(conv("--a: 4px; padding: var(--a)").box.paddingTop).toBe(4);
		expect(conv("--x: 1px").vars).toEqual({ "--x": "1px" });
	});
	test("currentColor follows the inherited colour", () => {
		expect(conv("border: 1px solid currentColor", { color: "#abcdef" }).box.borderColor).toBe("#abcdef");
	});
});

describe("images and context paint", () => {
	test("list-style-image: quoted, unquoted, base64, percent-encoded, none", () => {
		expect(conv(`list-style-image: url("data:image/svg+xml;base64,AAA=")`).image).toBe("data:image/svg+xml;base64,AAA=");
		expect(conv(`list-style-image: url('chrome://p/content/a.svg')`).image).toBe("chrome://p/content/a.svg");
		expect(conv(`list-style-image: url(resource://p/a.png)`).image).toBe("resource://p/a.png");
		expect(conv(`list-style-image: url("data:image/svg+xml;charset=utf-8,%3Csvg fill='context-fill'/%3E")`).image).toBe(
			"data:image/svg+xml;charset=utf-8,%3Csvg fill='context-fill'/%3E",
		);
		expect(conv(`list-style-image: none`).image).toBeNull();
		expect(conv(`color: red`).image).toBeUndefined();
	});
	test("-moz-context-properties and fill / stroke", () => {
		const c = conv(`-moz-context-properties: fill, fill-opacity; fill: currentColor; color: #112233`);
		expect(c.contextProps).toEqual({ fill: true, stroke: false });
		expect(c.fill).toBe("#112233"); // currentColor resolves to the final colour, whatever the order
		expect(conv(`-moz-context-properties: stroke; stroke: #ff0000`).contextProps).toEqual({ fill: false, stroke: true });
		expect(conv(`-moz-context-properties: stroke; stroke: #ff0000`).stroke).toBe("#ff0000");
		expect(conv(`fill: currentColor`, { color: "#abcdef" }).fill).toBe("#abcdef");
		expect(conv(`-moz-context-properties: none`).contextProps).toBeUndefined();
	});
});

// A CSS subset -> GPUIX style objects (same prop names as src/theme.ts tw(): numbers are px, colours are #hex / rgba()).
// Supported: display (none, flex, grid), flex-*, align-*, justify-content, gap, margin, padding, width/height/min/max, position and
// offsets, color, background(-color), font-size/weight/family, text-align, line-height, white-space, text-decoration, text-overflow,
// border (+ -width/-color/-style, per-side width), border-radius (+ corners), overflow, opacity, cursor, pointer-events,
// user-select, visibility, aspect-ratio, var(--x[, fallback]), light-dark(), system colours and Zotero's own --fill-* / --material-*
// variables mapped onto Zinc's theme tokens. Not supported: calc(), gradients, shadows, transforms, transitions, media queries.
import type { Mode, Style } from "../../contracts";
import { fontFamilyNames, tokens } from "../../theme";
import { splitValue } from "./cssparse";

/** Inheritable text properties: applied to <text> nodes and passed down the tree. */
export interface TextProps {
	color?: string;
	fontSize?: number;
	fontWeight?: number;
	fontFamily?: string;
	textAlign?: string;
	lineHeight?: number;
	whiteSpace?: string;
	textDecoration?: string;
}

export interface CssCtx {
	mode: Mode;
	/** inherited font size, the base of em / % */
	fontSize: number;
	/** inherited colour (currentColor) */
	color?: string;
	/** inherited custom properties */
	vars: Record<string, string>;
}
export interface Converted {
	box: Style;
	text: TextProps;
	hidden: boolean;
	/** custom properties declared here (merge into the children's `vars`) */
	vars: Record<string, string>;
	/** `list-style-image: url(...)` (the url, unquoted) or `image` for `none`; not inherited */
	image?: string | null;
	/** `-moz-context-properties`: which of fill / stroke the element hands to its SVG image (context-fill / context-stroke) */
	contextProps?: { fill: boolean; stroke: boolean };
	/** computed `fill` / `stroke` ("#rrggbb" / rgba); `fill: currentColor` resolves to the element's final `color` */
	fill?: string;
	stroke?: string;
}

/** The url inside `url("...")` / `url('...')` / `url(...)`, or undefined when `v` is not a single url(). */
export function parseUrl(v: string): string | undefined {
	const m = /^url\(\s*(?:"([\s\S]*?)"|'([\s\S]*?)'|([^"')][\s\S]*?))\s*\)(?:\s|$)/i.exec(v.trim());
	return m ? (m[1] ?? m[2] ?? m[3]) : undefined;
}

// ------------------------------------------------------------------------------------------------ colours

/** Zotero / Firefox colour variables and system colours -> theme token names. */
const VAR_TOKENS: Record<string, string> = {
	"--fill-primary": "foreground",
	"--fill-secondary": "muted-foreground",
	"--fill-tertiary": "border",
	"--fill-quarternary": "muted",
	"--fill-quaternary": "muted",
	"--fill-quinary": "muted",
	"--material-background": "background",
	"--material-sidepane": "card",
	"--material-toolbar": "card",
	"--material-tabbar": "card",
	"--material-mix-quinary": "muted",
	"--material-mix-quarternary": "muted",
	"--color-background": "background",
	"--color-background50": "background",
	"--color-toolbar": "card",
	"--color-border": "border",
	"--color-accent": "primary",
	"--color-accent50": "primary-soft",
	"--accent-blue": "primary",
	"--accent-azure": "primary",
	"--accent-blue10": "primary-soft",
	"--accent-blue30": "primary-line",
	"--accent-red": "destructive",
	"--accent-white": "primary-foreground",
	"--tab-border-color": "border",
	"--in-content-page-color": "foreground",
	"--in-content-page-background": "background",
};
const SYSTEM_COLORS: Record<string, string> = {
	canvas: "background",
	canvastext: "foreground",
	graytext: "muted-foreground",
	buttonface: "secondary",
	buttontext: "secondary-foreground",
	buttonborder: "input",
	field: "background",
	fieldtext: "foreground",
	highlight: "primary",
	highlighttext: "primary-foreground",
	linktext: "primary",
	"-moz-dialog": "background",
	"-moz-dialogtext": "foreground",
	"-moz-field": "background",
	"-moz-fieldtext": "foreground",
	"-moz-default-background-color": "background",
};
const NAMED: Record<string, string> = {
	red: "#ff0000",
	green: "#008000",
	blue: "#0000ff",
	yellow: "#ffff00",
	orange: "#ffa500",
	purple: "#800080",
	pink: "#ffc0cb",
	gray: "#808080",
	grey: "#808080",
	silver: "#c0c0c0",
	white: "#ffffff",
	black: "#000000",
	brown: "#a52a2a",
	cyan: "#00ffff",
	magenta: "#ff00ff",
	teal: "#008080",
	navy: "#000080",
	lightgray: "#d3d3d3",
	lightgrey: "#d3d3d3",
	darkgray: "#a9a9a9",
	darkgrey: "#a9a9a9",
	crimson: "#dc143c",
	gold: "#ffd700",
	transparent: "rgba(0, 0, 0, 0)",
};

const hex2 = (n: number) =>
	Math.round(Math.max(0, Math.min(255, n)))
		.toString(16)
		.padStart(2, "0");

function hslToRgb(h: number, s: number, l: number): [number, number, number] {
	h = (((h % 360) + 360) % 360) / 360;
	const a = s * Math.min(l, 1 - l);
	const f = (n: number) => {
		const k = (n + h * 12) % 12;
		return l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1));
	};
	return [f(0) * 255, f(8) * 255, f(4) * 255];
}

/** A CSS colour -> "#rrggbb" / "rgba(...)" (what GPUIX takes), or undefined when it cannot be resolved. */
export function parseColor(raw: string, ctx: Pick<CssCtx, "mode" | "color">): string | undefined {
	const v = raw.trim().toLowerCase();
	if (!v) return undefined;
	if (v === "currentcolor") return ctx.color;
	if (v === "inherit" || v === "initial" || v === "unset") return undefined;
	const sys = SYSTEM_COLORS[v];
	if (sys) return tokens[ctx.mode][sys];
	if (NAMED[v]) return NAMED[v];
	if (/^#[0-9a-f]{6}$/.test(v)) return v;
	let m = /^#([0-9a-f]{3,4})$/.exec(v);
	if (m) {
		const [r, g, b, a] = [...m[1]].map((c) => parseInt(c + c, 16));
		return a === undefined ? `#${hex2(r)}${hex2(g)}${hex2(b)}` : `rgba(${r}, ${g}, ${b}, ${+(a / 255).toFixed(3)})`;
	}
	m = /^#([0-9a-f]{8})$/.exec(v);
	if (m) {
		const n = (i: number) => parseInt(m![1].slice(i, i + 2), 16);
		return `rgba(${n(0)}, ${n(2)}, ${n(4)}, ${+(n(6) / 255).toFixed(3)})`;
	}
	m = /^rgba?\(\s*([\d.]+%?)[\s,]+([\d.]+%?)[\s,]+([\d.]+%?)(?:\s*[,/]\s*([\d.]+%?))?\s*\)$/.exec(v);
	if (m) {
		const ch = (s: string) => (s.endsWith("%") ? (parseFloat(s) / 100) * 255 : parseFloat(s));
		const a = m[4] === undefined ? 1 : m[4].endsWith("%") ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
		const [r, g, b] = [ch(m[1]), ch(m[2]), ch(m[3])];
		return a >= 0.9995
			? `#${hex2(r)}${hex2(g)}${hex2(b)}`
			: `rgba(${Math.round(r)}, ${Math.round(g)}, ${Math.round(b)}, ${+a.toFixed(3)})`;
	}
	m = /^hsla?\(\s*([\d.]+)(?:deg)?[\s,]+([\d.]+)%[\s,]+([\d.]+)%(?:\s*[,/]\s*([\d.]+%?))?\s*\)$/.exec(v);
	if (m) {
		const [r, g, b] = hslToRgb(+m[1], +m[2] / 100, +m[3] / 100);
		const a = m[4] === undefined ? 1 : m[4].endsWith("%") ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
		return a >= 0.9995
			? `#${hex2(r)}${hex2(g)}${hex2(b)}`
			: `rgba(${Math.round(r)}, ${Math.round(g)}, ${Math.round(b)}, ${+a.toFixed(3)})`;
	}
	m = /^light-dark\(\s*(.+?)\s*,\s*(.+?)\s*\)$/.exec(v);
	if (m) return parseColor(ctx.mode === "dark" ? m[2] : m[1], ctx);
	return undefined;
}

// ------------------------------------------------------------------------------------------------ lengths

const FONT_SIZE_KEYWORDS: Record<string, number> = {
	"xx-small": 9,
	"x-small": 10,
	small: 12,
	medium: 13,
	large: 16,
	"x-large": 20,
	"xx-large": 24,
	smaller: 11,
	larger: 15,
};

/** px number, "N%" or "auto"; undefined for anything else (calc(), vw, ...). `em` is relative to `fontSize`. */
export function parseLength(raw: string, fontSize: number): number | string | undefined {
	const v = raw.trim().toLowerCase();
	if (v === "auto") return "auto";
	const m = /^(-?[\d.]+)(px|em|rem|pt|%|ex|ch)?$/.exec(v);
	if (!m) return undefined;
	const n = parseFloat(m[1]);
	switch (m[2]) {
		case undefined:
		case "px":
			return n;
		case "em":
			return +(n * fontSize).toFixed(2);
		case "rem":
			return +(n * 13).toFixed(2);
		case "pt":
			return +(n * (4 / 3)).toFixed(2);
		case "ex":
		case "ch":
			return +(n * fontSize * 0.5).toFixed(2);
		case "%":
			return `${n}%`;
	}
	return undefined;
}

/** 1 to 4 values -> top, right, bottom, left. */
function box4(parts: string[]): [string, string, string, string] | undefined {
	if (parts.length === 0 || parts.length > 4) return undefined;
	const [a, b = a, c = a, d = b] = parts;
	return [a, b, c, d];
}

const BORDER_STYLES = new Set(["none", "hidden", "solid", "dashed", "dotted", "double", "groove", "ridge", "inset", "outset"]);
const WIDTH_KEYWORDS: Record<string, number> = { thin: 1, medium: 3, thick: 5 };

// ------------------------------------------------------------------------------------------------ conversion

function fontFamilyOf(v: string): string | undefined {
	const first = v
		.split(",")[0]
		.trim()
		.replace(/^["']|["']$/g, "")
		.toLowerCase();
	if (!first) return undefined;
	if (/mono|consolas|courier|menlo/.test(first) || first === "monospace") return "Cascadia Mono";
	if (/serif/.test(first) && !/sans/.test(first)) return fontFamilyNames.title;
	if (/georgia|times|garamond|palatino/.test(first)) return fontFamilyNames.title;
	return fontFamilyNames.sans;
}

/** Declarations (in cascade order) -> GPUIX box style, inheritable text props, `display:none` and own custom properties. */
export function convertDeclarations(decls: [string, string][], ctx: CssCtx): Converted {
	const vars: Record<string, string> = {};
	for (const [k, v] of decls) if (k.startsWith("--")) vars[k] = v;
	const scope = { ...ctx.vars, ...vars };
	const lookup = (name: string): string | undefined => {
		const own = scope[name];
		if (own !== undefined) return own;
		const t = VAR_TOKENS[name];
		return t ? tokens[ctx.mode][t] : undefined;
	};
	const sub = (v: string, depth = 0): string =>
		depth > 6
			? v
			: v.replace(/var\(\s*(--[\w-]+)\s*(?:,\s*([^()]*(?:\([^()]*\)[^()]*)*))?\)/g, (_m, name: string, fb?: string) =>
					sub(lookup(name) ?? fb ?? "", depth + 1),
				);

	const box: Style = {};
	const text: TextProps = {};
	let hidden = false;
	let fontSize = ctx.fontSize;
	let color = ctx.color;
	let image: string | null | undefined;
	let contextProps: { fill: boolean; stroke: boolean } | undefined;
	let fillRaw: string | undefined;
	let strokeRaw: string | undefined;
	const cc = (): Pick<CssCtx, "mode" | "color"> => ({ mode: ctx.mode, color });
	// font-size first: em lengths of the other declarations are relative to it
	for (const [k, raw] of decls) {
		if (k !== "font-size") continue;
		const v = sub(raw).trim().toLowerCase();
		const kw = FONT_SIZE_KEYWORDS[v];
		const len = kw ?? (v.endsWith("%") ? (parseFloat(v) / 100) * ctx.fontSize : parseLength(v, ctx.fontSize));
		if (typeof len === "number" && len > 0) text.fontSize = fontSize = len;
	}
	for (const [k, raw] of decls) {
		if (k.startsWith("--") || k === "font-size") continue;
		const v = sub(raw).trim();
		if (!v) continue;
		const len = (s: string) => parseLength(s, fontSize);
		const set = (name: string, s: string, allowAuto = true) => {
			const n = len(s);
			if (n !== undefined && (allowAuto || n !== "auto")) box[name] = n;
		};
		/** numeric-only GPUIX props (flexBasis) */
		const setNum = (name: string, s: string) => {
			const n = len(s);
			if (typeof n === "number") box[name] = n;
		};
		switch (k) {
			case "display":
				if (v === "none") hidden = true;
				else if (v === "flex" || v === "inline-flex") box.display = "flex";
				else if (v === "grid" || v === "inline-grid") box.display = "grid";
				break;
			case "visibility":
				if (v === "hidden" || v === "collapse") box.visibility = "hidden";
				break;
			case "flex-direction":
				if (["row", "column", "row-reverse", "column-reverse"].includes(v)) box.flexDirection = v;
				break;
			case "flex-wrap":
				if (["wrap", "nowrap", "wrap-reverse"].includes(v)) box.flexWrap = v;
				break;
			case "flex-flow": {
				for (const p of splitValue(v)) {
					if (["row", "column", "row-reverse", "column-reverse"].includes(p)) box.flexDirection = p;
					else if (["wrap", "nowrap", "wrap-reverse"].includes(p)) box.flexWrap = p;
				}
				break;
			}
			case "flex": {
				const p = splitValue(v);
				if (v === "none") Object.assign(box, { flexGrow: 0, flexShrink: 0, flexBasis: "auto" });
				else if (v === "auto") Object.assign(box, { flexGrow: 1, flexShrink: 1, flexBasis: "auto" });
				else if (/^-?[\d.]+$/.test(p[0] ?? "")) {
					box.flexGrow = parseFloat(p[0]);
					if (p[1] && /^[\d.]+$/.test(p[1])) {
						box.flexShrink = parseFloat(p[1]);
						setNum("flexBasis", p[2] ?? "0");
					} else {
						box.flexShrink = 1;
						setNum("flexBasis", p[1] ?? "0");
					}
				}
				break;
			}
			case "flex-grow":
			case "flex-shrink":
				if (/^[\d.]+$/.test(v)) box[k === "flex-grow" ? "flexGrow" : "flexShrink"] = parseFloat(v);
				break;
			case "flex-basis":
				setNum("flexBasis", v);
				break;
			case "align-items":
			case "align-self":
			case "align-content":
			case "justify-content": {
				const map: Record<string, string> = {
					start: "flex-start",
					end: "flex-end",
					"flex-start": "flex-start",
					"flex-end": "flex-end",
					center: "center",
					stretch: "stretch",
					baseline: "baseline",
					"space-between": "space-between",
					"space-around": "space-around",
					"space-evenly": "space-evenly",
					normal: "stretch",
				};
				const m = map[v];
				if (m)
					box[
						{
							"align-items": "alignItems",
							"align-self": "alignSelf",
							"align-content": "alignContent",
							"justify-content": "justifyContent",
						}[k]!
					] = m;
				break;
			}
			case "gap":
			case "grid-gap": {
				const p = splitValue(v);
				const r = len(p[0]);
				const c = len(p[1] ?? p[0]);
				if (typeof r === "number") box.rowGap = r;
				if (typeof c === "number") box.columnGap = c;
				break;
			}
			case "row-gap":
			case "column-gap": {
				const n = len(v);
				if (typeof n === "number") box[k === "row-gap" ? "rowGap" : "columnGap"] = n;
				break;
			}
			case "grid-template-columns":
			case "grid-template-rows": {
				// GPUIX takes a track count: repeat(N, ...) or the number of listed tracks
				const m = /^repeat\(\s*(\d+)/.exec(v);
				box[kebabCamel(k)] = m ? +m[1] : splitValue(v).length;
				break;
			}
			case "margin":
			case "padding": {
				const b = box4(splitValue(v));
				if (!b) break;
				const key = k;
				["Top", "Right", "Bottom", "Left"].forEach((side, i) => {
					const n = len(b[i]);
					if (n !== undefined && !(key === "padding" && n === "auto")) box[key + side] = n;
				});
				break;
			}
			case "margin-top":
			case "margin-right":
			case "margin-bottom":
			case "margin-left":
			case "padding-top":
			case "padding-right":
			case "padding-bottom":
			case "padding-left": {
				const [a, side] = k.split("-");
				set(a + side[0].toUpperCase() + side.slice(1), v);
				break;
			}
			case "width":
			case "height":
			case "min-width":
			case "min-height":
			case "max-width":
			case "max-height":
				if (v !== "none" && v !== "fit-content" && v !== "max-content" && v !== "min-content") set(kebabCamel(k), v);
				break;
			case "position":
				if (v === "relative" || v === "absolute") box.position = v;
				break;
			case "top":
			case "right":
			case "bottom":
			case "left":
				set(k, v, false);
				break;
			case "aspect-ratio": {
				const m = /^([\d.]+)(?:\s*\/\s*([\d.]+))?$/.exec(v);
				if (m) box.aspectRatio = parseFloat(m[1]) / (m[2] ? parseFloat(m[2]) : 1);
				break;
			}
			case "color": {
				const c = parseColor(v, cc());
				if (c) text.color = color = c;
				break;
			}
			case "list-style-image":
				if (v.toLowerCase() === "none") image = null;
				else {
					const u = parseUrl(v);
					if (u !== undefined) image = u;
				}
				break;
			case "list-style": {
				// shorthand: only a url() part matters
				const u = /url\(/i.test(v) ? parseUrl(v.slice(v.search(/url\(/i))) : undefined;
				if (u !== undefined) image = u;
				break;
			}
			case "-moz-context-properties": {
				const p = v.toLowerCase().split(/[\s,]+/);
				contextProps = p.includes("none") ? undefined : { fill: p.includes("fill"), stroke: p.includes("stroke") };
				break;
			}
			case "fill":
				fillRaw = v;
				break;
			case "stroke":
				strokeRaw = v;
				break;
			case "background":
			case "background-color": {
				// `background: url(...) ...` / gradients are skipped; a colour token anywhere in the shorthand is used
				const c =
					k === "background"
						? splitValue(v)
								.map((p) => parseColor(p, cc()))
								.find(Boolean)
						: parseColor(v, cc());
				if (c) box.backgroundColor = c;
				break;
			}
			case "opacity": {
				const n = parseFloat(v);
				if (!Number.isNaN(n)) box.opacity = Math.max(0, Math.min(1, n));
				break;
			}
			case "font-weight": {
				const w = v === "bold" ? 700 : v === "normal" ? 400 : v === "bolder" ? 700 : v === "lighter" ? 300 : parseInt(v, 10);
				if (w >= 100 && w <= 900) text.fontWeight = w;
				break;
			}
			case "font-family": {
				const f = fontFamilyOf(v);
				if (f) text.fontFamily = f;
				break;
			}
			case "font": {
				// only `<size> <family>` tails with an explicit px/pt/em size are read
				const m = /(?:^|\s)([\d.]+(?:px|pt|em|rem))(?:\/[\d.a-z]+)?\s+(.+)$/i.exec(v);
				if (m) {
					const n = len(m[1]);
					if (typeof n === "number") text.fontSize = fontSize = n;
					const f = fontFamilyOf(m[2]);
					if (f) text.fontFamily = f;
				}
				if (/\bbold\b/.test(v)) text.fontWeight = 700;
				break;
			}
			case "text-align":
				if (["left", "right", "center", "justify", "start", "end"].includes(v))
					text.textAlign = v === "start" ? "left" : v === "end" ? "right" : v;
				break;
			case "line-height": {
				if (v === "normal") break;
				const unitless = /^[\d.]+$/.test(v) ? parseFloat(v) * fontSize : len(v);
				if (typeof unitless === "number") text.lineHeight = +unitless.toFixed(2);
				break;
			}
			case "white-space":
				if (["nowrap", "normal", "pre", "pre-wrap", "pre-line"].includes(v)) text.whiteSpace = v;
				break;
			case "text-decoration":
			case "text-decoration-line":
				if (/underline|line-through/.test(v)) text.textDecoration = /line-through/.test(v) ? "line-through" : "underline";
				else if (v.startsWith("none")) text.textDecoration = "none";
				break;
			case "text-overflow":
				if (v === "ellipsis" || v === "clip") box.textOverflow = v;
				break;
			case "overflow":
			case "overflow-x":
			case "overflow-y": {
				const p = splitValue(v);
				const mapOv = (s: string) =>
					s === "auto" || s === "scroll" ? "scroll" : s === "hidden" || s === "clip" ? "hidden" : undefined;
				if (k === "overflow") {
					const x = mapOv(p[0]);
					const y = mapOv(p[1] ?? p[0]);
					if (x && x === y) box.overflow = x;
					else {
						if (x) box.overflowX = x;
						if (y) box.overflowY = y;
					}
				} else {
					const x = mapOv(p[0]);
					if (x) box[k === "overflow-x" ? "overflowX" : "overflowY"] = x;
				}
				break;
			}
			case "border":
			case "border-top":
			case "border-right":
			case "border-bottom":
			case "border-left": {
				let w: number | undefined;
				let c: string | undefined;
				let s: string | undefined;
				for (const p of splitValue(v)) {
					if (BORDER_STYLES.has(p)) s = p;
					else if (WIDTH_KEYWORDS[p] !== undefined) w = WIDTH_KEYWORDS[p];
					else if (typeof len(p) === "number" && /^[\d.-]/.test(p)) w = len(p) as number;
					else c = parseColor(p, cc()) ?? c;
				}
				if (s === "none" || s === "hidden") w = 0;
				else if (w === undefined && s) w = 1;
				const side = k === "border" ? "" : k.slice(7).replace(/^./, (x) => x.toUpperCase());
				if (w !== undefined) box[`border${side}Width`] = w;
				if (c) box.borderColor = c;
				if (s && s !== "none" && s !== "hidden") box.borderStyle = s === "dashed" || s === "dotted" ? s : "solid";
				break;
			}
			case "border-width": {
				const b = box4(splitValue(v));
				if (!b) break;
				["Top", "Right", "Bottom", "Left"].forEach((side, i) => {
					const n = WIDTH_KEYWORDS[b[i]] ?? len(b[i]);
					if (typeof n === "number") box[`border${side}Width`] = n;
				});
				break;
			}
			case "border-color": {
				const c = parseColor(splitValue(v)[0], cc());
				if (c) box.borderColor = c;
				break;
			}
			case "border-style":
				if (v === "none" || v === "hidden") box.borderWidth = 0;
				else if (BORDER_STYLES.has(v)) box.borderStyle = v === "dashed" || v === "dotted" ? v : "solid";
				break;
			case "border-radius": {
				const first = splitValue(v.split("/")[0])[0];
				const n = first.endsWith("%") ? (parseFloat(first) >= 50 ? 9999 : 6) : len(first);
				if (typeof n === "number") box.borderRadius = n;
				break;
			}
			case "border-top-left-radius":
			case "border-top-right-radius":
			case "border-bottom-left-radius":
			case "border-bottom-right-radius": {
				const n = len(splitValue(v)[0]);
				if (typeof n === "number") box[kebabCamel(k)] = n;
				break;
			}
			case "cursor":
				if (["pointer", "default", "text", "not-allowed", "grab", "move"].includes(v)) box.cursor = v;
				break;
			case "pointer-events":
				if (v === "none" || v === "auto") box.pointerEvents = v;
				break;
			case "user-select":
				if (v === "none" || v === "text" || v === "all" || v === "auto") box.userSelect = v;
				break;
		}
	}
	const out: Converted = { box, text, hidden, vars };
	if (image !== undefined) out.image = image;
	if (contextProps) out.contextProps = contextProps;
	// resolved last so `fill: currentColor` sees the final `color` whatever the declaration order
	const fill = fillRaw === undefined ? undefined : parseColor(fillRaw, cc());
	if (fill) out.fill = fill;
	const stroke = strokeRaw === undefined ? undefined : parseColor(strokeRaw, cc());
	if (stroke) out.stroke = stroke;
	return out;
}

const kebabCamel = (s: string) => s.replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());

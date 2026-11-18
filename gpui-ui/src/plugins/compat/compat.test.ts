// bun test src/plugins/compat -- the react / react-dom / virtualized-table stand-ins, driven the way zotero-plugin-toolkit's VirtualizedTableHelper does.
import { describe, expect, test } from "bun:test";
import type { PluginElement } from "../contract";
import { createPluginDocument } from "../dom/document";
import { DomEvent } from "../dom/nodes";
import { compatRequire } from "./index";

type Any = any;
const React = compatRequire("react") as Any;
const ReactDOM = compatRequire("react-dom") as Any;
const VT = compatRequire("components/virtualized-table") as Any;
const { IntlProvider } = compatRequire("react-intl") as Any;

const setup = () => {
	const doc = createPluginDocument({ kind: "html" });
	const container = doc.createElement("div");
	doc.documentElement.appendChild(container);
	return { doc, container };
};
const fire = (el: PluginElement, type: string, init: Record<string, unknown> = {}) =>
	el.dispatchEvent(new DomEvent(type, { bubbles: true, cancelable: true, ...init }));
const rowsOf = (c: PluginElement) => c.querySelectorAll(".row");

/** the toolkit helper's render(): props copied, ref captured, makeRowRenderer for getRowData, IntlProvider wrapper, createRoot */
function mountLikeToolkit(container: PluginElement, props: Record<string, unknown>) {
	let tree: Any;
	const vtableProps: Any = { id: "t", getRowCount: () => 0, ...props, ref: (r: Any) => (tree = r) };
	if (vtableProps.getRowData && !vtableProps.renderItem) vtableProps.renderItem = VT.makeRowRenderer(vtableProps.getRowData);
	const elem = React.createElement(IntlProvider, { locale: "en-US", messages: {} }, React.createElement(VT, vtableProps));
	ReactDOM.createRoot(container).render(elem);
	return () => tree;
}

describe("window.require routing", () => {
	test("known modules resolve, others keep throwing the Zinc error", () => {
		expect(typeof React.createElement).toBe("function");
		expect(typeof ReactDOM.createRoot).toBe("function");
		expect(typeof VT.makeRowRenderer).toBe("function");
		expect(typeof IntlProvider).toBe("function");
		// the trees need the Zotero object: without a context they stay unsupported
		expect(() => compatRequire("chrome://zotero/content/collectionTree.js")).toThrow(/not supported in Zinc/);
		expect(() => compatRequire("components/nope")).toThrow(/components\/nope/);
	});
});

describe("react / react-dom", () => {
	test("createElement extracts key / ref and folds children", () => {
		const a = React.createElement("p", { key: "k", ref: null, id: "x" }, "a", "b");
		expect(a.key).toBe("k");
		expect(a.props).toEqual({ id: "x", children: ["a", "b"] });
		expect(React.isValidElement(a)).toBe(true);
	});
	test("host elements: attributes, style, handlers, refs; legacy render callback; unmount", () => {
		const { container } = setup();
		let clicked = 0;
		let ref: Any;
		const tree = React.createElement(
			"div",
			{ className: "box", style: { width: 10, opacity: 0.5 }, "data-a": "1", ref: (r: Any) => (ref = r) },
			React.createElement("button", { onClick: () => clicked++ }, "go"),
			[React.createElement("i", { key: 1 }, "x")],
			null,
		);
		let called = false;
		ReactDOM.render(tree, container, () => (called = true));
		expect(called).toBe(true);
		const box = container.querySelector(".box")!;
		expect(ref).toBe(box);
		expect(box.getAttribute("data-a")).toBe("1");
		expect(box.style.width).toBe("10px");
		fire(container.querySelector("button")!, "click");
		expect(clicked).toBe(1);
		// re-render replaces, unmount clears and nulls refs
		ReactDOM.render(React.createElement("span", null, "two"), container);
		expect(container.querySelector(".box")).toBeNull();
		expect(container.textContent).toBe("two");
		expect(ReactDOM.unmountComponentAtNode(container)).toBe(true);
		expect(container.childNodes.length).toBe(0);
		expect(ReactDOM.unmountComponentAtNode(container)).toBe(false);
	});
	test("function and class components; setState repaints in place", () => {
		const { container } = setup();
		class Counter extends React.Component {
			state = { n: 0 };
			render() {
				return React.createElement("b", null, String((this as Any).state.n));
			}
		}
		let inst: Any;
		const Wrap = (p: Any) => React.createElement("section", null, p.children);
		ReactDOM.createRoot(container).render(
			React.createElement(
				Wrap,
				null,
				React.createElement("em", null, "before"),
				React.createElement(Counter, { ref: (r: Any) => (inst = r) }),
				React.createElement("em", null, "after"),
			),
		);
		expect(container.textContent).toBe("before0after");
		inst.setState({ n: 5 });
		expect(container.textContent).toBe("before5after");
	});
});

describe("VirtualizedTable", () => {
	const data = ["alpha", "beta", "gamma", "delta"];
	const columns = [
		{ dataKey: "name", label: "Name" },
		{ dataKey: "on", label: "On", type: "checkbox", fixedWidth: true, width: 40 },
	];
	const base = (extra: Record<string, unknown> = {}) => ({
		columns,
		showHeader: true,
		multiSelect: true,
		getRowCount: () => data.length,
		getRowData: (i: number) => ({ name: data[i], on: i % 2 === 0 }),
		...extra,
	});

	test("renders header and all rows from getRowData columns; checkbox cell", () => {
		const { container } = setup();
		mountLikeToolkit(container, base());
		const header = container.querySelector(".virtualized-table-header")!;
		expect(header.textContent).toBe("NameOn");
		const rows = rowsOf(container);
		expect(rows.length).toBe(4);
		expect(rows[1].textContent).toBe("beta");
		expect(rows[0].textContent).toBe("alpha✓");
		expect(rows[0].querySelector(".checkbox")?.getAttribute("aria-checked")).toBe("true");
	});

	test("custom renderItem gets (index, selection, oldDiv, columns); default getRowString rows", () => {
		const { container } = setup();
		const calls: Any[] = [];
		mountLikeToolkit(container, {
			getRowCount: () => 2,
			renderItem(index: number, selection: Any, oldDiv: Any, cols: Any) {
				calls.push([index, selection.isSelected(index), !!oldDiv, cols.length]);
				const d = oldDiv ?? container.ownerDocument!.createElement("div");
				d.className = "row";
				d.textContent = `row ${index}`;
				return d;
			},
		});
		expect(calls).toEqual([
			[0, false, false, 0],
			[1, false, false, 0],
		]);
		expect(rowsOf(container).map((r) => r.textContent)).toEqual(["row 0", "row 1"]);
		const { container: c2 } = setup();
		mountLikeToolkit(c2, { getRowCount: () => 2, getRowString: (i: number) => `s${i}` });
		expect(c2.querySelectorAll(".row").map((r) => r.textContent)).toEqual(["s0", "s1"]);
	});

	test("click / shift-click / ctrl-click select; onSelectionChange; selection API", () => {
		const { container } = setup();
		let changes = 0;
		const tree = mountLikeToolkit(container, base({ onSelectionChange: () => changes++ }));
		const sel = tree().selection;
		fire(rowsOf(container)[1], "click");
		expect([...sel.selected]).toEqual([1]);
		expect(sel.focused).toBe(1);
		expect(rowsOf(container)[1].classList.contains("selected")).toBe(true);
		fire(rowsOf(container)[3], "click", { shiftKey: true });
		expect([...sel.selected].sort()).toEqual([1, 2, 3]);
		fire(rowsOf(container)[2], "click", { ctrlKey: true });
		expect([...sel.selected].sort()).toEqual([1, 3]);
		expect(rowsOf(container)[2].classList.contains("selected")).toBe(false);
		fire(rowsOf(container)[0], "click");
		expect([...sel.selected]).toEqual([0]);
		expect(rowsOf(container)[1].classList.contains("selected")).toBe(false);
		expect(changes).toBe(4);
		sel.clearSelection();
		expect(sel.selected.size).toBe(0);
		sel.select(2);
		expect(sel.isSelected(2)).toBe(true);
		sel.toggleSelect(0);
		expect(sel.count).toBe(2);
		sel.selectAll();
		expect(sel.count).toBe(4);
	});

	test("single-select ignores modifiers", () => {
		const { container } = setup();
		const tree = mountLikeToolkit(container, base({ multiSelect: false }));
		fire(rowsOf(container)[0], "click");
		fire(rowsOf(container)[2], "click", { shiftKey: true });
		expect([...tree().selection.selected]).toEqual([2]);
	});

	test("double click activates with the focused row; Enter activates; keys reach onKeyDown first", () => {
		const { container } = setup();
		const log: string[] = [];
		const tree = mountLikeToolkit(
			container,
			base({
				onActivate: () => log.push(`activate:${tree().selection.focused}`),
				onKeyDown: (e: Any) => {
					log.push(`key:${e.key}`);
					return e.key !== "Delete";
				},
			}),
		);
		fire(rowsOf(container)[2], "dblclick");
		expect(log).toEqual(["activate:2"]);
		const root = container.querySelector(".virtualized-table")!;
		fire(root, "keydown", { key: "Enter" });
		expect(log.at(-1)).toBe("activate:2");
		fire(root, "keydown", { key: "ArrowDown" });
		expect([...tree().selection.selected]).toEqual([3]);
		fire(root, "keydown", { key: "ArrowDown" }); // clamped at the end
		expect([...tree().selection.selected]).toEqual([3]);
		fire(root, "keydown", { key: "ArrowUp", shiftKey: true });
		expect([...tree().selection.selected].sort()).toEqual([2, 3]);
		fire(root, "keydown", { key: "Home" });
		expect([...tree().selection.selected]).toEqual([0]);
		const n = log.length;
		fire(root, "keydown", { key: "Delete" }); // onKeyDown returned false: nothing else happens
		expect(log.length).toBe(n + 1);
		fire(root, "keydown", { key: "a", ctrlKey: true });
		expect(tree().selection.count).toBe(4);
	});

	test("invalidate follows getRowCount, prunes selection, repaints; invalidateRow repaints one row", () => {
		const { container } = setup();
		const rows = [...data];
		const tree = mountLikeToolkit(container, {
			columns,
			getRowCount: () => rows.length,
			getRowData: (i: number) => ({ name: rows[i] }),
		});
		tree().selection.selectAll();
		const first = rowsOf(container)[0];
		rows.splice(2, 2);
		tree().invalidate();
		expect(rowsOf(container).length).toBe(2);
		expect([...tree().selection.selected].sort()).toEqual([0, 1]);
		expect(rowsOf(container)[0]).toBe(first); // row elements are reused
		rows[0] = "changed";
		tree().invalidateRow(0);
		expect(rowsOf(container)[0].textContent).toBe("changed");
		rows.push("x", "y", "z");
		tree().rerender();
		expect(rowsOf(container).map((r) => r.textContent)).toEqual(["changed", "beta", "x", "y", "z"]);
		expect(tree().getRowElement(4)).toBe(rowsOf(container)[4]);
		expect(() => tree().scrollToRow(4)).not.toThrow();
	});

	test("forceUpdate rebuilds the header; header click reports onColumnSort", () => {
		const { container } = setup();
		const sorts: Any[] = [];
		const cols: Any[] = columns.map((c) => ({ ...c }));
		const tree = mountLikeToolkit(container, base({ columns: cols, onColumnSort: (i: number, d: number) => sorts.push([i, d]) }));
		const cells = () => container.querySelectorAll(".virtualized-table-header .cell");
		fire(cells()[1], "click");
		cols[1].sortDirection = 1;
		tree().forceUpdate();
		expect(cells()[1].textContent).toContain("▲");
		fire(cells()[1], "click");
		expect(sorts).toEqual([
			[1, 1],
			[1, -1],
		]);
	});

	test("unmount removes the table and tears down; re-render into the same container works", () => {
		const { container } = setup();
		mountLikeToolkit(container, base());
		expect(container.querySelector(".virtualized-table")).not.toBeNull();
		ReactDOM.unmountComponentAtNode(container);
		expect(container.childNodes.length).toBe(0);
		mountLikeToolkit(container, base());
		expect(rowsOf(container).length).toBe(4);
	});
});

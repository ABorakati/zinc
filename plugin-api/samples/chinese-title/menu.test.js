import { test, mock, expect } from "bun:test";

test("preview, cancel, edit and commit through the SDK dialog callbacks", async () => {
	const item = { key: "TEST0001", title: "Rainfall and soil", itemType: "journalArticle", dateModified: "2026-01-01T10:00:00Z", extra: "Original" };
	const calls = { menus: [], dialogs: [], requests: [], writes: [], toasts: [] };
	let response = { done: true, response: "降雨与土壤" };
	const stub = (name, api) => mock.module("zinc:plugin/" + name + "@0.1.0", () => ({ default: api }));
	stub("extend", { registerMenu: menu => calls.menus.push(menu) });
	stub("library", { getItems: () => [JSON.stringify(item)], apply: changes => calls.writes.push(changes) });
	stub("net", { send(req) {
		calls.requests.push(req);
		return { status: 200, body: new TextEncoder().encode(JSON.stringify(response)) };
	} });
	stub("ui", { openDialog: spec => calls.dialogs.push(spec), showToast: msg => calls.toasts.push(msg) });
	try {
		const { lifecycle, extendHandlers, uiEvents } = await import("./src/main.js");
		lifecycle.startup();
		const menu = calls.menus[0];
		const click = (editable = true) => extendHandlers.onMenuCommand(menu.menuId, menu.entries[0].id, undefined, { items: [item.key], editable });
		const close = button => {
			const send = payload => uiEvents.onEvent(calls.dialogs.length, { kind: "close", handler: button, payload });
			send({ tag: "button", val: button });
			send({ tag: "form", val: [{ name: "zh", value: { tag: "text", val: "降水与土壤" } }] });
		};
		click(false);
		expect(calls.requests.length).toBe(0);
		click();
		expect(calls.dialogs[0].content).toContain("降雨与土壤");
		expect(calls.requests[0].url).toBe("http://127.0.0.1:11434/api/generate");
		const body = JSON.parse(new TextDecoder().decode(calls.requests[0].body));
		expect(body.prompt).toBe(item.title);
		expect(JSON.stringify(body)).not.toContain("Original");
		expect(calls.writes.length).toBe(0);
		close("cancel");
		expect(calls.writes.length).toBe(0);
		click();
		close("save");
		expect(calls.writes.length).toBe(1);
		expect(JSON.parse(calls.writes[0][0].val.patch)).toEqual({ extra: "中文题名：降水与土壤\nOriginal" });
		click();
		item.extra = "Edited while dialog was open";
		close("save");
		expect(calls.writes.length).toBe(1);
		for (response of [{ done: false, response: "雨" }, { done: true, done_reason: "length", response: "雨" }, { done: true, response: "SKIP" }, null]) {
			click();
		}
		expect(calls.dialogs.length).toBe(3);
		expect(calls.writes.length).toBe(1);
	} finally {
		mock.restore();
	}
});

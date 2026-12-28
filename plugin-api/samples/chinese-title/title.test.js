import { test, expect } from "bun:test";
import { candidate, translated, changeFor } from "./src/title.js";

const paper = { key: "TEST0001", title: "Rainfall &amp; <i>soil</i>", itemType: "journalArticle", dateModified: "2026-01-01T10:00:00Z", extra: "Citation Key: rain\nOriginal line" };

test("restrict to likely English titles without existing translations", () => {
	expect(candidate(paper)).toBe("Rainfall & soil");
	expect(candidate({ ...paper, title: "Values < 5 and > 3" })).toBe("Values < 5 and > 3");
	for (const patch of [{ language: "de" }, { title: "降雨 Rainfall" }, { title: "123" }, { itemType: "attachment" },
		{ extra: "Other\n中文题名：降雨" }, { extra: "Translated Title: Rain" }, { title: "x".repeat(601) }]) {
		expect(candidate({ ...paper, ...patch })).toBeUndefined();
	}
});

test("only Extra changes and stale edits and repeats fail closed", () => {
	const change = changeFor(paper, paper, " 降雨与土壤 ");
	expect(JSON.parse(change.patch)).toEqual({ extra: "中文题名：降雨与土壤\n" + paper.extra });
	expect(change.expectedModified).toBe(paper.dateModified);
	for (const patch of [JSON.parse(change.patch), { key: "TEST0002" }, { title: "Another" }, { dateModified: "new" }, { extra: "" }]) {
		expect(changeFor(paper, { ...paper, ...patch }, "降雨")).toBeUndefined();
	}
	for (const value of ["", null, undefined, {}, "SKIP", "降雨\nDOI: other", "中文题名：降雨", "雨".repeat(401)]) {
		expect(translated(value)).toBeUndefined();
	}
});

test("5000 generated inputs cannot inject another metadata line or replace existing fields", () => {
	let seed = 1342;
	const alphabet = ["雨", "a", "\n", "\r", "\t", " ", "\u0085", "\u2028", "\u2029", "：", "🌦", ":", "DOI", "<"];
	const next = () => (seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0);
	let accepted = 0;
	for (let i = 0; i < 5000; ++i) {
		const value = "雨" + Array.from({ length: (next() >>> 16) % 16 }, () => alphabet[(next() >>> 16) % alphabet.length]).join("");
		const result = changeFor(paper, paper, value);
		if (!result) continue;
		accepted++;
		const data = JSON.parse(result.patch);
		expect(Object.keys(data)).toEqual(["extra"]);
		expect(data.extra.split("\n").slice(1).join("\n")).toBe(paper.extra);
		expect(data.extra.split("\n")[0]).not.toMatch(/[\r\u0085\u2028\u2029]/);
	}
	expect(accepted).toBeGreaterThan(0);
	expect(accepted).toBeLessThan(5000);
});

test("rejects bidi direction marks and zero-width characters", () => {
	for (const ch of ["\u200b", "\u200c", "\u200d", "\u200e", "\u200f", "\u202a", "\u202b", "\u202c", "\u202d", "\u202e", "\u2060", "\u2066", "\u2067", "\u2068", "\u2069", "\ufeff"]) {
		expect(translated("降雨" + ch + "土壤")).toBeUndefined();
	}
});

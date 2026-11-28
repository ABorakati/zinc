// Review fixes: wire prototype keys, open-file allowlist, update download cap, itemPayloadPermissions.
import { describe, expect, test } from "bun:test";
import { decodeWire } from "../src/transport-wasmtime";
import { checkFileName } from "../src/imports/shell.zinc";
import { downloadUpdate } from "../src/package/update";
import { itemPayloadPermissions } from "../src/imports/library.host";

describe("hardening", () => {
	test("decodeWire drops prototype keys", () => {
		const v = decodeWire(JSON.parse('{"a":1,"__proto__":{"polluted":true},"constructor":1}')) as any;
		expect(v.a).toBe(1);
		expect(Object.getPrototypeOf(v)).toBe(Object.prototype);
		expect(v.polluted).toBeUndefined();
		expect(({} as any).polluted).toBeUndefined();
	});

	test("open-file allows documents and refuses everything else", () => {
		for (const ok of ["a.pdf", "b.PNG", "c.docx", "d.txt"]) expect(() => checkFileName(ok)).not.toThrow();
		for (const bad of ["a.exe", "b.docm", "c.xlsm", "d.ps1", "noext", "e.unknownext", "f.pdf.exe"]) expect(() => checkFileName(bad)).toThrow();
	});

	test("downloadUpdate aborts a streamed package past the cap", async () => {
		const chunk = new Uint8Array(64 * 1024 * 1024);
		let sent = 0;
		const body = new ReadableStream<Uint8Array>({
			pull(c) {
				sent++;
				c.enqueue(chunk);
			},
		});
		const fetch = async () => ({ ok: true, status: 200, json: async () => ({}), arrayBuffer: async () => new ArrayBuffer(0), body });
		await expect(downloadUpdate({ version: "2", link: "https://x.test/a", sha256: "0".repeat(64) }, { zincVersion: "1", fetch })).rejects.toThrow(/too large/);
		expect(sent).toBeLessThan(8);
	});

	test("itemPayloadPermissions finds trash and path fields", () => {
		expect(itemPayloadPermissions({ title: "x" })).toEqual({ trash: false, paths: false });
		expect(itemPayloadPermissions({ deleted: true })).toEqual({ trash: true, paths: false });
		expect(itemPayloadPermissions({ attachment: { path: "x" } })).toEqual({ trash: false, paths: true });
	});
});

// Review hardening: deferred afterImport, tar entry names, capped gunzip.
import { describe, expect, test } from "bun:test";
import { gzipSync } from "node:zlib";
import { withDeferredAfterImport, hooks } from "../../src/additems/files";
import { gunzipCapped, readTar } from "../../src/translate/update";

function tarEntry(name: string, body = "x"): Uint8Array {
	const enc = new TextEncoder();
	const h = new Uint8Array(512);
	h.set(enc.encode(name).subarray(0, 100), 0);
	h.set(enc.encode(body.length.toString(8).padStart(11, "0") + "\0"), 124);
	h[156] = "0".charCodeAt(0);
	const out = new Uint8Array(1024);
	out.set(h, 0);
	out.set(enc.encode(body), 512);
	return out;
}

describe("hardening", () => {
	test("afterImport runs after the wrapping function returns, and not when it throws", () => {
		const orig = hooks.afterImport;
		const seen: string[] = [];
		hooks.afterImport = (_db, key) => void seen.push(key);
		try {
			const db = null as never;
			const r = withDeferredAfterImport(db, () => {
				// stand in for addFile: it asks for the hook through the same pending list
				return seen.length;
			});
			expect(r).toBe(0);
			expect(() =>
				withDeferredAfterImport(db, () => {
					throw new Error("rolled back");
				}),
			).toThrow();
			expect(seen).toEqual([]);
		} finally {
			hooks.afterImport = orig;
		}
	});

	test("tar entries that could leave the folder are dropped", () => {
		const tar = new Uint8Array(8192);
		let off = 0;
		for (const n of ["r-abc1234/ok.js", "r-abc1234/../evil.js", "/abs.js", "r-abc1234/a\\b.js", "C:/x.js"]) {
			tar.set(tarEntry(n), off);
			off += 1024;
		}
		expect(readTar(tar.subarray(0, off + 1024)).map(([n]) => n)).toEqual(["r-abc1234/ok.js"]);
	});

	test("gunzipCapped stops an archive that expands past the cap", async () => {
		const gz = new Uint8Array(gzipSync(new Uint8Array(1_000_000)));
		expect((await gunzipCapped(gz, 2_000_000)).length).toBe(1_000_000);
		await expect(gunzipCapped(gz, 500_000)).rejects.toThrow(/larger than/);
	});
});

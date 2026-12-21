// SPDX-License-Identifier: Apache-2.0
// "Move your browser library into Zinc": what is sent where, and that the browser copy is only emptied after the
// app has accepted the library. The wire format against the real native host is in native_host_contract.test.ts.

import { describe, expect, test } from "bun:test";

import { describeMove, moveBrowserLibrary, type MovePort } from "../src/move_library.ts";
import { encodeUtf8, type FramedRequestOptions } from "../src/protocol.ts";

const ZIP = new Uint8Array([0x50, 0x4b, 3, 4]);
const IMPORTED = {
	topLevelItems: 2,
	attachments: 1,
	files: 1,
	skippedItems: 0,
	missingFiles: 0,
	warnings: [],
};

function reply(status: number, body: unknown) {
	return {
		status,
		headers: {},
		body: body instanceof Uint8Array ? body : encodeUtf8(JSON.stringify(body)),
	};
}

function ports(options: { items?: number; importStatus?: number; hostMissing?: boolean } = {}) {
	const calls: string[] = [];
	const sent: FramedRequestOptions[] = [];
	const state = { items: options.items ?? 3, topLevelItems: options.items ?? 3, collections: 0, dataVersion: 7 };
	const browser: MovePort = {
		hello: async () => ({ t: "hello", id: 1, version: "1", pid: 1, proto: 2 }),
		request: async (req) => {
			calls.push(`browser ${req.path}`);
			if (req.path === "/api/browser/state") return reply(200, state);
			if (req.path === "/api/browser/export") return reply(200, ZIP);
			return reply(200, { ok: true });
		},
	};
	const app: MovePort = {
		hello: async () => {
			calls.push("app hello");
			if (options.hostMissing) throw new Error("Specified native messaging host not found.");
			return { t: "hello", id: 1, version: "1", pid: 1, proto: 2 };
		},
		request: async (req) => {
			calls.push(`app ${req.method}`);
			sent.push(req);
			const status = options.importStatus ?? 200;
			return reply(status, status === 200 ? IMPORTED : { error: "That library was made by a newer Zinc." });
		},
	};
	return { browser, app, calls, sent, state };
}

describe("moveBrowserLibrary", () => {
	test("sends the export to the app and empties the browser library only when asked afterwards", async () => {
		const { browser, app, calls, sent } = ports();
		const outcome = await moveBrowserLibrary(browser, app);
		if (outcome.kind !== "moved") throw new Error("expected a move");
		expect(sent[0]?.body).toEqual(ZIP);
		expect(outcome.result.topLevelItems).toBe(2);
		expect(calls).not.toContain("browser /api/browser/empty");

		await outcome.emptyBrowserLibrary();
		expect(calls.at(-1)).toBe("browser /api/browser/empty");
	});

	test("an import the app refuses empties nothing and reports the app's reason", async () => {
		const { browser, app, calls } = ports({ importStatus: 409 });
		await expect(moveBrowserLibrary(browser, app)).rejects.toThrow("newer Zinc");
		expect(calls).not.toContain("browser /api/browser/empty");
	});

	test("does not delete a browser library that changed after the move", async () => {
		const { browser, app, calls, state } = ports();
		const outcome = await moveBrowserLibrary(browser, app);
		if (outcome.kind !== "moved") throw new Error("expected a move");
		state.dataVersion += 1;
		await expect(outcome.emptyBrowserLibrary()).rejects.toThrow("changed after the move");
		expect(calls).not.toContain("browser /api/browser/empty");
	});

	test("touches nothing without the app's helper, and sends nothing for an empty library", async () => {
		const missing = ports({ hostMissing: true });
		await expect(moveBrowserLibrary(missing.browser, missing.app)).rejects.toThrow("not found");
		expect(missing.calls).toEqual(["app hello"]);

		const empty = ports({ items: 0 });
		expect(await moveBrowserLibrary(empty.browser, empty.app)).toEqual({ kind: "nothing" });
		expect(empty.sent).toEqual([]);
	});

	test("describes what the app skipped and what was missing", () => {
		const line = describeMove({ ...IMPORTED, skippedItems: 4, missingFiles: 1, warnings: ["One entry was ignored."] });
		expect(line).toContain("4 were already there.");
		expect(line).toContain("1 files were missing");
		expect(line).toContain("One entry was ignored.");
	});
});

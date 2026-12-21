// A ribbon command reaches the sidebar of one Word window only, and a sidebar acts on its own window's document. Real
// PaneControl objects (never shown, so not loaded and not visible) and a stand-in Word in the C# harness; no Word is
// started. Skipped when the harness is not built (pwsh word/build.ps1 -Harness, or ZN_WORD_DIST).
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HARNESS_EXE, HarnessHost } from "./harness-host";

const d = existsSync(HARNESS_EXE) ? describe : describe.skip;

d("ribbon command routing without Word", () => {
	let h: HarnessHost;
	const send = (panes: number[], target: number) => h.call<{ count: number; got: number[] }>("h.paneRoute", { panes, target });

	beforeAll(async () => {
		const tmp = mkdtempSync(join(tmpdir(), "zn-word-route-"));
		h = await HarnessHost.start({ db: join(tmp, "none.sqlite"), settings: join(tmp, "settings.json"), cache: join(tmp, "cache") });
		// The first PaneControl loads the WebView2 and WinForms assemblies: on a cold start that takes longer than a test's
		// 5 s limit, and the harness connection closed right after that timeout, failing every later test with it. Make one
		// here, where the limit is long, so each test only times the routing itself.
		await send([0], 0);
	}, 90_000);

	afterAll(async () => {
		await h?.stop();
	}, 30_000);

	test("the sidebar of the active window gets the command, the others do not", async () => {
		const r = await send([1001, 2002, 3003], 2002);
		expect(r.got).toEqual([1]);
		expect(r.count).toBe(1);
	});

	test("a sidebar that is hidden or still loading is still the one that gets it", async () => {
		// none of these panes was ever shown or loaded
		const r = await send([1001, 2002], 1001);
		expect(r.got).toEqual([0]);
	});

	test("a window with no sidebar gets nothing, and no other window's sidebar does either", async () => {
		const r = await send([1001, 2002], 9999);
		expect(r.got).toEqual([]);
	});

	test("a sidebar whose window is not known is included, since it cannot be told from the right one", async () => {
		const r = await send([0, 2002, 3003], 2002);
		expect(r.got).toEqual([0, 1]);
	});

	test("a sidebar acts on the document of its own window, not the one in front", async () => {
		const windows = [
			[1001, "A.docx"],
			[2002, "B.docx"],
		];
		const doc = async (window: number) => (await h.call<{ name: string }>("h.paneDoc", { windows, active: 1, window })).name;
		expect(await doc(1001)).toBe("A.docx");
		expect(await doc(2002)).toBe("B.docx");
		expect(await doc(0)).toBe("B.docx"); // a window not known: the active document
		await expect(doc(3003)).rejects.toThrow(/was closed/);
	});
});

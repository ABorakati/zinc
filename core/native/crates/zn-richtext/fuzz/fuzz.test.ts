// A quick pass of the differential fuzzer: 25 seeds against the pm_bridge example and Zotero's note-editor oracle.
// Skipped unless ZN_RICHTEXT_BRIDGE names a built `pm_bridge` (cargo build --release --features fuzz --example pm_bridge, from
// core/native with CARGO_TARGET_DIR set) and the oracle exists (bun fuzz/build-oracle.ts).
import { expect, test } from "bun:test";
import { existsSync } from "node:fs";
import { runFuzz, summary } from "./fuzz-notes";
import { DEFAULT_ORACLE } from "./oracle";

const bridge = process.env.ZN_RICHTEXT_BRIDGE;
const ready = !!bridge && existsSync(bridge) && existsSync(DEFAULT_ORACLE);

test.skipIf(!ready)(
	"25 random notes agree with Zotero's note editor, byte for byte",
	async () => {
		const r = await runFuzz({ bridge: bridge!, seeds: 25, shrinkMax: 0, fixtures: true });
		const failing = Object.entries(r.failuresByCheck).filter(([, n]) => n > 0);
		if (failing.length) console.log(summary(r), r.failures.slice(0, 5));
		expect(failing).toEqual([]);
	},
	120_000,
);

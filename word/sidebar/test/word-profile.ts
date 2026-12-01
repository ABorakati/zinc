// Where does a style change spend its time in Word? Opens a saved document in an invisible Word, switches its style
// and back, and adds up the time of each request the sidebar makes to the add-in (doc.setMany, doc.fields, ...).
//   ZN_CITE_API=http://127.0.0.1:<port> bun test/word-profile.ts <dir with lib.sqlite, settings.json, cache> <doc.docx> <style> <other style>
import { join } from "node:path";
import { App } from "../src/app";
import { HarnessHost } from "./harness-host";

const [dir, doc, style, other] = process.argv.slice(2);
if (!dir || !doc || !style || !other) throw new Error("usage: word-profile.ts <dir> <doc.docx> <style> <other style>");
const h = await HarnessHost.start({ db: join(dir, "lib.sqlite"), settings: join(dir, "settings.json"), cache: join(dir, "cache") });
try {
	await h.call("h.start");
	const app = new App(h);
	await app.init();
	app.engine = "citeproc-rs";
	const per = new Map<string, { ms: number; n: number }>();
	const call = h.call.bind(h);
	(h as { call: typeof call }).call = async (method: string, params?: Record<string, unknown>) => {
		const t = performance.now();
		try {
			return await call(method, params);
		} finally {
			const e = per.get(method) ?? { ms: 0, n: 0 };
			e.ms += performance.now() - t;
			e.n++;
			per.set(method, e);
		}
	};
	await call("h.open", { path: doc });
	await app.refreshAll();
	per.clear();
	const t = performance.now();
	await app.setStyle(other, "en-US");
	const t1 = performance.now();
	await app.setStyle(style, "en-US");
	const t2 = performance.now();
	console.log(`to ${other}: ${Math.round(t1 - t)} ms, back to ${style}: ${Math.round(t2 - t1)} ms`);
	for (const [m, e] of [...per].sort((a, b) => b[1].ms - a[1].ms)) console.log(`${m}\t${Math.round(e.ms)} ms\t${e.n} calls`);
	await call("h.close");
} finally {
	await h.stop();
}

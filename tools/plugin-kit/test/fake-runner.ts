// A stand-in for the `plugin_run` example of zn-wasm-runtime that speaks the same stdin/stdout protocol (one JSON object per line;
// the commands and replies are listed at the top of gpui-rs/crates/zn-wasm-runtime/examples/plugin_run.rs). It lets kit.test.ts check
// the TypeScript client (src/runner.ts) without building the Rust runtime. It is not a plugin host: the answers are canned.
import { createInterface } from "node:readline";

const out = (m: unknown) => process.stdout.write(JSON.stringify(m) + "\n");
const rl = createInterface({ input: process.stdin });
const lines = rl[Symbol.asyncIterator]();
let nextStub = 1;

/** The next line that answers stub `id`; other lines are ignored (as plugin_run does). */
async function stubAnswer(id: number): Promise<{ ok?: unknown; err?: unknown; trap?: string }> {
	for (; ;) {
		const next = await lines.next();
		if (next.done) return { trap: "the test harness closed the pipe" };
		const m = JSON.parse(next.value);
		if (m.t === "stub-reply" && m.id === id) return m;
	}
}

for (; ;) {
	const next = await lines.next();
	if (next.done) break;
	const line: string = next.value;
	if (!line.trim()) continue;
	const msg = JSON.parse(line);
	const id = msg.id;
	const reply = (ok: unknown) => out({ t: "reply", id, ok });
	switch (msg.cmd) {
		case "open": {
			if (String(msg.source).endsWith("missing")) {
				out({ t: "reply", id, error: "manifest.json not found in plugin package" });
				break;
			}
			const trace: unknown[] = [{ plugin: "fake@test", iface: "log", fn: "write", args: ["info", "starting"], ok: null }];
			for (const stub of msg.stubs as string[]) {
				const [iface, fn] = stub.split(".");
				const sid = nextStub++;
				out({ t: "stub", id: sid, plugin: "fake@test", iface, fn, args: [{ menuId: "m" }] });
				const a = await stubAnswer(sid);
				trace.push({ plugin: "fake@test", iface, fn, args: [{ menuId: "m" }], ...(a.err !== undefined ? { err: a.err } : a.trap !== undefined ? { err: a.trap } : { ok: a.ok }) });
			}
			reply({
				id: "fake@test",
				summary: { id: "fake@test", enabled: true },
				grants: { capabilities: ["library.read"], netHosts: [] },
				failure: String(msg.source).endsWith("broken") ? "startup trapped" : null,
				trace,
				contributions: [{ pluginId: "fake@test", kind: "menu", id: "m" }],
			});
			break;
		}
		case "call": {
			const trace = [{ plugin: "fake@test", iface: "extend", fn: "register-menu", args: msg.args, ok: null }];
			if (msg.iface === "fails") {
				reply({ result: { ok: false, error: { kind: "wit", payload: { tag: "invalid-argument", val: "bad column" } } }, trace });
			} else if (msg.iface === "traps") {
				reply({ result: { ok: false, error: { kind: "trap", message: "unreachable" } }, trace });
			} else if (msg.iface === "ui") {
				reply({ result: { ok: true, value: { content: { tag: "json", val: "{}" } } }, trace, ui: { error: "unknown node kind" } });
			} else if (msg.iface === "ui-good" || msg.iface === "ui-props") {
				// the runtime accepts both (`ui.ok`); only the schema check in the client sees the unknown prop
				const root = msg.iface === "ui-good" ? { type: "text", text: "hi" } : { type: "text", text: "hi", bogusProp: 1 };
				reply({ result: { ok: true, value: { content: { tag: "json", val: JSON.stringify({ root }) } } }, trace, ui: { ok: true } });
			} else {
				reply({ result: { ok: true, value: { echoed: msg.args, fn: msg.fn } }, trace, ui: { ok: true } });
			}
			break;
		}
		case "import":
			if (msg.fn === "denied") reply({ err: { tag: "permission-denied", val: "library.read" }, trace: [] });
			else reply({ ok: { elevate: msg.elevate, args: msg.args }, trace: [{ plugin: "fake@test", iface: msg.iface, fn: msg.fn, args: msg.args, ok: 1 }] });
			break;
		case "contributions":
			reply([{ pluginId: "fake@test", kind: "menu", id: "m" }]);
			break;
		case "shutdown":
			process.stdout.write(JSON.stringify({ t: "reply", id, ok: null }) + "\n", () => process.exit(0));
			break;
		default:
			out({ t: "reply", id, error: `unknown command \`${msg.cmd}\`` });
	}
}

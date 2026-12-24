// The offscreen document of the browser library (offscreen.html, created by the extension's service worker on {zincEnsureDb: true},
// see CONTRACT.md). It owns the one database worker and is the extension's only door to it: the library tab and the connector
// connect a port named "zinc-db" (chrome.runtime.connect) and speak the native host's frames over it. This page forwards each frame
// to the worker (db-worker.js) and each reply back to the port it belongs to, and sends `changed` notices to every port.
//
// It does not assume it is a top-level offscreen document: Chrome allows one per extension, so the connector's own offscreen page
// may load this one as a hidden iframe. Both work the same.
//
// The service worker answers {zincEnsureDb: true} only after this page has answered {zincDbPing: true} (CONTRACT.md): Chrome reports
// the document as existing before the page has run any script, and a connect in that gap fails with "Receiving end does not exist".

const ports = new Map();
let nextPort = 1;
let state = { t: "starting" };
let lastChanged = null;

const worker = new Worker(new URL("db-worker.js", location.href), { type: "module" });
worker.onmessage = (e) => {
	const d = e.data;
	if (d.p !== undefined) {
		ports.get(d.p)?.postMessage(d.m);
		return;
	}
	if (d.t === "ready") state = { t: "ready" };
	else if (d.t === "failed") state = { t: "failed", error: String(d.error) };
	else if (d.t === "changed") {
		lastChanged = d;
		for (const p of ports.values()) p.postMessage(d);
	}
};
worker.onerror = (e) => {
	state = { t: "failed", error: e.message || "the database worker stopped" };
};

chrome.runtime.onConnect.addListener((port) => {
	if (port.name !== "zinc-db") return;
	const id = nextPort++;
	ports.set(id, port);
	port.onMessage.addListener((m) => worker.postMessage({ p: id, m }));
	port.onDisconnect.addListener(() => {
		ports.delete(id);
		worker.postMessage({ p: id, gone: true });
	});
});

// Keep this after the onConnect listener: a ping reply tells the service worker that connecting a "zinc-db" port works now.
chrome.runtime.onMessage.addListener((msg, _sender, reply) => {
	if (msg?.zincDbPing === true) reply({ ok: true });
});

// for automated checks (the offscreen document's own page)
globalThis.znOffscreen = {
	ports,
	get state() {
		return state;
	},
	get lastChanged() {
		return lastChanged;
	},
};

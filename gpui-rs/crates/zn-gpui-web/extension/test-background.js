// Reference implementation of the service-worker half of the browser library contract (CONTRACT.md in this folder). The Zinc
// Connector's own background does this for the real extension; this file is what a test extension (one that only loads the library
// page) needs. It does two things:
// - {zincEnsureDb: true}: create the offscreen document when something asks for the database, and answer ok once offscreen.js
//   listens for ports (it answers {zincDbPing: true} then). The library tab (library.html?mode=browser, extension-bridge.js)
//   asks, or the connector's own code.
// - {zincStorage: {op, name, value}}: an offscreen document has only chrome.runtime, so a database worker reads the zotero.org key
//   through here. Only the two names sync uses, only from this extension's library offscreen page, and only the API key is
//   writable. (Nothing in this build sends it yet: browser zotero.org sync is not ported, see CONTRACT.md "Not ported".)
// The offscreen page is library/offscreen.html, or, when a test sets self.ZINC_TEST_OFFSCREEN before this script, a connector-style
// page that holds library/offscreen.html in a hidden iframe.
const OFFSCREEN = self.ZINC_TEST_OFFSCREEN ?? "library/offscreen.html";
let creating = null;
async function ensureOffscreen() {
	if (!(await chrome.offscreen.hasDocument?.())) {
		creating ??= chrome.offscreen
			.createDocument({ url: OFFSCREEN, reasons: ["WORKERS"], justification: "Zinc library database" })
			.catch((e) => {
				if (!/single offscreen|already exists/i.test(String(e?.message ?? e))) throw e;
			})
			.finally(() => {
				creating = null;
			});
		await creating;
	}
	await waitForListener();
}

// hasDocument() is true as soon as Chrome starts creating the document, before its page has run any script, and a connect
// then fails with "Receiving end does not exist". The page answers the ping only once its onConnect listener is registered.
async function waitForListener() {
	for (let i = 0; i < 400; i++) {
		try {
			if ((await chrome.runtime.sendMessage({ zincDbPing: true }))?.ok === true) return;
		} catch {
			// the page has not started yet
		}
		await new Promise((resolve) => setTimeout(resolve, 25));
	}
	throw new Error("the offscreen page did not start");
}

const NAMES = ["zincZoteroApiKey", "zincTestZoteroApiBase"];
const WRITABLE = ["zincZoteroApiKey"];

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
	if (msg && msg.zincEnsureDb === true) {
		ensureOffscreen().then(
			() => sendResponse({ ok: true }),
			(e) => sendResponse({ ok: false, error: String(e?.message ?? e) }),
		);
		return true;
	}
	if (msg && msg.zincStorage) {
		const { op, name, value } = msg.zincStorage;
		const fromOffscreen =
			sender.id === chrome.runtime.id && /^chrome-extension:\/\/[a-p]{32}\/library\/offscreen\.html(\?|#|$)/.test(sender.url || "");
		if (!fromOffscreen || !NAMES.includes(name) || (op !== "get" && !WRITABLE.includes(name))) {
			sendResponse({ ok: false, error: "refused" });
			return false;
		}
		const done =
			op === "get"
				? chrome.storage.local.get(name).then((o) => ({ ok: true, value: o[name] }))
				: op === "set"
					? chrome.storage.local.set({ [name]: value }).then(() => ({ ok: true }))
					: chrome.storage.local.remove(name).then(() => ({ ok: true }));
		done.then(sendResponse, (e) => sendResponse({ ok: false, error: String(e?.message ?? e) }));
		return true;
	}
	return false;
});

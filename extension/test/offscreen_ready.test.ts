// SPDX-License-Identifier: Apache-2.0
//
// Ordering contract of `{ zincEnsureDb: true }` (CONTRACT.md): the service worker answers ok only once the offscreen page
// listens for "zinc-db" ports. Chromium's `hasDocument()` is already true when `createDocument()` starts, about 20 ms before
// the page runs any script, and a `runtime.connect` in that gap fails with "Receiving end does not exist".
//
// The page here is the real `gpui-rs/crates/zn-gpui-web/extension/offscreen.js`. The test decides when its script runs.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import vm from "node:vm";
import { afterEach, beforeEach, describe, expect, test } from "bun:test";

import { ensureOffscreenDocument } from "../src/background.ts";
import type { ChromeApi } from "../src/types.ts";

const OFFSCREEN_JS = resolve(
	import.meta.dir,
	"../../gpui-rs/crates/zn-gpui-web/extension/offscreen.js",
);
const NO_RECEIVER = "Could not establish connection. Receiving end does not exist.";

interface Deferred {
	promise: Promise<void>;
	resolve: () => void;
}

function deferred(): Deferred {
	let resolveFn!: () => void;
	const promise = new Promise<void>((done) => {
		resolveFn = done;
	});
	return { promise, resolve: resolveFn };
}

type MessageListener = (
	message: unknown,
	sender: unknown,
	reply: (response: unknown) => void,
) => void;

class FakeWorker {
	onmessage: unknown = null;
	onerror: unknown = null;
	postMessage(): void {}
}

/** One offscreen document as Chromium makes it: known to `hasDocument()` once created, its script running later. */
class SimulatedOffscreenDocument {
	exists = false;
	pageRan = false;
	createCalls = 0;
	/** Another extension page (popup, options) is open and listens for messages, but does not answer the ping. */
	otherPageOpen = false;
	readonly connectListeners: unknown[] = [];
	/** `createDocument()` was called: `hasDocument()` is true from here on. */
	readonly created = deferred();
	/** A ping reached no page that answers it. */
	readonly pingUnanswered = deferred();
	private readonly loaded = deferred();
	private readonly messageListeners: MessageListener[] = [];

	/** The document finishes loading and `createDocument()` resolves, with or without its script having run. */
	finishLoading(): void {
		this.loaded.resolve();
	}

	waitForLoad(): Promise<void> {
		return this.loaded.promise;
	}

	/** Run offscreen.js against this document's `chrome.runtime`, then finish loading. */
	startPage(): void {
		this.pageRan = true;
		const runtime = {
			onConnect: { addListener: (cb: unknown) => this.connectListeners.push(cb) },
			onMessage: { addListener: (cb: MessageListener) => this.messageListeners.push(cb) },
		};
		vm.runInNewContext(readFileSync(OFFSCREEN_JS, "utf8"), {
			chrome: { runtime },
			Worker: FakeWorker,
			URL,
			location: { href: "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/library/offscreen.html" },
		});
		this.finishLoading();
	}

	/** `runtime.sendMessage` from the service worker. */
	deliver(message: unknown): Promise<unknown> {
		if (!this.pageRan) {
			this.pingUnanswered.resolve();
			return this.otherPageOpen ? Promise.resolve(undefined) : Promise.reject(new Error(NO_RECEIVER));
		}
		return new Promise((answer) => {
			for (const listener of this.messageListeners) listener(message, {}, answer);
			queueMicrotask(() => answer(undefined));
		});
	}
}

let doc: SimulatedOffscreenDocument;
const originalChrome = globalThis.chrome;

function installServiceWorkerChrome(): void {
	// Only the members that `ensureOffscreenDocument` reads are provided.
	globalThis.chrome = {
		runtime: {
			id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
			sendMessage: (message: unknown) => doc.deliver(message),
		},
		offscreen: {
			hasDocument: async () => doc.exists,
			createDocument: async () => {
				doc.createCalls++;
				doc.exists = true;
				doc.created.resolve();
				await doc.waitForLoad();
			},
		},
	} as unknown as ChromeApi;
}

beforeEach(() => {
	doc = new SimulatedOffscreenDocument();
	installServiceWorkerChrome();
});

afterEach(() => {
	globalThis.chrome = originalChrome;
});

describe("{ zincEnsureDb } waits until the offscreen page listens", () => {
	test("a second caller that arrives while the first is creating the document is not answered early", async () => {
		const connectListenersWhenAnswered: number[] = [];
		const answered = () => {
			connectListenersWhenAnswered.push(doc.connectListeners.length);
		};
		const first = ensureOffscreenDocument(1000).then(answered);
		await doc.created;
		// The state Chromium is in for about 20 ms: hasDocument() is true, no script has run.
		expect(doc.exists).toBe(true);
		expect(doc.pageRan).toBe(false);

		const second = ensureOffscreenDocument(1000).then(answered);
		// It either got its answer already (answering from hasDocument()) or its first ping found no page.
		await Promise.race([doc.pingUnanswered.promise, second]);
		doc.startPage();
		await Promise.all([first, second]);

		expect(connectListenersWhenAnswered).toEqual([1, 1]);
		expect(doc.createCalls).toBe(1);
	});

	test("a service worker that restarted while the document was still starting waits for its page", async () => {
		// The previous service worker called createDocument(); this one only sees hasDocument() === true.
		// A popup is open, so the ping is delivered to a listener that does not answer instead of being rejected.
		doc.exists = true;
		doc.otherPageOpen = true;

		let listenersWhenAnswered = -1;
		const ensured = ensureOffscreenDocument(1000).then(() => {
			listenersWhenAnswered = doc.connectListeners.length;
		});
		await Promise.race([doc.pingUnanswered.promise, ensured]);
		doc.startPage();
		await ensured;

		expect(listenersWhenAnswered).toBe(1);
		expect(doc.createCalls).toBe(0);
	});

	test("reports a page that never starts instead of waiting forever", async () => {
		const ensured = ensureOffscreenDocument(0);
		const rejected = expect(ensured).rejects.toThrow(
			/browser library did not start \(Could not establish connection\. Receiving end does not exist\.\)/,
		);
		await doc.created;
		// The document loads but its script never ran, so nothing ever answers the ping.
		doc.finishLoading();
		await rejected;
		expect(doc.pageRan).toBe(false);
	});
});

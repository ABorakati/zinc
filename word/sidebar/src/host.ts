// The sidebar's link to the add-in: JSON requests over WebView2's postMessage channel (see addin/Bridge.cs and PaneControl.cs).
// Tests plug in a different Host (a mock, or the stdio harness that drives an invisible Word).

export interface Host {
	call<T = any>(method: string, params?: Record<string, unknown>): Promise<T>;
	/** Subscribe to add-in events ("cursor", "command"). */
	on(event: string, cb: (data: any) => void): void;
}

interface WebViewApi {
	postMessage(msg: string): void;
	addEventListener(type: "message", cb: (e: { data: unknown }) => void): void;
}

/** A request the add-in never answers (a modal dialog in Word, a dropped message) fails after this long instead of locking the sidebar for good. */
export const CALL_TIMEOUT_MS = 120_000;

/** Calls that wait on Zinc, not on Word (cite.document, zn.*): the add-in starts Zinc when needed (ZincProcess.cs: up to 30 s
 * for a start under way, then 15 s for its own) and then allows it 120 s to format (ZnClient.cs), so the page waits longer
 * than all of it and the add-in's own message arrives. */
export const ZINC_CALL_TIMEOUT_MS = 200_000;

/** Host backed by window.chrome.webview. Throws when the page is not inside the add-in. */
export function createWebViewHost(timeoutMs = CALL_TIMEOUT_MS, zincTimeoutMs = ZINC_CALL_TIMEOUT_MS): Host {
	const wv = (window as unknown as { chrome?: { webview?: WebViewApi } }).chrome?.webview;
	if (!wv) throw new Error("not running inside the Word add-in");
	let seq = 0;
	const pending = new Map<number, { resolve: (v: any) => void; reject: (e: Error) => void }>();
	const handlers = new Map<string, ((d: any) => void)[]>();
	wv.addEventListener("message", (e) => {
		let m: any;
		try {
			m = typeof e.data === "string" ? JSON.parse(e.data) : e.data;
		} catch {
			return;
		}
		if (m && typeof m.event === "string") {
			for (const cb of handlers.get(m.event) ?? []) cb(m.data);
			return;
		}
		const p = pending.get(m?.id);
		if (!p) return;
		pending.delete(m.id);
		if (m.error) p.reject(new Error(m.error.message ?? String(m.error)));
		else p.resolve(m.result);
	});
	return {
		call(method, params = {}) {
			const id = ++seq;
			const zinc = method === "cite.document" || method.startsWith("zn.");
			const limit = zinc ? zincTimeoutMs : timeoutMs;
			return new Promise((resolve, reject) => {
				const timer = setTimeout(() => {
					pending.delete(id);
					const seconds = Math.round(limit / 1000);
					reject(
						new Error(
							zinc
								? `Zinc did not answer in ${seconds} s. Check that Zinc is running and not stuck, then try again.`
								: `Word did not answer "${method}" in ${seconds} s (is a dialog open in Word?). Close it and try again; the action may still have completed, so check the document.`,
						),
					);
				}, limit);
				pending.set(id, {
					resolve: (v) => (clearTimeout(timer), resolve(v)),
					reject: (e) => (clearTimeout(timer), reject(e)),
				});
				wv.postMessage(JSON.stringify({ id, method, params }));
			});
		},
		on(event, cb) {
			const l = handlers.get(event) ?? [];
			l.push(cb);
			handlers.set(event, l);
		},
	};
}

// cite.document: the sidebar's citation formatting, done by Zinc (POST /api/cite/document[/action]), as the COM add-in's
// ZnClient.CiteDocument does. Answers {status, body} whatever the HTTP status (the sidebar reads 409 as "send the whole
// document again"); throws ZincUnavailableError only when Zinc cannot be reached.

import type { HttpClient } from "./http";

const ACTIONS = new Set(["", "update", "remove", "items", "bibliography", "close", "style"]);
/** A whole long document can take a while to format. */
const CITE_TIMEOUT_MS = 120_000;

export async function citeDocument(http: HttpClient, p: Record<string, unknown>): Promise<{ status: number; body: unknown }> {
	const action = p.action === null || p.action === undefined ? "" : String(p.action);
	if (!ACTIONS.has(action)) throw new Error("unknown citation request: " + action);
	const res = await http.request(`/api/cite/document${action ? `/${action}` : ""}`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(p.body ?? {}),
		timeoutMs: CITE_TIMEOUT_MS,
	});
	const text = await res.text();
	let body: unknown = text;
	try {
		body = text ? JSON.parse(text) : null;
	} catch {
		// a plain-text error body
	}
	return { status: res.status, body };
}

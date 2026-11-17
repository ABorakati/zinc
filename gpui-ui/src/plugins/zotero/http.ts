// Zotero.HTTP.request over the host's fetch (the only network path for plugins; the host may refuse a URL). Covers Zotero's options
// body, headers, responseType (text/json/arraybuffer/blob), timeout, successCodes; the result mimics the XMLHttpRequest Zotero returns.
// Not supported: responseType "document" and processDocuments (no DOM parser here), cookie sandboxes, requestObserver.
import type { PluginHostServices } from "../contract";

export interface HttpOptions {
	body?: BodyInit | Record<string, unknown> | null;
	headers?: Record<string, string>;
	responseType?: "" | "text" | "json" | "arraybuffer" | "blob" | "document";
	timeout?: number;
	/** array of acceptable status codes; false accepts any */
	successCodes?: number[] | false | null;
	debug?: boolean;
	logBodyLength?: number;
	[k: string]: unknown;
}

export class UnexpectedStatusException extends Error {
	status: number;
	xmlhttp: HttpResponse;
	constructor(xmlhttp: HttpResponse, url: string, msg?: string) {
		super(msg ?? `HTTP request to ${url} failed with status ${xmlhttp.status}`);
		this.name = "Zotero.HTTP.UnexpectedStatusException";
		this.status = xmlhttp.status;
		this.xmlhttp = xmlhttp;
	}
}
export class TimeoutException extends Error {
	constructor(ms: number) {
		super(`HTTP request timed out after ${ms} ms`);
		this.name = "Zotero.HTTP.TimeoutException";
	}
}

export interface HttpResponse {
	status: number;
	statusText: string;
	responseURL: string;
	response: unknown;
	responseText: string;
	responseType: string;
	getResponseHeader(name: string): string | null;
	getAllResponseHeaders(): string;
}

export function createHttp(host: PluginHostServices) {
	async function request(method: string, url: string, options: HttpOptions = {}): Promise<HttpResponse> {
		const type = options.responseType ?? "";
		if (type === "document") throw new Error("Zotero.HTTP.request: responseType 'document' is not supported");
		const headers: Record<string, string> = { ...(options.headers ?? {}) };
		let body = options.body as BodyInit | null | undefined;
		// Zotero accepts a plain object body; send it as JSON
		if (
			body &&
			typeof body === "object" &&
			!(body instanceof ArrayBuffer) &&
			!ArrayBuffer.isView(body) &&
			!(body instanceof Blob) &&
			!(body instanceof URLSearchParams) &&
			!(body instanceof FormData)
		) {
			body = JSON.stringify(body);
			if (!Object.keys(headers).some((h) => h.toLowerCase() === "content-type")) headers["Content-Type"] = "application/json";
		}
		const timeout = options.timeout ?? 30000;
		const ctrl = new AbortController();
		const timer = timeout > 0 ? setTimeout(() => ctrl.abort(new TimeoutException(timeout)), timeout) : undefined;
		if (options.debug) host.log("debug", `HTTP ${method} ${url}`);
		let res: Response;
		try {
			// chrome:// and resource:// are the plugin's own packaged files (Zotero serves them through HTTP.request too, e.g. Actions &
			// Tags' icons): read them from its unpacked folder (resolveURI only maps inside it); the network stays http(s) only
			const local = /^(chrome|resource):/i.test(url) ? host.resolveURI(url) : null;
			if (/^(chrome|resource):/i.test(url) && !local) res = new Response(null, { status: 404, statusText: "Not Found" });
			else if (local) {
				const file = Bun.file(local);
				res = (await file.exists())
					? new Response(file, { status: 200, headers: { "Content-Type": file.type } })
					: new Response(null, { status: 404, statusText: "Not Found" });
			} else res = await host.fetch(url, { method, headers, body: body ?? undefined, signal: ctrl.signal });
		} catch (e) {
			if (ctrl.signal.aborted && ctrl.signal.reason instanceof TimeoutException) throw ctrl.signal.reason;
			throw e;
		}
		try {
			let response: unknown;
			let responseText = "";
			if (type === "arraybuffer") response = await res.arrayBuffer();
			else if (type === "blob") response = await res.blob();
			else {
				responseText = await res.text();
				response = type === "json" ? (responseText ? safeJson(responseText) : null) : responseText;
			}
			const xhr: HttpResponse = {
				status: res.status,
				statusText: res.statusText,
				responseURL: res.url || url,
				response,
				responseText,
				responseType: type,
				getResponseHeader: (n) => res.headers.get(n),
				getAllResponseHeaders: () => [...res.headers].map(([k, v]) => `${k}: ${v}`).join("\r\n") + "\r\n",
			};
			const ok =
				options.successCodes === false
					? true
					: Array.isArray(options.successCodes)
						? options.successCodes.includes(res.status)
						: res.status >= 200 && res.status < 300;
			if (!ok) throw new UnexpectedStatusException(xhr, url);
			return xhr;
		} finally {
			if (timer) clearTimeout(timer);
		}
	}
	return {
		request,
		UnexpectedStatusException,
		TimeoutException,
		processDocuments: () => Promise.reject(new Error("Zotero.HTTP.processDocuments is not supported")),
		newCookieContext: () => ({}),
	};
}

function safeJson(s: string): unknown {
	try {
		return JSON.parse(s);
	} catch {
		return null; // as an XHR with responseType json: null on bad JSON
	}
}

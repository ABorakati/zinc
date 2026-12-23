// The tests' mock host: src/mockhost.ts with somewhere to format citations. Zinc formats them in the add-ins; here an
// in-page stand-in for its document API does (src/local-cite.ts, citeproc-rs WASM), with the styles and locales each test
// gives the host. ZN_CITE_API=http://127.0.0.1:<port> sends them to a real Zinc instead (a test server on a throwaway
// library: the ignored test serve_for_word_sidebar_tests in
// gpui-rs/crates/zn-services/tests/extension_sync_e2e/word_integration_coverage.rs prints its URL), and
// ZN_CITE_ENGINE=citeproc-rs picks its engine: the whole suite then checks the app's formatting.
import { type CiteTransport, httpCiteTransport } from "../src/cite-client";
import { createLocalCite } from "../src/local-cite";
import { type MockOptions, createMockHost as createBaseMockHost } from "../src/mockhost";

export { SAMPLE_ITEMS, type MockField, type MockOptions } from "../src/mockhost";

export function createMockHost(opts: MockOptions = {}): ReturnType<typeof createBaseMockHost> {
	return createBaseMockHost({ ...opts, cite: opts.cite ?? testCite(opts) });
}

export function testCite(opts: Pick<MockOptions, "styleXml" | "localeXml">): CiteTransport {
	const api = process.env.ZN_CITE_API;
	if (api) {
		const http = httpCiteTransport(api);
		const engine = process.env.ZN_CITE_ENGINE;
		// the engine is chosen when a document is opened
		return engine ? (action, body) => http(action, action === "" ? { ...body, engine } : body) : http;
	}
	return createLocalCite({
		styleXml: opts.styleXml ?? (async (id) => Promise.reject(new Error(`no style ${id}`))),
		localeXml: opts.localeXml ?? (async () => null),
	});
}

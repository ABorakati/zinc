// The reader tab's data path in the Zinc Connector extension (gpui-rs/scripts/build-wasm-app.* copies reader-host into
// library/reader/ and loads this first, as a classic script). reader-host/src/host.js sends every /api request through
// globalThis.znApiFetch when it exists. Here that is the same transport the library tab uses (extension-bridge.js, method "api"):
// the connector's native host, or the browser library when no host is installed. So the reader reads the file and saves annotations
// through the host. ?host=<name> picks another registration of the host; anything that does not look like a Zinc host name falls back
// to the default (extension-bridge.js resolveHostName).
(() => {
  let bridge = null;
  const connect = () =>
    (bridge ??= import("../extension-bridge.js").then((m) => m.initExtensionBridge()));

  globalThis.znApiFetch = async (input, init) => {
    const req = new Request(new URL(typeof input === "string" || input instanceof URL ? input : input.url, location.href), init);
    const b = await connect();
    if (!b) throw new Error("The Zinc connection is not available in this tab");
    const url = new URL(req.url);
    const hasBody = req.method !== "GET" && req.method !== "HEAD";
    return b.apiFetch(url.pathname + url.search, {
      method: req.method,
      headers: req.headers,
      body: hasBody ? new Uint8Array(await req.arrayBuffer()) : undefined,
    });
  };
})();

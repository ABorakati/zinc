// SPDX-License-Identifier: Apache-2.0
/**
 * "Move your browser library into Zinc": export the browser library, send the zip to the app's native host
 * (`importBrowserLibrary`), and only then allow the browser copy to be emptied
 * (`gpui-rs/crates/zn-gpui-web/extension/CONTRACT.md`).
 */

import { decodeUtf8, type FramedPortClient, type FramedRequestOptions } from "./protocol";
import type { ProtocolResponse } from "./types";

/** Exporting and importing a large library takes minutes, not the usual request timeout. */
const MOVE_TIMEOUT_MS = 10 * 60_000;

export type MovePort = Pick<FramedPortClient, "hello" | "request">;

export interface MoveResult {
  topLevelItems: number;
  attachments: number;
  files: number;
  skippedItems: number;
  missingFiles: number;
  warnings: string[];
}

export type MoveOutcome =
  | { kind: "nothing" }
  | { kind: "moved"; result: MoveResult; emptyBrowserLibrary: () => Promise<void> };

async function call(port: MovePort, options: FramedRequestOptions): Promise<ProtocolResponse> {
  const res = await port.request({ ...options, timeoutMs: MOVE_TIMEOUT_MS });
  if (res.status === 200) return res;
  const body: unknown = res.body.byteLength > 0 ? JSON.parse(decodeUtf8(res.body)) : null;
  throw new Error(
    body && typeof body === "object" && "error" in body && typeof body.error === "string"
      ? body.error
      : `HTTP ${res.status}`,
  );
}

function jsonObject(res: ProtocolResponse): object {
  const value: unknown = JSON.parse(decodeUtf8(res.body));
  if (!value || typeof value !== "object") throw new Error("Unexpected answer from the library.");
  return value;
}

function count(value: object, key: string): number {
  const found: unknown = Reflect.get(value, key);
  if (typeof found !== "number") throw new Error(`Unexpected answer from the library: no ${key}.`);
  return found;
}

/** What identifies the browser library's content; `dataVersion` moves with every write. */
async function browserState(browser: MovePort) {
  const state = jsonObject(await call(browser, { method: "api", http: "GET", path: "/api/browser/state" }));
  return {
    items: count(state, "items"),
    collections: count(state, "collections"),
    dataVersion: count(state, "dataVersion"),
  };
}

/**
 * Copy the browser library into the Zinc app. Nothing in the browser is changed until the returned
 * `emptyBrowserLibrary` is called; it exists only after the app has accepted the library.
 */
export async function moveBrowserLibrary(browser: MovePort, app: MovePort): Promise<MoveOutcome> {
  // Fails when the app's helper is not installed, before anything is exported.
  await app.hello();
  const before = await browserState(browser);
  if (before.items === 0 && before.collections === 0) return { kind: "nothing" };

  const zip = (await call(browser, { method: "api", http: "GET", path: "/api/browser/export" })).body;
  // Read after the export, which itself writes (and rolls back) in the library.
  const exported = await browserState(browser);
  const imported = jsonObject(await call(app, { method: "importBrowserLibrary", http: "POST", body: zip }));
  const warnings: unknown = Reflect.get(imported, "warnings");

  return {
    kind: "moved",
    result: {
      topLevelItems: count(imported, "topLevelItems"),
      attachments: count(imported, "attachments"),
      files: count(imported, "files"),
      skippedItems: count(imported, "skippedItems"),
      missingFiles: count(imported, "missingFiles"),
      warnings: Array.isArray(warnings) ? warnings.filter((w): w is string => typeof w === "string") : [],
    },
    emptyBrowserLibrary: async () => {
      const now = await browserState(browser);
      if (
        now.items !== exported.items ||
        now.collections !== exported.collections ||
        now.dataVersion !== exported.dataVersion
      ) {
        throw new Error("The browser library changed after the move. Move it again before deleting the copy.");
      }
      await call(browser, { method: "api", http: "POST", path: "/api/browser/empty", json: { confirm: true } });
    },
  };
}

/** The result as one line for the settings page. */
export function describeMove(result: MoveResult): string {
  const parts = [`Moved into Zinc. Items: ${result.topLevelItems}. Files: ${result.files}.`];
  if (result.skippedItems > 0) parts.push(`${result.skippedItems} were already there.`);
  if (result.missingFiles > 0) parts.push(`${result.missingFiles} files were missing from the browser library.`);
  parts.push(...result.warnings);
  return parts.join(" ");
}

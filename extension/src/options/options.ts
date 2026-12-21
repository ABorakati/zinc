// SPDX-License-Identifier: Apache-2.0
/**
 * Zinc MV3 Options Page controller and settings validation helpers.
 */

import {
  buildCollectionOptions,
  getStatusBadgeInfo,
  type CollectionItem,
  type ConnectionModeState,
  type ExtensionSettings,
  type GetSettingsResponse,
  type GetStateResponse,
  type SettingsMode,
} from "../popup/popup";
import {
  formatByteSize,
  requestTranslatorHostPermission,
} from "../translators";
import { describeMove, moveBrowserLibrary } from "../move_library";
import { FramedPortClient } from "../protocol";
import {
  DEFAULT_NATIVE_HOST_NAME,
  normalizeNativeHostName,
  type TranslatorCatalogStatus,
  type TranslatorStatusResponse,
} from "../types";

export type { ExtensionSettings, SettingsMode, TranslatorCatalogStatus };

export const DEFAULT_SETTINGS: ExtensionSettings = {
  mode: "auto",
  desktopPort: 23120,
  nativeHostName: DEFAULT_NATIVE_HOST_NAME,
  defaultCollectionKey: "",
  autoAttachPdf: true,
  showPageToast: true,
  autoDownloadTranslators: false,
};

const VALID_MODES: ReadonlySet<SettingsMode> = new Set([
  "auto",
  "desktop",
  "native",
  "browser",
]);

export type SettingsValidationResult =
  | { ok: true; settings: ExtensionSettings }
  | { ok: false; error: string };

/**
 * Merge partial settings with defaults and validate user-provided values.
 */
export function validateSettings(
  input: Partial<ExtensionSettings>,
): SettingsValidationResult {
  const mode = input.mode ?? DEFAULT_SETTINGS.mode;
  if (!VALID_MODES.has(mode)) {
    return { ok: false, error: `Invalid connection mode: ${String(mode)}` };
  }

  const rawPort = input.desktopPort ?? DEFAULT_SETTINGS.desktopPort;
  const desktopPort = typeof rawPort === "number" ? rawPort : Number(rawPort);
  if (!Number.isInteger(desktopPort) || desktopPort < 1024 || desktopPort > 65535) {
    return {
      ok: false,
      error: "Desktop port must be a whole number between 1024 and 65535.",
    };
  }

  const nativeHostName = normalizeNativeHostName(
    input.nativeHostName ?? DEFAULT_SETTINGS.nativeHostName,
  );
  if (!nativeHostName) {
    return {
      ok: false,
      error: "Native host name cannot be empty.",
    };
  }
  if (!/^[a-z0-9._-]+$/i.test(nativeHostName)) {
    return {
      ok: false,
      error: "Native host name may only contain letters, numbers, dots, hyphens, and underscores.",
    };
  }

  const defaultCollectionKey = (input.defaultCollectionKey ?? "").trim();
  const autoAttachPdf =
    typeof input.autoAttachPdf === "boolean"
      ? input.autoAttachPdf
      : DEFAULT_SETTINGS.autoAttachPdf;
  const showPageToast =
    typeof input.showPageToast === "boolean"
      ? input.showPageToast
      : DEFAULT_SETTINGS.showPageToast;
  const autoDownloadTranslators =
    typeof input.autoDownloadTranslators === "boolean"
      ? input.autoDownloadTranslators
      : DEFAULT_SETTINGS.autoDownloadTranslators;
  const apiToken = typeof input.apiToken === "string" ? input.apiToken.trim() : "";

  return {
    ok: true,
    settings: {
      mode,
      desktopPort,
      nativeHostName,
      defaultCollectionKey,
      autoAttachPdf,
      showPageToast,
      autoDownloadTranslators,
      ...(apiToken ? { apiToken } : {}),
    },
  };
}

export interface FormattedTranslatorStatus {
  summary: string;
  meta: string;
}

/**
 * Format translator catalog status into concise summary + metadata strings
 * for the Options card.
 */
export function formatTranslatorStatus(
  status?: TranslatorCatalogStatus | null,
): FormattedTranslatorStatus {
  if (!status || !status.installed) {
    return {
      summary: "Not installed",
      meta: "0 cached · 0 B",
    };
  }

  const total = status.availableCount || status.cachedCount || status.indexedCount;
  const summary =
    status.cachedCount > 0
      ? `Synced ${total} translators (${status.cachedCount} cached)`
      : `Synced ${total} translators`;

  const metaParts: string[] = [];
  if (status.commitSha) {
    metaParts.push(`commit ${status.commitSha.slice(0, 7)}`);
  }
  if (status.updatedAt) {
    const isoDate = new Date(status.updatedAt).toISOString().slice(0, 10);
    metaParts.push(isoDate);
  }
  metaParts.push(formatByteSize(status.cacheBytes));

  return {
    summary,
    meta: metaParts.join(" · "),
  };
}

interface ExtensionGlobal {
  chrome?: {
    runtime?: {
      sendMessage?: (msg: unknown, cb?: (res: unknown) => void) => Promise<unknown> | void;
      lastError?: { message?: string };
    };
  };
  browser?: {
    runtime?: {
      sendMessage?: (msg: unknown) => Promise<unknown>;
    };
  };
}

function sendRuntimeMessage<T>(message: Record<string, unknown>): Promise<T> {
  const g = globalThis as unknown as ExtensionGlobal;
  if (g.browser?.runtime?.sendMessage) {
    return g.browser.runtime.sendMessage(message) as Promise<T>;
  }
  if (g.chrome?.runtime?.sendMessage) {
    return new Promise<T>((resolve, reject) => {
      try {
        const maybePromise = g.chrome!.runtime!.sendMessage!(message, (response: unknown) => {
          const err = g.chrome?.runtime?.lastError;
          if (err) {
            reject(new Error(err.message || "Extension runtime error"));
            return;
          }
          resolve(response as T);
        });
        if (maybePromise && typeof (maybePromise as Promise<T>).then === "function") {
          (maybePromise as Promise<T>).then(resolve, reject);
        }
      } catch (err) {
        reject(err);
      }
    });
  }
  return Promise.reject(new Error("Extension runtime unavailable"));
}

function setOptionsFeedback(
  el: HTMLElement,
  tone: "success" | "error" | null,
  message: string,
): void {
  if (!tone || !message) {
    el.textContent = "";
    el.className = "feedback hidden";
    return;
  }
  el.textContent = message;
  el.className = `feedback feedback-${tone}`;
}

/** The "Move your browser library into Zinc" card. */
function initMoveLibrary(nativeHostName: () => string | undefined): void {
  const moveBtn = document.getElementById("move-library-btn") as HTMLButtonElement | null;
  const emptyBtn = document.getElementById("empty-library-btn") as HTMLButtonElement | null;
  const status = document.getElementById("move-library-status");
  if (!moveBtn || !emptyBtn || !status) return;

  let emptyBrowserLibrary: (() => Promise<void>) | null = null;
  let clients: FramedPortClient[] = [];
  const closeClients = () => {
    for (const client of clients) client.close();
    clients = [];
  };
  const fail = (err: unknown) => {
    setOptionsFeedback(status, "error", err instanceof Error ? err.message : String(err));
  };

  moveBtn.addEventListener("click", () => {
    moveBtn.disabled = true;
    emptyBtn.classList.add("hidden");
    closeClients();
    setOptionsFeedback(status, "success", "Moving your library. Keep this page open.");
    void (async () => {
      try {
        const runtime = globalThis.chrome?.runtime;
        if (!runtime?.connect || !runtime.connectNative) throw new Error("Extension runtime unavailable");
        const reply = await sendRuntimeMessage<{ ok?: boolean; error?: string }>({ zincEnsureDb: true });
        if (!reply?.ok) throw new Error(reply?.error || "The browser library could not be opened.");
        const browser = new FramedPortClient(runtime.connect({ name: "zinc-db" }));
        const app = new FramedPortClient(runtime.connectNative(nativeHostName() ?? ""));
        clients = [browser, app];
        const outcome = await moveBrowserLibrary(browser, app);
        if (outcome.kind === "nothing") {
          setOptionsFeedback(status, "success", "The browser library is empty. There is nothing to move.");
          closeClients();
          return;
        }
        emptyBrowserLibrary = outcome.emptyBrowserLibrary;
        setOptionsFeedback(status, "success", describeMove(outcome.result));
        emptyBtn.classList.remove("hidden");
      } catch (err) {
        fail(err);
        closeClients();
      } finally {
        moveBtn.disabled = false;
      }
    })();
  });

  emptyBtn.addEventListener("click", () => {
    const empty = emptyBrowserLibrary;
    if (!empty) return;
    emptyBtn.disabled = true;
    void (async () => {
      try {
        await empty();
        setOptionsFeedback(status, "success", "The browser copy is deleted. Your library is in the Zinc app.");
        emptyBtn.classList.add("hidden");
        emptyBrowserLibrary = null;
        closeClients();
      } catch (err) {
        fail(err);
      } finally {
        emptyBtn.disabled = false;
      }
    })();
  });
}

export async function initOptions(): Promise<void> {
  const form = document.getElementById("options-form") as HTMLFormElement | null;
  const statusBadge = document.getElementById("status-badge");
  const statusLabel = document.getElementById("status-label");
  const checkConnectionBtn = document.getElementById("check-connection-btn") as HTMLButtonElement | null;
  const openLibraryBtn = document.getElementById("open-library-btn") as HTMLButtonElement | null;

  const desktopPortInput = document.getElementById("desktop-port-input") as HTMLInputElement | null;
  const nativeHostInput = document.getElementById("native-host-input") as HTMLInputElement | null;
  const apiTokenInput = document.getElementById("api-token-input") as HTMLInputElement | null;
  const pairDesktopBtn = document.getElementById("pair-desktop-btn") as HTMLButtonElement | null;
  const defaultCollectionSelect = document.getElementById(
    "default-collection-select",
  ) as HTMLSelectElement | null;
  const autoAttachPdfToggle = document.getElementById(
    "auto-attach-pdf-toggle",
  ) as HTMLInputElement | null;
  const showPageToastToggle = document.getElementById(
    "show-page-toast-toggle",
  ) as HTMLInputElement | null;
  const autoDownloadTranslatorsToggle = document.getElementById(
    "auto-download-translators-toggle",
  ) as HTMLInputElement | null;
  const translatorStatusSummary = document.getElementById("translator-status-summary");
  const translatorStatusMeta = document.getElementById("translator-status-meta");
  const syncTranslatorsBtn = document.getElementById(
    "sync-translators-btn",
  ) as HTMLButtonElement | null;
  const clearTranslatorsBtn = document.getElementById(
    "clear-translators-btn",
  ) as HTMLButtonElement | null;

  initMoveLibrary(() => normalizeNativeHostName(nativeHostInput?.value ?? "") || DEFAULT_SETTINGS.nativeHostName);

  const saveBtn = document.getElementById("save-settings-btn") as HTMLButtonElement | null;
  const resetBtn = document.getElementById("reset-defaults-btn") as HTMLButtonElement | null;
  const feedbackEl = document.getElementById("options-feedback");

  if (
    !form ||
    !statusBadge ||
    !statusLabel ||
    !desktopPortInput ||
    !nativeHostInput ||
    !defaultCollectionSelect ||
    !autoAttachPdfToggle ||
    !showPageToastToggle ||
    !saveBtn ||
    !resetBtn ||
    !feedbackEl
  ) {
    return;
  }

  let loadedCollections: CollectionItem[] = [];

  const renderStatus = (mode: ConnectionModeState, desktopVersion?: string): void => {
    const info = getStatusBadgeInfo(mode, desktopVersion);
    statusBadge.className = info.className;
    statusBadge.title = info.title;
    statusLabel.textContent = info.label;
  };

  const renderCollections = (collections: readonly CollectionItem[], selectedKey: string): void => {
    loadedCollections = [...collections];
    const flattened = buildCollectionOptions(collections);
    defaultCollectionSelect.replaceChildren();

    const rootOpt = document.createElement("option");
    rootOpt.value = "";
    rootOpt.textContent = "My Library (root)";
    defaultCollectionSelect.appendChild(rootOpt);

    let matched = selectedKey === "";
    for (const item of flattened) {
      const opt = document.createElement("option");
      opt.value = item.key;
      opt.textContent = item.label;
      if (item.key === selectedKey) {
        opt.selected = true;
        matched = true;
      }
      defaultCollectionSelect.appendChild(opt);
    }

    // Preserve a previously configured collection key even while offline.
    if (selectedKey && !matched) {
      const preserved = document.createElement("option");
      preserved.value = selectedKey;
      preserved.textContent = `Saved collection (${selectedKey})`;
      preserved.selected = true;
      defaultCollectionSelect.appendChild(preserved);
    }
  };

  const renderTranslatorStatus = (status?: TranslatorCatalogStatus | null): void => {
    if (!translatorStatusSummary || !translatorStatusMeta) return;
    const formatted = formatTranslatorStatus(status);
    translatorStatusSummary.textContent = formatted.summary;
    translatorStatusMeta.textContent = formatted.meta;
    if (clearTranslatorsBtn) {
      clearTranslatorsBtn.disabled = !status?.installed;
    }
  };

  const refreshTranslatorStatus = async (): Promise<void> => {
    try {
      const res = await sendRuntimeMessage<TranslatorStatusResponse>({
        type: "zinc:getTranslatorStatus",
      });
      if (res?.ok) {
        renderTranslatorStatus(res.status);
      }
    } catch {
      renderTranslatorStatus(null);
    }
  };

  const applySettingsToForm = (settings: ExtensionSettings): void => {
    const modeRadio = form.querySelector<HTMLInputElement>(
      `input[name="mode"][value="${settings.mode}"]`,
    );
    if (modeRadio) {
      modeRadio.checked = true;
    }
    desktopPortInput.value = String(settings.desktopPort);
    nativeHostInput.value = settings.nativeHostName;
    if (apiTokenInput) {
      apiTokenInput.value = settings.apiToken ?? "";
    }
    autoAttachPdfToggle.checked = settings.autoAttachPdf;
    showPageToastToggle.checked = settings.showPageToast;
    if (autoDownloadTranslatorsToggle) {
      autoDownloadTranslatorsToggle.checked = settings.autoDownloadTranslators;
    }
    renderCollections(loadedCollections, settings.defaultCollectionKey);
  };

  const readFormSettings = (): Partial<ExtensionSettings> => {
    const checkedMode = form.querySelector<HTMLInputElement>('input[name="mode"]:checked');
    return {
      mode: (checkedMode?.value as SettingsMode) ?? DEFAULT_SETTINGS.mode,
      desktopPort: Number(desktopPortInput.value),
      nativeHostName: nativeHostInput.value,
      ...(apiTokenInput ? { apiToken: apiTokenInput.value.trim() } : {}),
      defaultCollectionKey: defaultCollectionSelect.value,
      autoAttachPdf: autoAttachPdfToggle.checked,
      showPageToast: showPageToastToggle.checked,
      autoDownloadTranslators: autoDownloadTranslatorsToggle?.checked ?? false,
    };
  };

  const refreshConnection = async (preferredCollectionKey?: string): Promise<void> => {
    try {
      const state = await sendRuntimeMessage<GetStateResponse>({ type: "zinc:getState" });
      if (state?.ok) {
        renderStatus(state.mode, state.desktopVersion);
        renderCollections(
          state.collections ?? [],
          preferredCollectionKey ?? defaultCollectionSelect.value,
        );
      }
    } catch {
      renderStatus("offline");
    }
  };

  const persistSettings = async (candidate: Partial<ExtensionSettings>): Promise<void> => {
    const validated = validateSettings(candidate);
    if (!validated.ok) {
      setOptionsFeedback(feedbackEl, "error", validated.error);
      return;
    }

    saveBtn.disabled = true;
    resetBtn.disabled = true;
    setOptionsFeedback(feedbackEl, null, "");

    if (validated.settings.autoDownloadTranslators) {
      const granted = await requestTranslatorHostPermission();
      if (!granted) {
        saveBtn.disabled = false;
        resetBtn.disabled = false;
        setOptionsFeedback(
          feedbackEl,
          "error",
          "GitHub host permission was not granted for on-demand translators.",
        );
        return;
      }
    }

    try {
      const res = await sendRuntimeMessage<GetSettingsResponse>({
        type: "zinc:saveSettings",
        settings: validated.settings,
      });
      if (res?.ok && res.settings) {
        applySettingsToForm(res.settings);
        setOptionsFeedback(feedbackEl, "success", "Settings saved.");
        await refreshConnection(res.settings.defaultCollectionKey);
      } else {
        setOptionsFeedback(feedbackEl, "error", "Could not save settings.");
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : "Could not save settings.";
      setOptionsFeedback(feedbackEl, "error", message);
    } finally {
      saveBtn.disabled = false;
      resetBtn.disabled = false;
    }
  };

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    void persistSettings(readFormSettings());
  });

  resetBtn.addEventListener("click", () => {
    applySettingsToForm(DEFAULT_SETTINGS);
    void persistSettings(DEFAULT_SETTINGS);
  });

  checkConnectionBtn?.addEventListener("click", () => {
    void refreshConnection(defaultCollectionSelect.value);
  });

  pairDesktopBtn?.addEventListener("click", () => {
    void (async () => {
      pairDesktopBtn.disabled = true;
      setOptionsFeedback(
        feedbackEl,
        "success",
        "Waiting for Zinc Desktop approval…",
      );
      try {
        const res = await sendRuntimeMessage<{
          ok?: boolean;
          source?: string;
          error?: string;
        }>({ type: "zinc:pairDesktop" });
        if (res?.ok) {
          const settingsRes = await sendRuntimeMessage<GetSettingsResponse>({
            type: "zinc:getSettings",
          });
          if (settingsRes?.ok && settingsRes.settings) {
            applySettingsToForm(settingsRes.settings);
          }
          setOptionsFeedback(
            feedbackEl,
            "success",
            res.source === "native"
              ? "Paired with Zinc Desktop via native host."
              : "Paired with Zinc Desktop.",
          );
          await refreshConnection(defaultCollectionSelect.value);
        } else {
          setOptionsFeedback(
            feedbackEl,
            "error",
            res?.error || "Could not pair with Zinc Desktop.",
          );
        }
      } catch (err) {
        setOptionsFeedback(
          feedbackEl,
          "error",
          err instanceof Error ? err.message : "Could not pair with Zinc Desktop.",
        );
      } finally {
        pairDesktopBtn.disabled = false;
      }
    })();
  });

  openLibraryBtn?.addEventListener("click", () => {
    void sendRuntimeMessage<{ ok: boolean }>({ type: "zinc:openLibrary" }).catch(() => {
      // Ignore transient messaging errors.
    });
  });

  syncTranslatorsBtn?.addEventListener("click", () => {
    void (async () => {
      syncTranslatorsBtn.disabled = true;
      if (clearTranslatorsBtn) clearTranslatorsBtn.disabled = true;
      setOptionsFeedback(feedbackEl, null, "");
      try {
        const granted = await requestTranslatorHostPermission();
        if (!granted) {
          setOptionsFeedback(
            feedbackEl,
            "error",
            "GitHub host permission is required to download Zotero translators.",
          );
          return;
        }
        const res = await sendRuntimeMessage<TranslatorStatusResponse>({
          type: "zinc:syncTranslators",
          force: true,
        });
        if (res?.ok) {
          renderTranslatorStatus(res.status);
          setOptionsFeedback(
            feedbackEl,
            "success",
            `Synced ${res.status.availableCount} translators from GitHub.`,
          );
        } else {
          setOptionsFeedback(
            feedbackEl,
            "error",
            res?.error || "Could not sync Zotero translators.",
          );
        }
      } catch (err) {
        const message = err instanceof Error ? err.message : "Could not sync Zotero translators.";
        setOptionsFeedback(feedbackEl, "error", message);
      } finally {
        syncTranslatorsBtn.disabled = false;
        await refreshTranslatorStatus();
      }
    })();
  });

  clearTranslatorsBtn?.addEventListener("click", () => {
    void (async () => {
      clearTranslatorsBtn.disabled = true;
      setOptionsFeedback(feedbackEl, null, "");
      try {
        const res = await sendRuntimeMessage<TranslatorStatusResponse>({
          type: "zinc:clearTranslatorCache",
        });
        if (res?.ok) {
          renderTranslatorStatus(res.status);
          setOptionsFeedback(feedbackEl, "success", "Translator cache cleared.");
        } else {
          setOptionsFeedback(
            feedbackEl,
            "error",
            res?.error || "Could not clear translator cache.",
          );
        }
      } catch (err) {
        const message = err instanceof Error ? err.message : "Could not clear translator cache.";
        setOptionsFeedback(feedbackEl, "error", message);
      }
    })();
  });

  // Load saved settings, translator cache status, and live connection state.
  let initialSettings = DEFAULT_SETTINGS;
  try {
    const res = await sendRuntimeMessage<GetSettingsResponse>({ type: "zinc:getSettings" });
    if (res?.ok && res.settings) {
      const merged = { ...DEFAULT_SETTINGS, ...res.settings };
      initialSettings = {
        ...merged,
        nativeHostName:
          normalizeNativeHostName(merged.nativeHostName) || DEFAULT_SETTINGS.nativeHostName,
      };
    }
  } catch {
    // Fall back to defaults if background service isn't reachable yet.
  }

  applySettingsToForm(initialSettings);
  await Promise.all([
    refreshConnection(initialSettings.defaultCollectionKey),
    refreshTranslatorStatus(),
  ]);
}

if (typeof document !== "undefined" && document.getElementById("options-root")) {
  void initOptions();
}

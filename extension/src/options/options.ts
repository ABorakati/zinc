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

export type { ExtensionSettings, SettingsMode };

export const DEFAULT_SETTINGS: ExtensionSettings = {
  mode: "auto",
  desktopPort: 23120,
  nativeHostName: "com.zotero_next.connector_host",
  defaultCollectionKey: "",
  autoAttachPdf: true,
  showPageToast: true,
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

  const nativeHostName = (input.nativeHostName ?? DEFAULT_SETTINGS.nativeHostName).trim();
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

  return {
    ok: true,
    settings: {
      mode,
      desktopPort,
      nativeHostName,
      defaultCollectionKey,
      autoAttachPdf,
      showPageToast,
    },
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

export async function initOptions(): Promise<void> {
  const form = document.getElementById("options-form") as HTMLFormElement | null;
  const statusBadge = document.getElementById("status-badge");
  const statusLabel = document.getElementById("status-label");
  const checkConnectionBtn = document.getElementById("check-connection-btn") as HTMLButtonElement | null;
  const openLibraryBtn = document.getElementById("open-library-btn") as HTMLButtonElement | null;

  const desktopPortInput = document.getElementById("desktop-port-input") as HTMLInputElement | null;
  const nativeHostInput = document.getElementById("native-host-input") as HTMLInputElement | null;
  const defaultCollectionSelect = document.getElementById(
    "default-collection-select",
  ) as HTMLSelectElement | null;
  const autoAttachPdfToggle = document.getElementById(
    "auto-attach-pdf-toggle",
  ) as HTMLInputElement | null;
  const showPageToastToggle = document.getElementById(
    "show-page-toast-toggle",
  ) as HTMLInputElement | null;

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

  const applySettingsToForm = (settings: ExtensionSettings): void => {
    const modeRadio = form.querySelector<HTMLInputElement>(
      `input[name="mode"][value="${settings.mode}"]`,
    );
    if (modeRadio) {
      modeRadio.checked = true;
    }
    desktopPortInput.value = String(settings.desktopPort);
    nativeHostInput.value = settings.nativeHostName;
    autoAttachPdfToggle.checked = settings.autoAttachPdf;
    showPageToastToggle.checked = settings.showPageToast;
    renderCollections(loadedCollections, settings.defaultCollectionKey);
  };

  const readFormSettings = (): Partial<ExtensionSettings> => {
    const checkedMode = form.querySelector<HTMLInputElement>('input[name="mode"]:checked');
    return {
      mode: (checkedMode?.value as SettingsMode) ?? DEFAULT_SETTINGS.mode,
      desktopPort: Number(desktopPortInput.value),
      nativeHostName: nativeHostInput.value,
      defaultCollectionKey: defaultCollectionSelect.value,
      autoAttachPdf: autoAttachPdfToggle.checked,
      showPageToast: showPageToastToggle.checked,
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

  openLibraryBtn?.addEventListener("click", () => {
    void sendRuntimeMessage<{ ok: boolean }>({ type: "zinc:openLibrary" }).catch(() => {
      // Ignore transient messaging errors.
    });
  });

  // Load saved settings and live connection state.
  let initialSettings = DEFAULT_SETTINGS;
  try {
    const res = await sendRuntimeMessage<GetSettingsResponse>({ type: "zinc:getSettings" });
    if (res?.ok && res.settings) {
      initialSettings = { ...DEFAULT_SETTINGS, ...res.settings };
    }
  } catch {
    // Fall back to defaults if background service isn't reachable yet.
  }

  applySettingsToForm(initialSettings);
  await refreshConnection(initialSettings.defaultCollectionKey);
}

if (typeof document !== "undefined" && document.getElementById("options-root")) {
  void initOptions();
}

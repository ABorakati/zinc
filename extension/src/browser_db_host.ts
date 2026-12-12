// SPDX-License-Identifier: Apache-2.0

import type { ChromeEvent, PortLike } from "./types.ts";

export const BROWSER_DB_PORT_NAME = "zinc-db";
const DEFAULT_DB_WORKER_PATH = "library/db-worker.js";

export interface WorkerMessageEventLike {
	data: unknown;
}

export interface WorkerErrorEventLike {
	message?: string;
	error?: unknown;
}

export interface WorkerLike {
	postMessage(message: unknown): void;
	terminate?: () => void;
	onmessage: ((event: WorkerMessageEventLike) => void) | null;
	onerror: ((event: WorkerErrorEventLike) => void) | null;
}

export type WorkerFactory = (
	url: string,
	options?: { type?: "module" | "classic" },
) => WorkerLike;

export interface RuntimeConnectLike {
	id?: string;
	getURL?: (path: string) => string;
	onConnect?: ChromeEvent<(port: PortLike) => void>;
}

export type BrowserDbHostState =
	| { t: "idle" }
	| { t: "starting" }
	| { t: "ready" }
	| { t: "failed"; error: string };

export interface DirectBrowserDbHostOptions {
	createWorker?: WorkerFactory;
	portName?: string;
	workerUrl?: string;
}

interface ManagedPort {
	deliver(message: unknown): void;
	forceDisconnect(): void;
}

/**
 * Returns true when this browser context can host `library/db-worker.js` directly
 * via the Web Worker API (e.g. Firefox MV3 HTML background pages, which have `Worker`
 * even though `chrome.offscreen` does not exist).
 */
export function canHostDirectWorker(createWorker?: WorkerFactory): boolean {
	return typeof createWorker === "function" || typeof globalThis.Worker === "function";
}

function defaultCreateWorker(url: string): WorkerLike {
	if (typeof globalThis.Worker !== "function") {
		throw new Error("Web Workers are not available in this browser context.");
	}
	return new globalThis.Worker(url, { type: "module" }) as unknown as WorkerLike;
}

function describeWorkerError(event: WorkerErrorEventLike | undefined): string {
	if (event?.message && event.message.trim().length > 0) {
		return event.message.trim();
	}
	if (event?.error instanceof Error && event.error.message.trim().length > 0) {
		return event.error.message.trim();
	}
	return "The database worker stopped unexpectedly";
}

/**
 * Direct background-page host for `library/db-worker.js` implementing the exact
 * `offscreen.js` / `CONTRACT.md` frame protocol without requiring `chrome.offscreen`.
 *
 * - External extension pages (`library/library.html`, `library/reader/index.html`, popups)
 *   connect over `runtime.onConnect` with `port.name === "zinc-db"`.
 * - In-process background callers (`ZincTransport` inside Firefox's background page)
 *   connect via `connectLocalPort()` using an in-memory loopback `PortLike`, avoiding
 *   Firefox's restriction where a background page cannot `runtime.connect` to itself.
 */
export class DirectBrowserDbHost {
	private createWorker?: WorkerFactory;
	private readonly portName: string;
	private readonly defaultWorkerUrl?: string;

	private worker: WorkerLike | null = null;
	private lastWorkerUrl: string | null = null;
	private startingPromise: Promise<void> | null = null;
	private state: BrowserDbHostState = { t: "idle" };
	private lastChanged: unknown = null;
	private nextPort = 1;
	private readonly ports = new Map<number, ManagedPort>();

	private attachedOnConnect: ChromeEvent<(port: PortLike) => void> | null = null;
	private attachedRuntimeId: string | undefined;
	private readonly boundOnConnect: (port: PortLike) => void;

	constructor(options: DirectBrowserDbHostOptions = {}) {
		this.createWorker = options.createWorker;
		this.portName = options.portName ?? BROWSER_DB_PORT_NAME;
		this.defaultWorkerUrl = options.workerUrl;
		this.boundOnConnect = (port: PortLike) => this.handleExternalConnect(port);
	}

	canHost(): boolean {
		return canHostDirectWorker(this.createWorker);
	}

	isActive(): boolean {
		return this.worker !== null;
	}

	getState(): BrowserDbHostState {
		return { ...this.state };
	}

	getLastChanged(): unknown {
		return this.lastChanged;
	}

	getPortCount(): number {
		return this.ports.size;
	}

	setWorkerFactory(factory: WorkerFactory | undefined): void {
		this.createWorker = factory;
	}

	/**
	 * Lazily start the single module Worker and register the `runtime.onConnect` listener.
	 * Idempotent across concurrent and repeated calls.
	 */
	async ensureStarted(workerUrl: string, runtime?: RuntimeConnectLike): Promise<void> {
		if (runtime?.onConnect) {
			this.attachRuntime(runtime);
		} else if (!this.attachedOnConnect && globalThis.chrome?.runtime?.onConnect) {
			this.attachRuntime(globalThis.chrome.runtime);
		}
		if (this.worker) {
			return;
		}
		if (this.startingPromise) {
			return this.startingPromise;
		}

		this.startingPromise = (async () => {
			try {
				this.startWorkerSync(workerUrl);
			} finally {
				this.startingPromise = null;
			}
		})();

		return this.startingPromise;
	}

	/**
	 * Connect an in-process loopback `PortLike` directly to the hosted database worker.
	 * Ensures the worker is started if a URL is available.
	 */
	connectLocalPort(workerUrl?: string, runtime?: RuntimeConnectLike): PortLike {
		if (runtime?.onConnect) {
			this.attachRuntime(runtime);
		} else if (!this.attachedOnConnect && globalThis.chrome?.runtime?.onConnect) {
			this.attachRuntime(globalThis.chrome.runtime);
		}

		if (!this.worker) {
			const resolvedUrl =
				workerUrl ??
				this.lastWorkerUrl ??
				this.defaultWorkerUrl ??
				runtime?.getURL?.(DEFAULT_DB_WORKER_PATH) ??
				globalThis.chrome?.runtime?.getURL?.(DEFAULT_DB_WORKER_PATH);
			if (!resolvedUrl) {
				throw new Error("Direct browser database worker URL is unavailable.");
			}
			this.startWorkerSync(resolvedUrl);
		}

		const worker = this.worker!;
		const id = this.nextPort++;
		let closed = false;

		const messageListeners = new Set<(message: unknown, port: PortLike) => void>();
		const disconnectListeners = new Set<(port: PortLike) => void>();

		const localPort: PortLike = {
			name: this.portName,
			postMessage: (m: unknown) => {
				if (closed || this.worker !== worker) {
					throw new Error("Attempting to use a disconnected port object");
				}
				worker.postMessage({ p: id, m });
			},
			disconnect: () => {
				if (closed) return;
				closed = true;
				this.ports.delete(id);
				messageListeners.clear();
				disconnectListeners.clear();
				if (this.worker === worker) {
					try {
						worker.postMessage({ p: id, gone: true });
					} catch {
						// ignore if worker already stopped
					}
				}
			},
			onMessage: {
				addListener: (cb) => {
					if (!closed) messageListeners.add(cb);
				},
				removeListener: (cb) => {
					messageListeners.delete(cb);
				},
			},
			onDisconnect: {
				addListener: (cb) => {
					if (!closed) disconnectListeners.add(cb);
				},
				removeListener: (cb) => {
					disconnectListeners.delete(cb);
				},
			},
		};

		const managed: ManagedPort = {
			deliver: (message: unknown) => {
				if (closed) return;
				for (const listener of [...messageListeners]) {
					try {
						listener(message, localPort);
					} catch {
						// isolate listener errors
					}
				}
			},
			forceDisconnect: () => {
				if (closed) return;
				closed = true;
				const listeners = [...disconnectListeners];
				messageListeners.clear();
				disconnectListeners.clear();
				for (const listener of listeners) {
					try {
						listener(localPort);
					} catch {
						// isolate listener errors
					}
				}
			},
		};

		this.ports.set(id, managed);
		return localPort;
	}

	/** Tear down the worker, disconnect all ports, detach runtime listener, and reset state. */
	reset(): void {
		this.detachRuntime();

		const oldWorker = this.worker;
		this.worker = null;
		this.lastWorkerUrl = null;
		this.startingPromise = null;

		if (oldWorker) {
			oldWorker.onmessage = null;
			oldWorker.onerror = null;
			try {
				oldWorker.terminate?.();
			} catch {
				// ignore teardown errors
			}
		}

		this.disconnectAllPorts();
		this.state = { t: "idle" };
		this.lastChanged = null;
		this.nextPort = 1;
	}

	private attachRuntime(runtime: RuntimeConnectLike): void {
		const onConnect = runtime.onConnect;
		if (!onConnect) return;
		this.attachedRuntimeId = runtime.id;
		if (this.attachedOnConnect === onConnect) {
			return;
		}
		this.detachRuntime();
		onConnect.addListener(this.boundOnConnect);
		this.attachedOnConnect = onConnect;
		this.attachedRuntimeId = runtime.id;
	}

	private detachRuntime(): void {
		if (this.attachedOnConnect) {
			try {
				this.attachedOnConnect.removeListener(this.boundOnConnect);
			} catch {
				// ignore teardown errors
			}
			this.attachedOnConnect = null;
		}
		this.attachedRuntimeId = undefined;
	}

	private startWorkerSync(workerUrl: string): void {
		this.lastWorkerUrl = workerUrl;
		this.state = { t: "starting" };

		let worker: WorkerLike;
		try {
			worker = this.createWorker
				? this.createWorker(workerUrl, { type: "module" })
				: defaultCreateWorker(workerUrl);
		} catch (err) {
			this.worker = null;
			this.state = {
				t: "failed",
				error: err instanceof Error ? err.message : String(err),
			};
			throw err;
		}

		this.worker = worker;

		worker.onmessage = (event: WorkerMessageEventLike) => {
			if (this.worker !== worker) return;
			const d = event?.data as Record<string, unknown> | null | undefined;
			if (!d || typeof d !== "object") return;

			if (d.p !== undefined) {
				this.ports.get(Number(d.p))?.deliver(d.m);
				return;
			}
			if (d.t === "ready") {
				this.state = { t: "ready" };
			} else if (d.t === "failed") {
				this.state = { t: "failed", error: String(d.error ?? "Database worker failed") };
			} else if (d.t === "changed") {
				this.lastChanged = d;
				for (const managed of [...this.ports.values()]) {
					managed.deliver(d);
				}
			}
		};

		worker.onerror = (event: WorkerErrorEventLike) => {
			if (this.worker !== worker) return;
			this.state = { t: "failed", error: describeWorkerError(event) };
			this.worker = null;
			this.startingPromise = null;
			worker.onmessage = null;
			worker.onerror = null;
			try {
				worker.terminate?.();
			} catch {
				// ignore teardown errors on a crashed worker
			}
			this.disconnectAllPorts();
		};
	}

	private handleExternalConnect(port: PortLike): void {
		if (port.name !== this.portName) return;

		const runtimeId = this.attachedRuntimeId ?? globalThis.chrome?.runtime?.id;
		if (port.sender?.id && runtimeId && port.sender.id !== runtimeId) {
			try {
				port.disconnect();
			} catch {
				// ignore
			}
			return;
		}

		const worker = this.worker;
		if (!worker) {
			try {
				port.disconnect();
			} catch {
				// ignore
			}
			return;
		}

		const id = this.nextPort++;
		let closed = false;

		const onMessage = (m: unknown): void => {
			if (closed || this.worker !== worker) return;
			try {
				worker.postMessage({ p: id, m });
			} catch {
				// worker stopped; onerror handles port teardown
			}
		};

		const detachListeners = (): void => {
			try {
				port.onMessage.removeListener(onMessage);
				port.onDisconnect.removeListener(onDisconnect);
			} catch {
				// ignore teardown errors
			}
		};

		const onDisconnect = (): void => {
			if (closed) return;
			closed = true;
			detachListeners();
			this.ports.delete(id);
			if (this.worker === worker) {
				try {
					worker.postMessage({ p: id, gone: true });
				} catch {
					// ignore if worker already stopped
				}
			}
		};

		const managed: ManagedPort = {
			deliver: (message: unknown) => {
				if (closed) return;
				try {
					port.postMessage(message);
				} catch {
					onDisconnect();
				}
			},
			forceDisconnect: () => {
				if (closed) return;
				closed = true;
				detachListeners();
				try {
					port.disconnect();
				} catch {
					// ignore if already disconnected
				}
			},
		};

		this.ports.set(id, managed);
		port.onMessage.addListener(onMessage);
		port.onDisconnect.addListener(onDisconnect);
	}

	private disconnectAllPorts(): void {
		const active = [...this.ports.values()];
		this.ports.clear();
		for (const managed of active) {
			managed.forceDisconnect();
		}
	}
}

// Zotero.Notifier. Observers fire for changes made THROUGH THIS LAYER (Item.saveTx, Collection.saveTx, Items.erase, ...) and for
// events Zinc's own UI reports via zoteroInternals(zotero).notify. Changes made elsewhere are missed: sync, the browser connector,
// the MCP server, another Zinc window, or edits via the core API that do not pass the layer. The core has no change feed to poll.
import type { PluginHostServices } from "../contract";

export interface NotifierObserver {
	notify(event: string, type: string, ids: (number | string)[], extraData?: Record<string, unknown>): void | Promise<void>;
}

export function createNotifier(host: PluginHostServices) {
	const observers = new Map<string, { ref: NotifierObserver; types: string[]; priority: number }>();
	let seq = 0;
	async function trigger(
		event: string,
		type: string,
		ids: (number | string)[],
		extraData: Record<string, unknown> = {},
		_force?: boolean,
	) {
		const list = [...observers.entries()]
			.filter(([, o]) => o.types.length === 0 || o.types.includes(type))
			.sort((a, b) => a[1].priority - b[1].priority);
		for (const [id, o] of list) {
			try {
				await o.ref.notify(event, type, ids, extraData);
			} catch (e) {
				host.log("error", `Notifier observer ${id} threw on ${event}/${type}: ${(e as Error)?.stack ?? e}`);
			}
		}
	}
	return {
		api: {
			registerObserver(ref: NotifierObserver, types: string | string[] = [], id = "", priority = 100): string {
				if (!ref || typeof ref.notify !== "function") throw new TypeError("observer must have a notify() method");
				const key = `${id || "observer"}_${++seq}`;
				observers.set(key, { ref, types: ([] as string[]).concat(types), priority });
				return key;
			},
			unregisterObserver(key: string): void {
				observers.delete(key);
			},
			trigger,
			isEnabled: () => true,
			begin() {},
			commit() {},
		},
		/** fire without awaiting (observer errors are logged, never thrown into the caller) */
		fire(event: string, type: string, ids: (number | string)[], extra?: Record<string, unknown>): void {
			void trigger(event, type, ids, extra);
		},
		count: () => observers.size,
	};
}

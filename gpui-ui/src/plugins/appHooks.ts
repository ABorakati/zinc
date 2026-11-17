// Zinc's app state as the plugin system sees it (PluginUiHooks plus rowOf): the selection, the collection and library shown, and the
// ways back into the app (select an item, open a link or an attachment, a toast). Shared by app.ts and scripts/shot-plugins.tsx.
import { openUrl } from "../cards/actions";
import type { ItemRow } from "../contracts";
import { store } from "../store";
import { toast } from "../ui";
import type { PluginUiHooks } from "./contract";

export function appUiHooks(): PluginUiHooks & { rowOf(key: string): ItemRow | undefined } {
	return {
		selectedItemKeys: () => {
			const sel = [...store.selected()];
			const focused = store.selectedItem();
			return sel.length ? sel : focused ? [focused] : [];
		},
		selectedCollectionKey: () => {
			const v = store.view();
			return v.kind === "collection" ? v.key : null;
		},
		libraryId: () => store.libraryId(),
		selectItem: (key) => void store.revealItem(key),
		openUrl: (url) => {
			if (/^https?:/i.test(url)) void openUrl(url);
		},
		openAttachment: (key) => store.openAttachment(key, "Attachment", key),
		notify: (message, kind) => toast(message, { kind: kind === "error" ? "error" : "info" }),
		rowOf: (key) => {
			const i = store.indexOfKey(key);
			return i >= 0 ? store.peek(i) : undefined;
		},
	};
}

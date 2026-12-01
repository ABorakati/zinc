// Formatting is done by Zinc (cite-client.ts); this module keeps the names the sidebar has always imported.
import type { ZoteroItemData } from "../../../core/src/api-types";
import { itemToCsl } from "../../../core/src/cite/csl";
import type { CslItem } from "./fields";

export * from "./cite-client";

/** Library item (Zotero Web API JSON) -> CSL-JSON, with the item key as CSL id. What a citation field embeds as itemData. */
export function libraryItemToCsl(data: ZoteroItemData): CslItem {
	return itemToCsl(data) as CslItem;
}

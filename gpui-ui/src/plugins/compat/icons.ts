// Stand-in for Zotero's `components/icons`: the CSS icon helpers return empty <span class="icon ..."> placeholders (Zinc draws no Zotero icon font).
import type { PluginElement } from "../contract";
import { currentDocument } from "./doc";

const icon = (cls: string): PluginElement => {
	const e = currentDocument().createElement("span");
	e.className = `icon ${cls}`;
	return e;
};
export const getCSSIcon = (name: string): PluginElement => icon(`icon-css icon-${name}`);
export const getCSSItemTypeIcon = (itemType: string): PluginElement => icon(`icon-item-type icon-${itemType}`);
export default { getCSSIcon, getCSSItemTypeIcon };

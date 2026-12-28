const han = /[\u3400-\u9fff\uf900-\ufaff]/;
const marker = /^[ \t]*(?:中文(?:标题|题名|名称|译名)|译名|译题|翻译标题|title\s*(?:translation|zh(?:-cn)?)|translated title)[ \t]*[:：]/im;
export const itemTypes = ["journalArticle", "conferencePaper", "thesis", "report", "preprint", "bookSection", "standard"];
const types = new Set(itemTypes);

export function candidate(item) {
	if (!item || !types.has(item.itemType) || typeof item.title !== "string" || item.title.length > 2000) return;
	if (item.extra != null && (typeof item.extra !== "string" || marker.test(item.extra))) return;
	const lang = String(item.language || "").trim();
	if (lang && !/^(?:en(?:[-_][a-z]+)?|eng|english)$/i.test(lang)) return;
	const title = item.title.replace(/<\/?(?:i|b|em|strong|sub|sup|span|small|sc|u)(?:\s[^<>]*)?>/gi, "").replace(/&amp;/g, "&").replace(/\s+/g, " ").trim();
	if (title.length > 600 || !/[a-z]/i.test(title) || han.test(title) || /[\u3040-\u30ff\uac00-\ud7af]/.test(title)) return;
	return title;
}

export function translated(value) {
	if (typeof value !== "string" || value.length > 400 || /[\x00-\x1f\x7f-\x9f\u200b-\u200f\u2028-\u202e\u2060\u2066-\u2069\ufeff]/.test(value)) return;
	if (!han.test(value) || marker.test(value)) return;
	return value.trim();
}

export function changeFor(original, current, value) {
	const title = translated(value);
	if (!title || !candidate(current) || !current.dateModified || current.key !== original.key ||
		current.title !== original.title || current.extra !== original.extra || current.dateModified !== original.dateModified) return;
	const extra = "中文题名：" + title + (current.extra ? "\n" + current.extra : "");
	return { key: current.key, expectedModified: current.dateModified, patch: JSON.stringify({ extra }) };
}

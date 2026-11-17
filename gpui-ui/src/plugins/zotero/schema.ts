// Zotero.ItemTypes / ItemFields / CreatorTypes over GET /api/schema. The schema is fetched once at initialisation; until it has
// loaded the lookups return false (Zotero's "unknown") and field validation is permissive.
import type { ZoteroSchema } from "../../../../core/src/api-types";
import type { PluginHostServices } from "../contract";

export function createSchema(host: PluginHostServices) {
	let schema: ZoteroSchema | null = null;
	let typeNames: string[] = [];
	let fieldNames: string[] = [];
	let creatorNames: string[] = [];
	const byType = new Map<string, ZoteroSchema["itemTypes"][number]>();
	const idOf = (list: string[], v: unknown): number | false => {
		if (typeof v === "number") return list[v - 1] !== undefined ? v : false;
		const i = list.indexOf(String(v));
		return i < 0 ? false : i + 1;
	};
	const nameOf = (list: string[], v: unknown): string | false =>
		typeof v === "number" ? (list[v - 1] ?? false) : list.includes(String(v)) ? String(v) : false;
	const typeName = (t: unknown) => nameOf(typeNames, t);

	const ItemTypes = {
		getName: (id: unknown) => nameOf(typeNames, id),
		getID: (name: unknown) => idOf(typeNames, name),
		getAll: () => typeNames.map((name, i) => ({ id: i + 1, name })),
		getLocalizedString: (t: unknown) => {
			const n = typeName(t);
			return n ? (byType.get(n)?.label ?? n) : "";
		},
		exists: (t: unknown) => idOf(typeNames, t) !== false,
	};
	const ItemFields = {
		getID: (name: unknown) => idOf(fieldNames, name),
		getName: (id: unknown) => nameOf(fieldNames, id),
		getAll: () => fieldNames.map((name, i) => ({ id: i + 1, name })),
		getLocalizedString: (f: unknown) => {
			const n = nameOf(fieldNames, f);
			return n ? (schema?.fieldLabels[n] ?? n) : "";
		},
		/** valid for the type directly or as the base of one of its mapped fields */
		isValidForType(field: unknown, type: unknown): boolean {
			const f = nameOf(fieldNames, field);
			const t = typeName(type);
			if (!schema || !f || !t) return !schema; // permissive before the schema loads
			return !!byType.get(t)?.fields.some((x) => x.field === f || x.baseField === f);
		},
		isBaseField: (field: unknown) => {
			const f = nameOf(fieldNames, field);
			return !!f && !!schema?.itemTypes.some((t) => t.fields.some((x) => x.baseField === f));
		},
		getTypeFieldsFromBase(base: unknown): number[] {
			const b = nameOf(fieldNames, base);
			const out = new Set<string>();
			for (const t of schema?.itemTypes ?? []) for (const x of t.fields) if (x.baseField === b) out.add(x.field);
			return [...out].map((n) => fieldNames.indexOf(n) + 1);
		},
		exists: (f: unknown) => idOf(fieldNames, f) !== false,
	};
	const CreatorTypes = {
		getID: (name: unknown) => idOf(creatorNames, name),
		getName: (id: unknown) => nameOf(creatorNames, id),
		getTypesForItemType: (type: unknown) =>
			(byType.get(String(typeName(type)))?.creatorTypes ?? []).map((c) => ({
				id: creatorNames.indexOf(c.creatorType) + 1,
				name: c.creatorType,
			})),
		getLocalizedString: (t: unknown) => {
			const n = nameOf(creatorNames, t);
			const label = schema?.itemTypes.flatMap((x) => x.creatorTypes).find((c) => c.creatorType === n)?.label;
			return label ?? String(n || "");
		},
		isValidForItemType: (creator: unknown, type: unknown) => {
			const n = nameOf(creatorNames, creator);
			const t = byType.get(String(typeName(type)));
			return !schema || !!(n && t?.creatorTypes.some((c) => c.creatorType === n));
		},
	};
	return {
		ItemTypes,
		ItemFields,
		CreatorTypes,
		loaded: () => !!schema,
		async load(): Promise<void> {
			try {
				schema = await host.request<ZoteroSchema>("GET", "/schema");
			} catch (e) {
				host.log("warn", `schema not loaded: ${(e as Error)?.message ?? e}`);
				return;
			}
			typeNames = schema.itemTypes.map((t) => t.itemType);
			byType.clear();
			for (const t of schema.itemTypes) byType.set(t.itemType, t);
			fieldNames = Object.keys(schema.fieldLabels);
			creatorNames = [...new Set(schema.itemTypes.flatMap((t) => t.creatorTypes.map((c) => c.creatorType)))];
		},
		/** a field name some item type knows (guards setField typos); true while the schema is not loaded */
		knownField: (f: string) =>
			!schema ||
			f in schema.fieldLabels ||
			["itemType", "note", "title", "deleted", "dateAdded", "dateModified", "parentItem"].includes(f),
	};
}
export type SchemaApi = ReturnType<typeof createSchema>;

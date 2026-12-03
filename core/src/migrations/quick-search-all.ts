// Migration 7: a trigram index for the toolbar's "fields" and "everything" searches.
//
// Those searches walked `json_each(i.data)` (all text fields) plus `item_tags` for every item, which scans the table.
// FTS5's trigram tokenizer answers the same substring question from an index: `b` holds every text field value and the
// creators' names. Tags and BBT citation keys stay on LIKE: a substring that spans two values (or a tag) never matches the
// concatenated blob, so the two LIKE arms in compile.ts keep them exact.
//
// The index is derived data, kept in step by triggers (like migration 3): every writer is covered without JS in the write path.
// quick_all.rowid = items.rowid, and only top-level items are indexed (the list never shows children). Terms under 3
// characters cannot use a trigram index; compile.ts falls back to the json_each scan for those.
import type { Database } from "bun:sqlite";
import type { Migration } from "./types";

// The searchable text of the items row aliased `i`.
const BLOB = `CASE WHEN json_valid(i.data) THEN coalesce((SELECT group_concat(j.value, ' ') FROM json_each(i.data) j WHERE j.type = 'text' AND j.key NOT IN ('key', 'itemType', 'parentItem', 'dateAdded', 'dateModified', 'version', 'linkMode', 'contentType', 'md5', 'mtime')), '') || ' ' || coalesce((SELECT group_concat(coalesce(json_extract(c.value, '$.firstName'), '') || ' ' || coalesce(json_extract(c.value, '$.lastName'), '') || ' ' || coalesce(json_extract(c.value, '$.name'), ''), ' ') FROM json_each(i.data, '$.creators') c), '') ELSE coalesce(i.title, '') END`;

// Re-index the one items row `rowidExpr` names: drop its entry, add a fresh one if it is top level.
const refreshItem = (rowidExpr: string) => `
	DELETE FROM quick_all WHERE rowid = ${rowidExpr};
	INSERT INTO quick_all(rowid, b) SELECT i.rowid, ${BLOB} FROM items i WHERE i.rowid = ${rowidExpr} AND i.parent_key IS NULL;`;

const TRIGGERS: Record<string, string> = {
	quick_all_items_ai: `AFTER INSERT ON items BEGIN ${refreshItem("new.rowid")} END`,
	quick_all_items_au: `AFTER UPDATE OF data, parent_key ON items BEGIN ${refreshItem("new.rowid")} END`,
	quick_all_items_ad: `AFTER DELETE ON items BEGIN DELETE FROM quick_all WHERE rowid = old.rowid; END`,
};

/** Rebuilds the whole index from items. Needs the table (migration 7). Safe to run any time; the triggers keep it current. */
export function rebuildQuickAll(db: Database): void {
	db.run("DELETE FROM quick_all");
	db.run(`INSERT INTO quick_all(rowid, b) SELECT i.rowid, ${BLOB} FROM items i WHERE i.parent_key IS NULL`);
}

// Whether this connection's library has the quick_all table (migration 7). A read-only connection to a library that has not
// been opened by a current build yet does not; asking sqlite_master once per connection is cheap.
const quickAllIndexed = new WeakMap<Database, boolean>();
export function hasQuickAll(db: Database): boolean {
	let has = quickAllIndexed.get(db);
	if (has === undefined) {
		has = !!db.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quick_all'").get();
		quickAllIndexed.set(db, has);
	}
	return has;
}

export const quickSearchAll7: Migration = {
	id: 7,
	name: "quick-search-all-fields",
	up(db: Database) {
		for (const name of Object.keys(TRIGGERS)) db.run(`DROP TRIGGER IF EXISTS ${name}`);
		db.run("DROP TABLE IF EXISTS quick_all");
		db.run("CREATE VIRTUAL TABLE quick_all USING fts5(b, tokenize = 'trigram')");
		rebuildQuickAll(db);
		for (const [name, def] of Object.entries(TRIGGERS)) db.exec(`CREATE TRIGGER ${name} ${def}`);
	},
};

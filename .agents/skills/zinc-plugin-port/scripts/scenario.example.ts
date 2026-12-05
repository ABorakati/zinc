// Example scenario for scripts/verify-port.ts (written for the Reading List port; see references/worked-example.md).
// bun scripts/verify-port.ts <plugin dir> --scenario scripts/scenario.example.ts
export default async (t: any) => {
	const reg = (name: string) => t.calledWith(name);
	t.check(reg("extend.register-menu").length === 1, "registered one menu");
	t.check(reg("extend.register-column").length === 1, "registered the column");
	t.check(reg("extend.register-pref-pane").length === 1, "registered the pref pane");
	const key = t.items[0]; // the first of the three seeded items
	console.log("using item", key);
	const ctx = { window: 1, tab: { id: "library", kind: "library", subtype: undefined }, library: 1, rows: [], items: [key], itemCount: 1, itemsTruncated: false, editable: true, field: undefined };
	await t.call("extend-handlers", "on-menu-command", ["rl-menu", "rl.s3", undefined, ctx]);
	const stored = await t.library.get(key);
	console.log("extra now:", JSON.stringify(stored.data.extra));
	t.check(/Read_Status: Read\b/.test(stored.data.extra ?? ""), "menu command wrote Read_Status into Extra");
	const cells: any = await t.call("extend-handlers", "on-column-values", ["rl-readstatus", [key]]);
	console.log("cells", JSON.stringify(cells));
	t.check(cells[0].body.val === "Read", "column shows Read");
	await t.call("extend-handlers", "on-menu-command", ["rl-menu", "rl.none", undefined, ctx]);
	const cleared = await t.library.get(key);
	t.check(!/Read_Status/.test(cleared.data.extra ?? ""), "None clears the status");
	t.prefs.set("label-new-items", "To Read");
	const created = await t.library.create({ itemType: "book", title: "New book from the user" });
	const nk = created.data.key;
	const t0 = Date.now();
	let ok = false;
	while (Date.now() - t0 < 8000) {
		const g = await t.library.get(nk);
		if (/Read_Status: To Read/.test(g.data.extra ?? "")) {
			ok = true;
			break;
		}
		await Bun.sleep(200);
	}
	t.check(ok, "a new item is labelled To Read by the notifier handler");
};

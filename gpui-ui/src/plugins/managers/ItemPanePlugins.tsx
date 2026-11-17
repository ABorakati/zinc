// The item pane's side of the plugin slots: a section per registered ItemPaneSection (body drawn by the dom layer) and the Info
// section's extra rows. Used from src/itempane/index.tsx and Info.tsx; kept here so those files only gain a few lines.
import { createMemo, onCleanup, Show, type JSX } from "solid-js";
import { Block, Field, Row, Section, isCollapsed, locked, tx, type Entry } from "../../itempane/kit";
import { usePane, type PaneModel } from "../../itempane/model";
import { itemPaneSections, infoRows } from "../../registry";
import { store } from "../../store";
import type { InfoRow, ItemPaneSection } from "../contract";
import { domLayer } from "./bridge";

export const PLUGIN_SECTION_PREFIX = "plugin:";
const text = (v: string | (() => string)) => (typeof v === "function" ? v() : v);

/** A lucide name, or the puzzle icon for a plugin's own image path (the pane draws lucide icons only). */
export const sectionIcon = (s: ItemPaneSection) => (s.icon && /^[a-z][a-z0-9-]*$/.test(s.icon) ? s.icon : "puzzle");

/** Tab row / scroll-spy descriptors of the registered sections (same shape as SECTIONS in itempane/index.tsx). */
export const pluginTabs = () =>
	itemPaneSections().map((s) => ({
		id: PLUGIN_SECTION_PREFIX + s.id,
		get tab() {
			return text(s.label);
		},
		icon: sectionIcon(s),
	}));

/** The section's body for the shown item. render() runs again when the item's data changes (Zotero's onRender). */
function SectionBody(p: { id: string }): JSX.Element {
	const pane = usePane();
	const section = () => itemPaneSections().find((s) => s.id === p.id);
	const el = createMemo(() => {
		const s = section();
		const d = pane.detail();
		if (!s || !d) return null;
		try {
			return s.render({ itemKey: d.data.key, item: d.data, libraryId: store.libraryId(), editable: !locked(), mode: store.mode() });
		} catch (e) {
			console.error(`[plugin] item pane section ${p.id}:`, e instanceof Error ? e.message : e);
			return null; // a failing section shows empty
		}
	});
	onCleanup(() => section()?.destroy?.());
	return (
		<Show when={el()}>
			{(e) => {
				const layer = domLayer();
				return layer ? (
					layer.renderPluginDom(e())
				) : (
					<text style={{ ...tx("text-xs text-muted-foreground") }}>{e().textContent ?? ""}</text>
				);
			}}
		</Show>
	);
}

const sectionEntries = new Map<string, Entry>();
/** The pane entry of a registered section (cached by id so the virtual list keeps it). */
export function pluginSectionEntry(entryId: string): Entry {
	let e = sectionEntries.get(entryId);
	if (!e) {
		const id = entryId.slice(PLUGIN_SECTION_PREFIX.length);
		e = {
			id: entryId,
			section: entryId,
			render: () => {
				const s = () => itemPaneSections().find((x) => x.id === id);
				return (
					<Section id={entryId} title={s() ? text(s()!.label) : id} icon={s() ? sectionIcon(s()!) : "puzzle"}>
						<Show when={!isCollapsed(entryId)}>
							<SectionBody id={id} />
						</Show>
					</Section>
				);
			},
		};
		sectionEntries.set(entryId, e);
	}
	return e;
}

// ---- Info rows ----

type MakeEntry = (id: string, render: () => JSX.Element) => Entry;

/** Entries for the rows registered at `position`; `entry` is the Info section's id-cached entry maker. */
export function infoRowEntries(position: NonNullable<InfoRow["position"]>, entry: MakeEntry, pane: PaneModel): Entry[] {
	return infoRows()
		.filter((r) => (r.position ?? "end") === position)
		.map((r) =>
			entry(`ir:${r.id}`, () => {
				// look the row up live: it may be re-registered under the same id
				const row = () => infoRows().find((x) => x.id === r.id);
				const value = () => {
					const d = pane.detail()?.data;
					const x = row();
					if (!d || !x) return "";
					try {
						return x.value(d);
					} catch {
						return "";
					}
				};
				return (
					<Block>
						<Row label={row() ? text(row()!.label) : r.id}>
							<Show
								when={row()?.setValue && !locked()}
								fallback={
									<text style={{ ...tx("text-[13px] text-muted-foreground"), paddingLeft: 6, paddingTop: 2 }}>
										{value()}
									</text>
								}
							>
								<Field
									value={value()}
									multiline={row()?.multiline}
									onSave={(v) => {
										const d = pane.detail()?.data;
										const x = row();
										if (d && x?.setValue) void Promise.resolve(x.setValue(d, v)).then(() => pane.reload());
									}}
								/>
							</Show>
						</Row>
					</Block>
				);
			}),
		);
}

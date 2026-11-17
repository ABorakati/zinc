// Zotero plugins in the app (experimental): Settings > Plugins, and the start of the installed plugins after the features registered
// (start.tsx). An installed plugin is its .xpi in <config>/zotero-next-gpui/plugins/<id>/; enabled/disabled is plugins/state.json; the
// plugins' prefs and scratch folders are in <config>/zotero-next-gpui/plugin-data/. The plugin system (system.ts, with the core API
// compatibility layer and the DOM) is imported only once a plugin is installed, so Zinc without plugins pays nothing for it.
// ZN_PLUGINS=0 turns the start-up off; ZN_PLUGINS_DIR moves the folder (tests).
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { createSignal, For, Show, type JSX } from "solid-js";
import { unzipSync } from "fflate";
import { configDir } from "../../../core/src/platform-dirs";
import { apiRequest } from "../api";
import { Chip, t, Txt } from "../features/kit";
import { registerSettingsSection } from "../registry";
import { Btn, SettingRow, TextField } from "../settings/controls";
import { canPickFile, pickFile } from "../shell/native";
import { confirm, toast } from "../ui";
import { appUiHooks } from "./appHooks";
import { BOOTSTRAP_REASON, type BootstrapReason, type LoadedPlugin, type PluginManifest } from "./contract";
import type { PluginSystem } from "./system";

const root = () => process.env.ZN_PLUGINS_DIR ?? join(configDir(), "zotero-next-gpui");
export const pluginsDir = () => join(root(), "plugins");
const dataDir = () => join(root(), "plugin-data");
const stateFile = () => join(pluginsDir(), "state.json");

interface Installed {
	id: string;
	dir: string;
	manifest: PluginManifest;
}
export interface PluginRow {
	id: string;
	name: string;
	version: string;
	enabled: boolean;
	/** loader state, or "disabled" / "not started" */
	state: string;
	error?: string;
}

const readState = (): { disabled: string[] } => {
	try {
		const s = JSON.parse(readFileSync(stateFile(), "utf8")) as { disabled?: unknown };
		return { disabled: Array.isArray(s.disabled) ? s.disabled.filter((x): x is string => typeof x === "string") : [] };
	} catch {
		return { disabled: [] };
	}
};
const writeState = (s: { disabled: string[] }) => {
	mkdirSync(pluginsDir(), { recursive: true });
	writeFileSync(stateFile(), JSON.stringify(s, null, 2));
};

/** manifest.json of an .xpi (only that entry is inflated) */
export function readXpiManifest(xpi: string): PluginManifest {
	const files = unzipSync(new Uint8Array(readFileSync(xpi)), { filter: (f) => f.name === "manifest.json" });
	const mf = files["manifest.json"];
	if (!mf) throw new Error("not a Zotero plugin: manifest.json is missing");
	return JSON.parse(new TextDecoder().decode(mf).replace(/^\uFEFF/, "")) as PluginManifest;
}
const idOf = (m: PluginManifest) => (m.applications ?? m.browser_specific_settings)?.zotero?.id;
const folderOf = (id: string) => join(pluginsDir(), id.replace(/[^A-Za-z0-9@._-]/g, "_"));

function installed(): Installed[] {
	if (!existsSync(pluginsDir())) return [];
	const out: Installed[] = [];
	for (const d of readdirSync(pluginsDir(), { withFileTypes: true })) {
		if (!d.isDirectory() || d.name.startsWith(".")) continue;
		const dir = join(pluginsDir(), d.name);
		const xpi = readdirSync(dir).find((f) => f.endsWith(".xpi"));
		if (!xpi) continue;
		try {
			const manifest = readXpiManifest(join(dir, xpi));
			const id = idOf(manifest);
			if (id) out.push({ id, dir, manifest });
		} catch (e) {
			console.error("[plugins]", d.name, e instanceof Error ? e.message : e);
		}
	}
	return out;
}

const [rows, setRows] = createSignal<PluginRow[]>([]);
/** the installed plugins as Settings > Plugins lists them */
export const pluginRows = rows;
const loaded = new Map<string, LoadedPlugin>();
let system: Promise<PluginSystem> | null = null;
const getSystem = () =>
	(system ??= import("./system").then((m) =>
		m.createPluginSystem({
			request: apiRequest,
			ui: appUiHooks(),
			rowOf: appUiHooks().rowOf,
			workDir: dataDir(),
			sourceRoots: [pluginsDir()],
		}),
	));

function refresh(): void {
	const disabled = new Set(readState().disabled);
	setRows(
		installed().map((i) => {
			const p = loaded.get(i.id);
			const enabled = !disabled.has(i.id);
			return {
				id: i.id,
				name: i.manifest.name,
				version: i.manifest.version,
				enabled,
				state: p ? p.state : enabled ? "not started" : "disabled",
				error: p?.error,
			};
		}),
	);
}

async function startOne(i: Installed, reason: BootstrapReason, install = false): Promise<void> {
	const sys = await getSystem();
	const p = await sys.load(i.dir);
	loaded.set(i.id, p);
	await sys.start(p, reason, install);
}

/** Start every enabled installed plugin (start.tsx, after the features registered). Nothing is imported when none is installed. */
export async function startInstalledPlugins(): Promise<void> {
	refresh();
	if (process.env.ZN_PLUGINS === "0") return;
	const disabled = new Set(readState().disabled);
	for (const i of installed()) {
		if (disabled.has(i.id)) continue;
		try {
			await startOne(i, BOOTSTRAP_REASON.APP_STARTUP);
		} catch (e) {
			console.error("[plugins]", i.id, e instanceof Error ? e.message : e);
		}
	}
	refresh();
}

export async function installPlugin(xpi: string): Promise<void> {
	const manifest = readXpiManifest(xpi);
	const id = idOf(manifest);
	if (!id) throw new Error("manifest.json has no applications.zotero.id");
	const old = loaded.get(id);
	if (old) {
		await (await getSystem()).stop(old, BOOTSTRAP_REASON.ADDON_UPGRADE);
		loaded.delete(id);
	}
	const dir = folderOf(id);
	rmSync(dir, { recursive: true, force: true });
	mkdirSync(dir, { recursive: true });
	copyFileSync(xpi, join(dir, basename(xpi).endsWith(".xpi") ? basename(xpi) : "plugin.xpi"));
	writeState({ disabled: readState().disabled.filter((x) => x !== id) });
	try {
		await startOne({ id, dir, manifest }, old ? BOOTSTRAP_REASON.ADDON_UPGRADE : BOOTSTRAP_REASON.ADDON_INSTALL, !old);
	} finally {
		refresh();
	}
}

export async function setPluginEnabled(id: string, on: boolean): Promise<void> {
	const disabled = readState().disabled.filter((x) => x !== id);
	writeState({ disabled: on ? disabled : [...disabled, id] });
	const p = loaded.get(id);
	if (!on && p) {
		await (await getSystem()).stop(p, BOOTSTRAP_REASON.ADDON_DISABLE);
		loaded.delete(id);
	}
	if (on && !p) {
		const i = installed().find((x) => x.id === id);
		if (i) await startOne(i, BOOTSTRAP_REASON.ADDON_ENABLE);
	}
	refresh();
}

export async function uninstallPlugin(id: string): Promise<void> {
	const p = loaded.get(id);
	if (p) await (await getSystem()).uninstall(p);
	loaded.delete(id);
	rmSync(folderOf(id), { recursive: true, force: true });
	writeState({ disabled: readState().disabled.filter((x) => x !== id) });
	refresh();
}

// ---- Settings > Plugins ----

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

function PluginEntry(p: { row: PluginRow }): JSX.Element {
	const [busy, setBusy] = createSignal(false);
	const act = async (what: string, fn: () => Promise<void>) => {
		setBusy(true);
		try {
			await fn();
		} catch (e) {
			toast(what, { kind: "error", description: errText(e) });
		} finally {
			setBusy(false);
		}
	};
	const tone = () =>
		p.row.state === "started" ? "success" : p.row.state === "failed" || p.row.state === "incompatible" ? "warning" : "muted";
	return (
		<SettingRow
			label={`${p.row.name} ${p.row.version}`}
			description={`${p.row.id}${p.row.error ? ` — ${p.row.error.split("\n")[0]}` : ""}`}
			control={() => (
				<div style={t("flex items-center gap-2")}>
					<Chip tone={tone()}>{p.row.state}</Chip>
					<Btn
						disabled={busy()}
						onClick={() => void act("Could not change the plugin", () => setPluginEnabled(p.row.id, !p.row.enabled))}
					>
						{p.row.enabled ? "Disable" : "Enable"}
					</Btn>
					<Btn
						disabled={busy()}
						onClick={() =>
							void confirm({
								title: `Uninstall ${p.row.name}?`,
								body: "Zinc removes the plugin and its .xpi. Its preferences stay in the plugin-data folder.",
								confirmLabel: "Uninstall",
								danger: true,
							}).then((ok) => {
								if (ok) void act("Could not uninstall the plugin", () => uninstallPlugin(p.row.id));
							})
						}
					>
						Uninstall
					</Btn>
				</div>
			)}
		/>
	);
}

function PluginsSection(): JSX.Element {
	const [installing, setInstalling] = createSignal(false);
	refresh();
	const install = async (path: string) => {
		const xpi = path.trim().replace(/^"|"$/g, "");
		if (!xpi) return;
		setInstalling(true);
		try {
			await installPlugin(xpi);
			const r = rows().find((x) => x.name === readXpiManifest(xpi).name);
			toast(`Installed ${r?.name ?? basename(xpi)}`, { kind: r?.state === "started" ? "success" : "info", description: r?.state });
		} catch (e) {
			toast("Could not install the plugin", { kind: "error", description: errText(e) });
		} finally {
			setInstalling(false);
		}
	};
	return (
		<div style={{ ...t("flex flex-col"), width: "100%" }}>
			<div style={{ ...t("flex flex-col gap-1 rounded-md border px-3 py-2"), width: "100%" }}>
				<Txt class="text-[13px] font-medium text-foreground">Experimental: Zotero plugins</Txt>
				<Txt class="text-xs text-muted-foreground">
					Zinc runs Zotero 7+ plugins (.xpi) as plain JavaScript over a Zotero compatibility layer. Many plugins work only partly
					or not at all: menus, item list columns, item pane sections and preference panes are mapped, the rest of Zotero's window
					and Firefox's APIs are not. Plugin code runs in a sandbox but is not isolated from Zinc's process: install only plugins
					you trust.
				</Txt>
			</div>
			<SettingRow
				layout="block"
				label="Install from file…"
				description="Path of a Zotero plugin (.xpi). Zinc keeps a copy in its plugins folder and starts it."
				control={() => (
					<div style={t("flex items-center gap-2")}>
						<TextField
							value=""
							placeholder="C:\path\to\plugin.xpi"
							width={360}
							disabled={installing()}
							onCommit={(v) => void install(v)}
						/>
						<Show when={canPickFile()}>
							<Btn
								disabled={installing()}
								onClick={() =>
									void pickFile("Choose a Zotero plugin (.xpi)").then((f) => {
										if (f) void install(f);
									})
								}
							>
								Browse…
							</Btn>
						</Show>
					</div>
				)}
			/>
			<Show when={rows().length} fallback={<Txt class="text-xs text-muted-foreground">No plugins installed.</Txt>}>
				<For each={rows()}>{(row) => <PluginEntry row={row} />}</For>
			</Show>
			<Txt class="text-xs text-muted-foreground">{`Plugins folder: ${pluginsDir()}`}</Txt>
		</div>
	);
}

registerSettingsSection({ id: "plugins", label: "Plugins", icon: "puzzle", order: 88, render: () => <PluginsSection /> });

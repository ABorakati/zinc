// Reader: defaults of the native PDF viewer, and of its reflowed "Reading view" (the article view of the web reader: the toolbar's
// "Reading view" button; font, size, spacing, width and theme are also in the view's own "Aa" panel).
import { Show } from "solid-js";
import {
	cancelModelDownload,
	downloadLayoutModel,
	installedModelSizeMB,
	isModelInstalled,
	LAYOUT_MODELS,
	modelDownloadState,
	modelInfo,
	onnxCapabilities,
	removeLayoutModel,
	type LayoutEngineId,
	type OnnxAccelerator,
} from "../../reader/structure/models";
import { cleanFamily } from "../../shell/schemes";
import { Btn, Choice, TextField, Toggle } from "../controls";
import {
	READING_FONTS,
	readerPrefs,
	readingView,
	ZOOM_CHOICES,
	zoomLabel,
	type PageAppearance,
	type ReadingTheme,
	type ScrollModePref,
	type SidebarStart,
	type SpreadModePref,
} from "../readerPrefs";
import { registerSection, registerSettings } from "../registry";

registerSection({
	id: "reader",
	label: "Reader",
	icon: "file-text",
	order: 30,
	description: "Defaults of the PDF reader and its Reading view.",
	keywords: ["reader", "pdf", "viewer", "reading view"],
});

const SCROLL: { value: ScrollModePref; label: string; hint: string }[] = [
	{ value: "vertical", label: "Vertical scrolling", hint: "Pages one below the other" },
	{ value: "horizontal", label: "Horizontal scrolling", hint: "Pages side by side" },
	{ value: "wrapped", label: "Wrapped scrolling", hint: "As many pages per row as fit" },
];
const SPREADS: { value: SpreadModePref; label: string; hint: string }[] = [
	{ value: "none", label: "No spreads", hint: "One page at a time" },
	{ value: "odd", label: "Odd spreads", hint: "Pages 1-2, 3-4, …" },
	{ value: "even", label: "Even spreads", hint: "Page 1 alone, then 2-3, 4-5, …" },
];

const SIDEBAR: { value: SidebarStart; label: string }[] = [
	{ value: "remember", label: "As I left it" },
	{ value: "open", label: "Always open" },
	{ value: "closed", label: "Always closed" },
];
const PAGES: { value: PageAppearance; label: string; hint: string }[] = [
	{ value: "app", label: "Follow the app theme", hint: "Dark pages in dark mode" },
	{ value: "normal", label: "Normal", hint: "White pages as in the PDF" },
	{ value: "dark", label: "Dark", hint: "Inverted pages" },
	{ value: "sepia", label: "Sepia", hint: "Warm paper tint" },
];
const READING_THEMES: { value: ReadingTheme; label: string }[] = [
	{ value: "light", label: "Light" },
	{ value: "sepia", label: "Sepia" },
	{ value: "dark", label: "Dark" },
];
/** Numeric choices as select options; the current value is added when it is not one of the presets (the view's own panel steps it freely). */
const numOptions = (cur: number, presets: number[], label: (n: number) => string) =>
	[...new Set([...presets, cur])].sort((a, b) => a - b).map((n) => ({ value: String(n), label: label(n) }));

registerSettings([
	{
		id: "reader.zoom",
		section: "reader",
		label: "Default zoom",
		description: "Zoom for a PDF opened for the first time.",
		keywords: ["fit width", "fit page", "scale", "magnification", "percent"],
		control: () => (
			<Choice<string>
				value={readerPrefs.zoomKey()}
				onChange={readerPrefs.setZoomKey}
				options={ZOOM_CHOICES.map((v) => ({ value: v, label: zoomLabel(v) }))}
				width={160}
			/>
		),
	},
	{
		id: "reader.pages",
		section: "reader",
		label: "Page appearance",
		description: "How the PDF pages are tinted.",
		keywords: ["theme", "dark mode", "night", "sepia", "colour", "background", "invert"],
		control: () => (
			<Choice<PageAppearance>
				value={readerPrefs.pageAppearance()}
				onChange={readerPrefs.setPageAppearance}
				options={PAGES}
				width={220}
			/>
		),
	},
	{
		id: "reader.sidebar",
		section: "reader",
		label: "Side panel on open",
		description: "Outline and thumbnails.",
		keywords: ["sidebar", "outline", "thumbnails", "panel", "contents"],
		control: () => (
			<Choice<SidebarStart> value={readerPrefs.sidebar()} onChange={readerPrefs.setSidebar} options={SIDEBAR} width={160} />
		),
	},
	{
		id: "reader.scrollMode",
		section: "reader",
		label: "Scroll mode",
		description: "How the pages of a PDF opened for the first time are laid out. Change it for one document in the reader's View menu.",
		keywords: ["layout", "scrolling", "vertical", "horizontal", "wrapped", "page layout"],
		control: () => (
			<Choice<ScrollModePref> value={readerPrefs.scrollMode()} onChange={readerPrefs.setScrollMode} options={SCROLL} width={200} />
		),
	},
	{
		id: "reader.spreadMode",
		section: "reader",
		label: "Page spreads",
		description: "Show two pages side by side, like an open book.",
		keywords: ["spread", "two-page", "two page", "facing pages", "book", "odd", "even", "layout"],
		control: () => (
			<Choice<SpreadModePref> value={readerPrefs.spreadMode()} onChange={readerPrefs.setSpreadMode} options={SPREADS} width={200} />
		),
	},
	{
		id: "reader.previewFitWidth",
		section: "reader",
		label: "Fit attachment preview to width",
		description: "The page preview in the item pane's Attachments section fills the pane's width, instead of showing small pages.",
		keywords: ["fit width", "item pane", "attachment", "preview", "thumbnail", "page size", "zoom"],
		control: () => <Toggle checked={readerPrefs.previewFitWidth()} onChange={readerPrefs.setPreviewFitWidth} />,
	},
	{
		id: "reader.reset",
		section: "reader",
		label: "Restore reader defaults",
		keywords: ["reset"],
		control: () => <Btn onClick={readerPrefs.reset}>Restore defaults</Btn>,
	},

	// ---- Reading view
	{
		id: "reader.readingView.default",
		section: "reader",
		group: "Reading view",
		label: "Open PDFs in the reading view by default",
		description:
			'The reflowed article view instead of the PDF pages. Switch any time with the "Reading view" button in the reader\'s toolbar.',
		keywords: ["reflow", "article", "reading mode", "default view"],
		control: () => <Toggle checked={readingView.settings().openByDefault} onChange={(v) => readingView.set({ openByDefault: v })} />,
	},
	{
		id: "reader.readingView.font",
		section: "reader",
		group: "Reading view",
		label: "Font",
		keywords: ["typography", "typeface", "serif", "sans", "literata", "system font", "custom font"],
		control: () => (
			<div style={{ display: "flex", flexDirection: "row", alignItems: "center", gap: 8 }}>
				<Choice<string>
					value={readingView.settings().font}
					onChange={(v) => readingView.set({ font: v as never })}
					width={200}
					options={[
						...READING_FONTS.map((f) => ({ value: f.id as string, label: f.label })),
						{ value: "custom", label: "Other installed font…" },
					]}
				/>
				<Show when={readingView.settings().font === "custom"}>
					<TextField
						value={readingView.settings().customFont}
						placeholder="Installed font, e.g. Aptos"
						width={200}
						onCommit={(v) => readingView.set({ customFont: cleanFamily(v) })}
					/>
				</Show>
			</div>
		),
	},
	{
		id: "reader.readingView.size",
		section: "reader",
		group: "Reading view",
		label: "Text size",
		keywords: ["font size", "typography"],
		control: () => (
			<Choice<string>
				value={String(readingView.settings().size)}
				onChange={(v) => readingView.set({ size: Number(v) })}
				options={numOptions(readingView.settings().size, [14, 16, 17, 18, 20, 22, 24, 28], (n) => `${n} px`)}
				width={120}
			/>
		),
	},
	{
		id: "reader.readingView.lineHeight",
		section: "reader",
		group: "Reading view",
		label: "Line spacing",
		keywords: ["leading", "typography"],
		control: () => (
			<Choice<string>
				value={String(readingView.settings().lineHeight)}
				onChange={(v) => readingView.set({ lineHeight: Number(v) })}
				options={numOptions(readingView.settings().lineHeight, [1.3, 1.45, 1.6, 1.8, 2], (n) => n.toFixed(2))}
				width={120}
			/>
		),
	},
	{
		id: "reader.readingView.width",
		section: "reader",
		group: "Reading view",
		label: "Text width",
		description: "Widest the text column gets.",
		keywords: ["column", "measure", "typography"],
		control: () => (
			<Choice<string>
				value={String(readingView.settings().width)}
				onChange={(v) => readingView.set({ width: Number(v) })}
				options={numOptions(readingView.settings().width, [520, 600, 680, 760, 880, 1000], (n) => `${n} px`)}
				width={120}
			/>
		),
	},
	{
		id: "reader.readingView.theme",
		section: "reader",
		group: "Reading view",
		label: "Reading theme",
		keywords: ["colour", "sepia", "dark", "background"],
		control: () => (
			<Choice<ReadingTheme>
				value={readingView.settings().theme}
				onChange={(v) => readingView.set({ theme: v })}
				options={
					readingView.settings().theme === "custom"
						? [...READING_THEMES, { value: "custom", label: "Custom colour" }]
						: READING_THEMES
				}
				width={160}
			/>
		),
	},
	{
		id: "reader.readingView.layoutEngine",
		section: "reader",
		group: "Reading view",
		label: "Layout model",
		description:
			"ONNX model that analyses PDF page structure for Reading view. Optional visual models download on demand and fall back to Zotero built-in until downloaded.",
		keywords: ["onnx", "model", "layout", "doclayout", "yolo", "docling", "heron", "reading mode", "vision", "ai"],
		control: () => {
			const cur = () => readingView.settings().layoutEngine;
			const info = () => modelInfo(cur());
			const dl = () => modelDownloadState();
			const installed = () => {
				void dl().revision;
				return isModelInstalled(cur());
			};
			const sizeMB = () => {
				void dl().revision;
				return installedModelSizeMB(cur());
			};
			return (
				<div style={{ display: "flex", flexDirection: "column", alignItems: "flex-end", gap: 6 }}>
					<Choice<LayoutEngineId>
						value={cur()}
						onChange={(v) => readingView.set({ layoutEngine: v })}
						width={260}
						options={LAYOUT_MODELS.map((m) => ({ value: m.id, label: m.label, hint: m.hint }))}
					/>
					<Show when={!info().bundled}>
						<div style={{ display: "flex", flexDirection: "row", alignItems: "center", gap: 8 }}>
							<Show
								when={dl().downloading === cur()}
								fallback={
									<Show
										when={installed()}
										fallback={
											<>
												<div style={{ fontSize: 12, opacity: 0.72 }}>
													{dl().error ? `Download failed: ${dl().error}` : `Not downloaded (~${info().approxMB} MB)`}
												</div>
												<Btn onClick={() => void downloadLayoutModel(cur())}>Download</Btn>
											</>
										}
									>
										<div style={{ fontSize: 12, opacity: 0.72 }}>Installed ({sizeMB()} MB)</div>
										<Btn onClick={() => removeLayoutModel(cur())}>Remove</Btn>
									</Show>
								}
							>
								<div style={{ fontSize: 12, opacity: 0.72 }}>Downloading {dl().progressPct}%…</div>
								<Btn onClick={cancelModelDownload}>Cancel</Btn>
							</Show>
						</div>
					</Show>
				</div>
			);
		},
	},
	{
		id: "reader.readingView.onnxAccelerator",
		section: "reader",
		group: "Reading view",
		label: "Hardware acceleration",
		description:
			"Where ONNX layout models run. Automatic uses CPU for small models and your platform GPU/NPU (DirectML on Windows, CoreML on Apple Silicon, WebGPU on Linux) for large vision models.",
		keywords: ["onnx", "gpu", "npu", "cpu", "directml", "coreml", "webgpu", "hardware", "acceleration"],
		control: () => {
			const caps = onnxCapabilities();
			const options: { value: OnnxAccelerator; label: string; hint?: string }[] = [
				{ value: "auto", label: "Automatic", hint: "CPU for small models, GPU/NPU for visual models" },
				...(caps.supportsGpu
					? [{ value: "gpu" as const, label: caps.hardwareLabel, hint: "Prefer hardware acceleration with CPU fallback" }]
					: []),
				{ value: "cpu", label: "CPU only", hint: "Multi-threaded CPU execution" },
			];
			return (
				<Choice<OnnxAccelerator>
					value={readingView.settings().onnxAccelerator}
					onChange={(v) => readingView.set({ onnxAccelerator: v })}
					options={options}
					width={260}
				/>
			);
		},
	},
	{
		id: "reader.readingView.reset",
		section: "reader",
		group: "Reading view",
		label: "Restore reading view defaults",
		description: "Font, size, spacing, width and theme (the choices above stay).",
		keywords: ["reset"],
		control: () => <Btn onClick={readingView.reset}>Restore defaults</Btn>,
	},
]);

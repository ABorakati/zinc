// Hotspots on the app screenshots: numbered dots that, on hover, focus or tap, zoom the screenshot towards that part and show
// what it does. Keyed by the screenshot's base name (without -light/-dark: both captures share one layout). x and y are percentages
// of the image: check them again when a screenshot is retaken. Wording follows the user guide (docs/user-guide/*.md).

/** `shows`: a screenshot of the app after that control is clicked; selecting the spot swaps to it instead of zooming. */
export interface Spot {
	x: number;
	y: number;
	title: string;
	text: string;
	shows?: string;
}

export const SPOTS: Record<string, Spot[]> = {
	"library-cards": [
		{ x: 14, y: 42.4, title: "Collections", text: "Give collections colours and icons, and pin your favourites." },
		{ x: 61.6, y: 9.9, title: "Table view", text: "Switch between cards and a sortable table at any time.", shows: "classic-table-dark.png" },
		{ x: 32.8, y: 15.5, title: "Group and sort", text: "Group by year, type or publication, and sort on up to four levels." },
		{ x: 35.6, y: 34.7, title: "Coloured tags", text: "Tags with a colour show on the card." },
		{ x: 51.6, y: 30, title: "One-click actions", text: "Open the PDF or web page, or copy a citation." },
		{ x: 92, y: 63.1, title: "Citation key", text: "Every item has a Better BibTeX citation key. Pin it to keep it." },
	],
	"classic-table": [
		{
			x: 27,
			y: 18.8,
			title: "Your columns",
			text: "Pick the table's columns from Zotero's full list. The arrows mark the sort levels.",
		},
		{ x: 21.4, y: 22.4, title: "Grouped by year", text: "Each group gets a collapsible header with a count." },
		{ x: 41.4, y: 15, title: "Multi-level sort", text: "Up to four levels: here year, then date added." },
		{
			x: 85,
			y: 13.8,
			title: "Item pane",
			text: "Edit the details, with notes, attachments, collections, tags and related items in tabs.",
		},
		{ x: 8.6, y: 62, title: "Sections", text: "Collections grouped into sections you name, each with its own colour and icon." },
	],
	"pdf-reader-annotations": [
		{ x: 11.6, y: 30.7, title: "Annotations", text: "Every mark, with its page, comment and tags. Filter by colour or tag." },
		{ x: 73.6, y: 57.9, title: "Highlights", text: "Mark up the page in colour. Marks are stored in your library, so they sync." },
		{ x: 26, y: 70.1, title: "Hover to preview", text: "Hover over a figure or citation to see it without losing your place." },
		{ x: 67.2, y: 10.8, title: "Annotation tools", text: "Pick a tool and a colour, then mark up the page." },
		{ x: 94.8, y: 11, title: "Reading view", text: "Reflow the paper into one column, in your own font, size and width.", shows: "reading-view-table.png" },
	],
	"reading-view-table": [
		{ x: 50, y: 35, title: "Tables as cards", text: "Figures and tables stay in place as cards you can open." },
		{
			x: 33.2,
			y: 72.6,
			title: "Linked mentions",
			text: '"Table 3" and in-text citations are links. Back returns you to where you were.',
		},
		{ x: 97.2, y: 6.9, title: "Your typography", text: "Font, text size, line spacing and text width." },
		{ x: 8.6, y: 6.9, title: "Contents", text: "Jump to any section of the paper." },
		{
			x: 2.6,
			y: 6.9,
			title: "Back to the PDF",
			text: "Return to the original pages, at the same place.",
			shows: "pdf-reader-annotations-light.png",
		},
	],
	"settings-reader": [
		{ x: 35.7, y: 7.2, title: "Search settings", text: "Type to find any setting." },
		{
			x: 5,
			y: 23,
			title: "Sections",
			text: "Appearance, General, Reader, Sync, Shortcuts, Files and folders, Integrations and System.",
		},
		{ x: 60.6, y: 29.3, title: "Page appearance", text: "How PDF pages are tinted: follow the app theme, or choose a tint." },
		{ x: 67.1, y: 70.1, title: "Reading view by default", text: "Open PDFs reflowed instead of as pages." },
		{ x: 61.3, y: 77.6, title: "Reading typography", text: "Font, text size, line spacing and text width for the reading view." },
	],
	"word-sidebar": [
		{ x: 23, y: 7, title: "Zinc tab", text: "Citation and bibliography commands have their own tab in Word." },
		{ x: 60.2, y: 34, title: "Live citations", text: "Zotero can still refresh and edit these citations." },
		{ x: 12, y: 50, title: "Bibliography", text: "Built in any citation style." },
		{ x: 96.6, y: 25, title: "Cited here", text: "The sidebar shows the paper cited at your cursor." },
		{ x: 96.6, y: 53.4, title: "Search", text: "Find a paper and cite it without opening the app." },
	],
};

export const spotsFor = (file: string): Spot[] => SPOTS[file.replace(/\.png$/, "").replace(/-(light|dark)$/, "")] ?? [];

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
		{ x: 14.5, y: 45.3, title: "Collections", text: "Give collections colours and icons, and pin your favourites." },
		{ x: 60.6, y: 9.9, title: "Table view", text: "Switch between cards and a sortable table at any time.", shows: "classic-table-dark.png" },
		{ x: 32, y: 15.5, title: "Group and sort", text: "Group by year, type or publication, and sort on up to four levels." },
		{ x: 35.4, y: 34.5, title: "Coloured tags", text: "Tags with a colour show on the card." },
		{ x: 51.8, y: 29.9, title: "One-click actions", text: "Open the PDF or web page, or copy a citation." },
		{ x: 92, y: 62.9, title: "Citation key", text: "Every item has a Better BibTeX citation key. Pin it to keep it." },
	],
	"classic-table": [
		{
			x: 27,
			y: 19.6,
			title: "Your columns",
			text: "Pick the table's columns from Zotero's full list. The arrows mark the sort levels.",
		},
		{ x: 26, y: 23.3, title: "Grouped by year", text: "Each group gets a collapsible header with a count." },
		{ x: 48.4, y: 15.5, title: "Multi-level sort", text: "Sort on up to four levels, such as year, then date added." },
		{
			x: 85,
			y: 21.1,
			title: "Item pane",
			text: "Edit the details, with notes, attachments, collections, tags and related items in tabs.",
		},
		{ x: 11, y: 52.5, title: "Sections", text: "Collections grouped into sections you name, each with its own colour and icon." },
	],
	"pdf-reader-annotations": [
		{ x: 9.5, y: 30.7, title: "Annotations", text: "Every mark, with its page, comment and tags. Filter by colour or tag." },
		{ x: 75.5, y: 30.1, title: "Highlights", text: "Mark up the page in colour. Marks are stored in your library, so they sync." },
		{ x: 55.8, y: 49.6, title: "Hover to preview", text: "Hover over a figure or citation to see it without losing your place." },
		{ x: 64.7, y: 10.4, title: "Annotation tools", text: "Pick a tool and a colour, then mark up the page." },
		{ x: 94.8, y: 10.9, title: "Reading view", text: "Reflow the paper into one column, in your own font, size and width.", shows: "reading-view-table.png" },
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
		{ x: 45, y: 7.6, title: "Search settings", text: "Type to find any setting." },
		{
			x: 13,
			y: 23.9,
			title: "Sections",
			text: "From appearance and layout to sync, citations, plugins and shortcuts.",
		},
		{ x: 70, y: 49.1, title: "Page appearance", text: "Show pages as they are, dark or in sepia." },
		{ x: 51, y: 33.6, title: "Open PDFs with", text: "Zinc's reader, your computer's default app, or another app you choose." },
		{ x: 66, y: 67.4, title: "Scroll mode", text: "Scroll down, sideways, or in wrapped rows." },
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

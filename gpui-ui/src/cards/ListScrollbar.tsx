// A scrollbar you can drag, for the item lists' <virtual-list>s (cards and table). GPUIX paints a thumb for `scrollbarColor` but the
// thumb "takes no pointer input" (@gpuix/native host.d.ts), so in the app the scrollbar could never be dragged (the headless test
// renderer lets you, which hid it). The painted thumb stays the visible part: it follows the scroll every frame at no cost. This is
// a transparent strip over the list's right edge that takes the mouse:
//   - press on the thumb, then move: the thumb follows the pointer, keeping where it was grabbed;
//   - press elsewhere on the track: the list jumps so the thumb centres on the pointer, and the drag goes on from there.
// The strip reads the list's row count and visible range only when pressed / moved (no signal per scroll frame).
// While a drag is active (`hot()`), a transparent full-window `<anchored>` layer captures pointer move/up across the whole window
// so dragging sideways off the 14 px strip keeps scrolling smoothly and never misses the mouse-up.
import { createSignal, onCleanup, Show, type JSX } from "solid-js";
import type { EventPayload } from "@gpuix/solid";

/** Width of the strip that takes the mouse (the painted thumb is 6 px at its right edge). */
export const SCROLL_STRIP = 14;
/** Smallest thumb GPUIX paints, used to estimate where the thumb is. */
const MIN_THUMB = 24;
/** Coalesce pointer drag moves to ~60 Hz so each move does not rebuild the mounted window synchronously. */
const DRAG_FRAME_MS = 16;

export interface ListScrollbarProps {
	/** Rows in the list. */
	count: () => number;
	/** The rows on screen now, [first, last). */
	visible: () => [number, number];
	/** Scroll so `row` is the top row (the list moves its mounted window as needed). */
	scrollTo: (row: number) => void;
	/** Space above the track (a table's column header). */
	top?: number;
	/** Called when a scrollbar drag/press begins. */
	onDragStart?: () => void;
	/** Called when the scrollbar drag ends. */
	onDragEnd?: () => void;
}

export function ListScrollbar(p: ListScrollbarProps): JSX.Element {
	let trackY = 0;
	let trackH = 0;
	const [hot, setHot] = createSignal(false);
	/** The drag in progress: the grab point's offset from the thumb's top, in px. */
	let drag: { grab: number } | null = null;
	let lastRow: number | null = null;
	let pendingRow: number | null = null;
	let lastEmitAt = 0;
	let moveTimer: ReturnType<typeof setTimeout> | undefined;

	onCleanup(() => {
		if (moveTimer) {
			clearTimeout(moveTimer);
			moveTimer = undefined;
		}
		if (drag) {
			drag = null;
			lastRow = null;
			pendingRow = null;
			p.onDragEnd?.();
		}
	});

	/** Thumb size and the track length its top can travel, from the visible fraction of the rows. */
	const geometry = () => {
		const n = Math.max(1, p.count());
		const [a, b] = p.visible();
		const vis = Math.max(1, b - a);
		const thumb = Math.min(trackH, Math.max(MIN_THUMB, (trackH * vis) / n));
		const span = Math.max(1, n - vis); // rows the top row can travel over
		const travel = Math.max(1, trackH - thumb);
		return { a, vis, span, thumb, travel, top: (Math.min(a, span) / span) * travel };
	};
	const rowForThumbY = (y: number) => {
		const g = geometry();
		const row = Math.round((Math.max(0, Math.min(g.travel, y)) / g.travel) * g.span);
		return Math.max(0, Math.min(g.span, row));
	};
	const emitRow = (row: number) => {
		if (row === lastRow) return;
		lastRow = row;
		lastEmitAt = performance.now();
		p.scrollTo(row);
	};
	const scheduleRow = (row: number) => {
		if (row === lastRow) {
			// back on the row already shown (A -> B -> A): drop the stale pending B so it is not emitted later
			pendingRow = null;
			if (moveTimer) {
				clearTimeout(moveTimer);
				moveTimer = undefined;
			}
			return;
		}
		pendingRow = row;
		const elapsed = performance.now() - lastEmitAt;
		if (elapsed >= DRAG_FRAME_MS && !moveTimer) {
			pendingRow = null;
			emitRow(row);
			return;
		}
		moveTimer ??= setTimeout(
			() => {
				moveTimer = undefined;
				if (pendingRow !== null) {
					const r = pendingRow;
					pendingRow = null;
					emitRow(r);
				}
			},
			Math.max(1, DRAG_FRAME_MS - elapsed),
		);
	};
	const end = () => {
		if (moveTimer) {
			clearTimeout(moveTimer);
			moveTimer = undefined;
		}
		if (pendingRow !== null) {
			const r = pendingRow;
			pendingRow = null;
			emitRow(r);
		}
		if (!drag && !hot()) return;
		drag = null;
		lastRow = null;
		setHot(false);
		p.onDragEnd?.();
	};

	const start = (e: EventPayload) => {
		if ((e.button ?? 0) !== 0 || p.count() <= 0) return;
		const g = geometry();
		if (g.vis >= p.count()) return; // everything is on screen: nothing to scroll
		lastRow = null;
		pendingRow = null;
		p.onDragStart?.();
		const y = (e.y ?? 0) - trackY;
		if (y >= g.top && y <= g.top + g.thumb) drag = { grab: y - g.top };
		else {
			// on the track: jump so the thumb centres on the pointer, then keep dragging from its middle
			drag = { grab: g.thumb / 2 };
			emitRow(rowForThumbY(y - drag.grab));
		}
		setHot(true);
	};
	const move = (e: EventPayload) => {
		if (!drag) return;
		if (e.pressedButton === undefined || e.pressedButton === null) return end(); // released outside the window
		scheduleRow(rowForThumbY((e.y ?? 0) - trackY - drag.grab));
	};

	return (
		<>
			<div
				testId="list-scrollbar"
				onLayout={(e: EventPayload) => {
					trackY = e.y ?? trackY;
					trackH = e.height ?? trackH;
				}}
				onMouseDown={start}
				onMouseMove={move}
				onMouseUp={end}
				style={{
					position: "absolute",
					right: 0,
					top: p.top ?? 0,
					bottom: 0,
					width: SCROLL_STRIP,
					// a faint band while dragging, so the press visibly "took"
					backgroundColor: hot() ? "rgba(127,127,127,0.12)" : "rgba(0,0,0,0)",
				}}
			/>
			<Show when={hot()}>
				<anchored fill="window" priority={1000} style={{ backgroundColor: "rgba(0, 0, 0, 0.004)" }}>
					<div testId="list-scrollbar-capture" onMouseMove={move} onMouseUp={end} style={{ width: "100%", height: "100%" }} />
				</anchored>
			</Show>
		</>
	);
}

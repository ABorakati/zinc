// Runs the bar races of Race.astro in real time. Safe to call more than once: each [data-race] is set up only once.
export function initRaces(): void {
	const fmt = (n: number) => (n >= 1000 ? `${(n / 1000).toFixed(n >= 10000 ? 1 : 2)} s` : `${Math.round(n)} ms`);
	const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
	const GROW = 900; // ms for the memory bars to grow

	for (const race of document.querySelectorAll<HTMLElement>("[data-race]")) {
		if (race.dataset.raceInit) continue;
		race.dataset.raceInit = "1";

		const clock = race.querySelector<HTMLElement>(".race-clock")!;
		const tabs = [...race.querySelectorAll<HTMLButtonElement>("[data-tab]")];
		const panels = [...race.querySelectorAll<HTMLElement>("[data-panel]")];
		if (!panels.length) continue;

		let raf = 0;
		let current = panels[0];
		let started = false;

		const lanesOf = (panel: HTMLElement) => [...panel.querySelectorAll<HTMLElement>(".lane")];
		const isMem = (panel: HTMLElement) => panel.dataset.kind === "memory";

		const reset = (panel: HTMLElement) => {
			for (const l of lanesOf(panel)) {
				l.classList.remove("done");
				l.style.setProperty("--p", "0");
				const read = l.querySelector<HTMLElement>(".lane-read");
				if (read) read.textContent = isMem(panel) ? "0 MB" : "0 ms";
			}
		};

		const finish = (panel: HTMLElement) => {
			for (const l of lanesOf(panel)) {
				l.classList.add("done");
				l.style.setProperty("--p", "1");
				const read = l.querySelector<HTMLElement>(".lane-read");
				if (read) read.textContent = l.dataset.read ?? "";
			}
			clock.hidden = isMem(panel);
			if (!isMem(panel)) clock.textContent = fmt(Math.max(...lanesOf(panel).map((l) => Number(l.dataset.v))));
		};

		const run = (panel: HTMLElement) => {
			cancelAnimationFrame(raf);
			const mem = isMem(panel);
			clock.hidden = mem;
			if (reduced) {
				finish(panel);
				return;
			}
			reset(panel);
			const lanes = lanesOf(panel);
			const end = mem ? GROW : Math.max(...lanes.map((l) => Number(l.dataset.v)));
			race.classList.add("running");
			const t0 = performance.now();
			const tick = (now: number) => {
				const t = now - t0;
				if (!mem) clock.textContent = fmt(Math.min(t, end));
				for (const l of lanes) {
					const v = Number(l.dataset.v);
					const p = mem ? 1 - Math.pow(1 - Math.min(1, t / GROW), 3) : Math.min(1, t / v);
					l.style.setProperty("--p", String(p));
					const read = l.querySelector<HTMLElement>(".lane-read");
					if (read) read.textContent = p >= 1 ? (l.dataset.read ?? "") : mem ? `${Math.round(v * p)} MB` : fmt(t);
					if (p >= 1) l.classList.add("done");
				}
				if (t < end) raf = requestAnimationFrame(tick);
				else race.classList.remove("running");
			};
			raf = requestAnimationFrame(tick);
		};

		for (const tab of tabs) {
			tab.addEventListener("click", () => {
				for (const t of tabs) t.setAttribute("aria-pressed", String(t === tab));
				for (const p of panels) p.hidden = p.dataset.panel !== tab.dataset.tab;
				const nextPanel = panels.find((p) => !p.hidden);
				if (nextPanel) {
					current = nextPanel;
					run(current);
				}
			});
		}

		race.querySelector<HTMLButtonElement>(".race-again")?.addEventListener("click", () => run(current));

		// The finished race is the default; JS starts it from zero when it scrolls into view.
		if (reduced || !("IntersectionObserver" in window)) {
			finish(current);
			continue;
		}
		reset(current);
		const io = new IntersectionObserver(
			(es) => {
				if (es.some((e) => e.isIntersecting) && !started) {
					started = true;
					run(current);
					io.disconnect();
				}
			},
			{ threshold: 0.25 },
		);
		io.observe(race);
	}
}

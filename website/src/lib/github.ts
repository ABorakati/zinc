// GitHub star count for the header, fetched once per Astro build with a safe null fallback when offline or rate-limited.
const REPO = "ABorakati/zinc";

let cached: Promise<number | null> | undefined;

export function getGithubStars(): Promise<number | null> {
	if (cached) return cached;
	cached = (async () => {
		try {
			const headers: Record<string, string> = {
				Accept: "application/vnd.github+json",
				"User-Agent": "zinc-website",
			};
			const token = process.env.GITHUB_TOKEN || process.env.GH_TOKEN;
			if (token) headers.Authorization = `Bearer ${token}`;
			const res = await fetch(`https://api.github.com/repos/${REPO}`, {
				headers,
				signal: AbortSignal.timeout(4000),
			});
			if (!res.ok) return null;
			const data = (await res.json()) as { stargazers_count?: unknown };
			return typeof data.stargazers_count === "number" ? data.stargazers_count : null;
		} catch {
			return null;
		}
	})();
	return cached;
}

export function formatStars(n: number): string {
	return n >= 1000 ? `${(n / 1000).toFixed(1).replace(/\.0$/, "")}k` : String(n);
}

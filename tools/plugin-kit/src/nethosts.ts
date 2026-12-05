// The manifest's `permissions.net.hosts` allowlist (plugin-api/manifest.schema.json): `scheme://host[:port]`, a leading `*.` in the
// host for subdomains, https assumed without a scheme, `*` for any PUBLIC host over https. Loopback and private destinations must
// be listed exactly (host and port). This file parses an entry, matches it to a URL and classifies private addresses, with no
// dependency on the app or the old core: the install prompt's risk tier and the plugin tools use it.

// ------------------------------------------------------------------------------------------------ names and literals

/** Lower case, no brackets, no trailing dots: the form every comparison below uses. */
export function normalizeHost(host: string): string {
	return host.trim().toLowerCase().replace(/^\[|\]$/g, "").replace(/\.+$/, "");
}

export function parseIPv4(s: string): number[] | undefined {
	const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(s);
	if (!m) return undefined;
	const out = [Number(m[1]), Number(m[2]), Number(m[3]), Number(m[4])];
	return out.every((n) => n <= 255) && !/(^|\.)0\d/.test(s) ? out : undefined;
}

/** 16 bytes, or undefined. Accepts "::" compression, a dotted IPv4 tail and a %zone (ignored). */
export function parseIPv6(input: string): number[] | undefined {
	let s = input.replace(/%.*$/, "");
	if (!s.includes(":")) return undefined;
	const dot = s.lastIndexOf(".");
	if (dot >= 0) {
		const c = s.lastIndexOf(":");
		const v4 = parseIPv4(s.slice(c + 1));
		if (!v4) return undefined;
		s = `${s.slice(0, c + 1)}${((v4[0]! << 8) | v4[1]!).toString(16)}:${((v4[2]! << 8) | v4[3]!).toString(16)}`;
	}
	const halves = s.split("::");
	if (halves.length > 2) return undefined;
	const groups = (p: string) => (p === "" ? [] : p.split(":"));
	const head = groups(halves[0]!);
	const tail = halves.length === 2 ? groups(halves[1]!) : [];
	const fill = 8 - head.length - tail.length;
	if (halves.length === 2 ? fill < 1 : fill !== 0) return undefined;
	const all = [...head, ...Array<string>(halves.length === 2 ? fill : 0).fill("0"), ...tail];
	const out: number[] = [];
	for (const g of all) {
		if (!/^[0-9a-f]{1,4}$/i.test(g)) return undefined;
		const n = parseInt(g, 16);
		out.push(n >> 8, n & 255);
	}
	return out;
}

export function isIpLiteral(host: string): boolean {
	const h = normalizeHost(host);
	return h.includes(":") || parseIPv4(h) !== undefined;
}

/** The last label looks like a number ("0.0.1", "0x7f", "2130706433"): the URL parser would read the host as an address. */
export function isNumericLike(host: string): boolean {
	return /^(\d+|0x[0-9a-f]*)$/i.test(normalizeHost(host).split(".").pop() ?? "");
}

export function isPrivateName(host: string): boolean {
	const h = normalizeHost(host);
	return h === "localhost" || h.endsWith(".localhost") || h.endsWith(".local") || h.endsWith(".internal");
}

// ------------------------------------------------------------------------------------------------ classification

function privateV4(b: number[]): boolean {
	const [a, c, d] = [b[0]!, b[1]!, b[2]!];
	return (
		a === 0 || // "this network", includes 0.0.0.0
		a === 10 ||
		a === 127 ||
		(a === 100 && c >= 64 && c <= 127) || // carrier-grade NAT
		(a === 169 && c === 254) ||
		(a === 172 && c >= 16 && c <= 31) ||
		(a === 192 && c === 168) ||
		(a === 192 && c === 0 && d === 0) || // IETF protocol assignments
		(a === 198 && (c === 18 || c === 19)) || // benchmarking
		a >= 224 // multicast, reserved, broadcast
	);
}

/** The IPv4 address an IPv6 address carries: mapped (::ffff:a.b.c.d), compatible (::a.b.c.d), SIIT, NAT64 64:ff9b::/96 and 6to4. */
export function embeddedV4(b: number[]): number[] | undefined {
	const zero = (from: number, to: number) => b.slice(from, to).every((x) => x === 0);
	if (zero(0, 10) && b[10] === 0xff && b[11] === 0xff) return b.slice(12);
	if (zero(0, 12)) return b.slice(12);
	if (zero(0, 8) && b[8] === 0xff && b[9] === 0xff && b[10] === 0 && b[11] === 0) return b.slice(12);
	if (b[0] === 0 && b[1] === 0x64 && b[2] === 0xff && b[3] === 0x9b && zero(4, 12)) return b.slice(12);
	if (b[0] === 0x20 && b[1] === 0x02) return b.slice(2, 6);
	return undefined;
}

function privateV6(b: number[]): boolean {
	const v4 = embeddedV4(b);
	if (v4) return privateV4(v4);
	if ((b[0]! & 0xfe) === 0xfc) return true; // fc00::/7 unique local
	if (b[0] === 0xfe && (b[1]! & 0x80) !== 0) return true; // fe80::/10 link-local and fec0::/10 site-local
	if (b[0] === 0xff) return true; // multicast
	if (b[0] === 0 && b[1] === 0x64 && b[2] === 0xff && b[3] === 0x9b && b[4] === 0 && b[5] === 1) return true; // 64:ff9b:1::/48 local-use NAT64
	if (b[0] === 1 && b.slice(1, 8).every((x) => x === 0)) return true; // 100::/64 discard-only
	return false;
}

/** An address literal (as DNS answers or the URL parser give it) in a non-global range. Anything that does not parse counts as private. */
export function isPrivateAddress(address: string): boolean {
	const h = normalizeHost(address);
	const v4 = parseIPv4(h);
	if (v4) return privateV4(v4);
	const v6 = parseIPv6(h);
	return v6 ? privateV6(v6) : true;
}

/** A host as written in a URL or a rule: a private name, a private address, or a number-like name that cannot be told from one. */
export function isPrivateHost(host: string): boolean {
	const h = normalizeHost(host);
	if (h.includes(":")) return isPrivateAddress(h);
	if (isPrivateName(h)) return true;
	const v4 = parseIPv4(h);
	if (v4) return privateV4(v4);
	return isNumericLike(h);
}

// ------------------------------------------------------------------------------------------------ allowlist entries

export interface ParsedHostEntry {
	scheme: "http" | "https";
	/** Lower case, no "*.", no brackets, no trailing dot; an exact entry is in the URL parser's form ("0x7f.1" is "127.0.0.1"). Empty when `any`. */
	host: string;
	port: number | undefined;
	/** The entry started with "*.": any subdomain. */
	subdomains: boolean;
	/** The entry is "*": any public host (https). */
	any: boolean;
}

export function parseHostEntry(entry: string): ParsedHostEntry {
	if (entry === "*") return { scheme: "https", host: "", port: undefined, subdomains: false, any: true };
	const m = /^(?:(https?):\/\/)?(\*\.)?([A-Za-z0-9.-]+)(?::([0-9]{1,5}))?$/.exec(entry);
	const port = m?.[4] ? Number(m[4]) : undefined;
	if (!m || (port !== undefined && (port < 1 || port > 65535))) throw new Error(`bad net host entry "${entry}"`);
	let host = normalizeHost(m[3]!);
	if (!m[2]) {
		// the same spelling the URL parser makes of the request's host, so "0x7f.1" and "2130706433" are 127.0.0.1 here too
		try {
			host = normalizeHost(new URL(`http://${host}`).hostname);
		} catch {
			throw new Error(`bad net host entry "${entry}"`);
		}
	}
	if (!host) throw new Error(`bad net host entry "${entry}"`);
	return { scheme: (m[1] as "http" | "https") ?? "https", host, port, subdomains: !!m[2], any: false };
}

/**
 * The entry can only mean a private destination, or (a wildcard) has a private or number-like suffix and so grants nothing:
 * "localhost", "10.0.0.1", "*.0.0.1", "*.internal". The risk tier of such an entry is high.
 */
export function entryIsPrivate(p: ParsedHostEntry): boolean {
	return !p.any && isPrivateHost(p.subdomains ? "x." + p.host : p.host);
}

export interface NetHostMatch {
	/** The granted entry that allows the URL. */
	entry: string;
	/** The URL's host is a loopback, private or link-local literal or name (the entry named it exactly). */
	privateHost: boolean;
}

/**
 * Static part of the `net.hosts` rule: does a granted entry allow this URL? Scheme defaults to https (http only when the entry says
 * so); the port is the entry's or the scheme's default; `*.` matches subdomains (not the bare domain, never an address, never a
 * private name, and an entry whose suffix is a private name or number-like grants nothing); "*" matches any public host over https
 * only; a private destination needs an entry that names that host and port exactly. DNS and redirects are checked by the caller.
 */
export function matchNetHost(entries: readonly string[], input: string | URL): NetHostMatch | undefined {
	let u: URL;
	try {
		u = typeof input === "string" ? new URL(input) : input;
	} catch {
		return undefined;
	}
	if (u.protocol !== "https:" && u.protocol !== "http:") return undefined;
	const scheme = u.protocol === "https:" ? "https" : "http";
	const defaultPort = scheme === "https" ? 443 : 80;
	const port = u.port ? Number(u.port) : defaultPort;
	const host = normalizeHost(u.hostname);
	const priv = isPrivateHost(host);
	for (const entry of entries) {
		let p: ParsedHostEntry;
		try {
			p = parseHostEntry(entry);
		} catch {
			continue;
		}
		if (p.any) {
			if (scheme === "https" && !priv) return { entry, privateHost: false };
			continue;
		}
		if (p.scheme !== scheme || (p.port ?? (p.scheme === "https" ? 443 : 80)) !== port) continue;
		if (p.subdomains) {
			if (!priv && !isIpLiteral(host) && !entryIsPrivate(p) && host.endsWith("." + p.host)) return { entry, privateHost: false };
		} else if (host === p.host) return { entry, privateHost: priv };
	}
	return undefined;
}

/** Does the allowlist let the plugin reach `url`? */
export function netHostAllowed(hosts: readonly string[], url: URL): boolean {
	return matchNetHost(hosts, url) !== undefined;
}

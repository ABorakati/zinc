// Globals a QuickJS guest lacks or cannot use. build.ts prepends this file to every JS plugin (the `export` keywords are stripped
// and a call to installPrelude() with the `timers` and `log` imports is added); tests call it on a sandbox object.
//
// QuickJS in componentize-qjs has no clock: Date.now(), new Date() and performance.now() end in `wasm unreachable`, and the guest has
// no console, setTimeout, TextEncoder, URL, URLSearchParams or structuredClone. Nothing here runs a Date/clock call at install time
// (the wizer snapshot is taken after top-level code, and a clock call there would be frozen). Each polyfill is skipped when the global
// is already usable.

export function installPrelude(g, host) {
	const { timers, log } = host;
	const now = () => Number(timers.now());

	// ---- Date: argument-less construction, Date() and Date.now() read timers.now() ----
	// A Proxy keeps `instanceof`, subclassing, Date.parse/UTC, name and length of the real constructor.
	const NativeDate = g.Date;
	if (!NativeDate.__zinc) {
		const ZDate = new Proxy(NativeDate, {
			construct: (t, args, nt) => Reflect.construct(t, args.length === 0 ? [now()] : args, nt),
			apply: (t) => new t(now()).toString(),
			get: (t, p, r) => (p === "now" ? now : p === "__zinc" ? true : Reflect.get(t, p, r)),
		});
		NativeDate.prototype.constructor = ZDate;
		g.Date = ZDate;
	}

	// ---- performance.now(): monotonic clock, ms since first use ----
	let t0;
	const perfNow = () => {
		const t = Number(timers.monotonicMs());
		return t - (t0 ??= t);
	};
	const perf = g.performance ?? {};
	try {
		Object.defineProperty(perf, "now", { value: perfNow, writable: true, configurable: true }); // `now` is read-only in QuickJS
		if (perf.timeOrigin === undefined) Object.defineProperty(perf, "timeOrigin", { get: () => now() - perfNow(), configurable: true });
		g.performance = perf;
	} catch {
		// not configurable: put a replacement object on the global
		Object.defineProperty(g, "performance", { value: { now: perfNow, get timeOrigin() { return now() - perfNow(); } }, writable: true, configurable: true });
	}

	// ---- console ----
	if (typeof g.console === "undefined") {
		const fmt = (a) => {
			if (typeof a === "string") return a;
			if (a instanceof Error) return a.stack ? `${a.name}: ${a.message}\n${a.stack}` : String(a);
			if (a && typeof a === "object") {
				try { return JSON.stringify(a, (_, v) => (typeof v === "bigint" ? `${v}n` : v)); } catch { return String(a); }
			}
			return String(a);
		};
		const out = (level) => (...a) => {
			try { log.write(level, a.map(fmt).join(" ")); } catch {}
		};
		g.console = {
			log: out("info"), info: out("info"), warn: out("warn"), error: out("error"), debug: out("debug"), trace: out("debug"),
			assert: (c, ...a) => { if (!c) out("error")("Assertion failed:", ...a); },
		};
	}

	// ---- setTimeout / setInterval over timers.set-timeout / set-interval; definePlugin routes events.on-timer to __zincTimerFire ----
	if (typeof g.setTimeout === "undefined") {
		const live = new Map(); // host timer id -> { fn, args }
		const delay = (ms) => { ms = Math.floor(Number(ms)); return ms > 0 ? Math.min(ms, 0xffffffff) : 0; };
		g.setTimeout = (fn, ms, ...args) => { const id = timers.setTimeout(delay(ms)); live.set(id, { fn, args }); return id; };
		g.setInterval = (fn, ms, ...args) => { const id = timers.setInterval(delay(ms)); live.set(id, { fn, args }); return id; };
		g.clearTimeout = g.clearInterval = (id) => { if (live.delete(id)) timers.clear(id); };
		Object.defineProperty(g, "__zincTimerFire", {
			value: (id, kind) => {
				const t = live.get(id);
				if (!t) return false;
				if (kind !== "interval") live.delete(id);
				try { t.fn(...t.args); } catch (e) { g.console.error("timer callback threw:", e); }
				return true;
			},
		});
	}

	// ---- TextEncoder / TextDecoder (UTF-8 only) ----
	if (typeof g.TextEncoder === "undefined") {
		g.TextEncoder = class TextEncoder {
			get encoding() { return "utf-8"; }
			encode(s = "") {
				s = String(s);
				const b = [];
				for (let i = 0; i < s.length; i++) {
					let c = s.charCodeAt(i);
					if (c >= 0xd800 && c < 0xdc00 && i + 1 < s.length && (s.charCodeAt(i + 1) & 0xfc00) === 0xdc00) c = 0x10000 + ((c - 0xd800) << 10) + (s.charCodeAt(++i) - 0xdc00);
					else if (c >= 0xd800 && c < 0xe000) c = 0xfffd; // lone surrogate
					if (c < 0x80) b.push(c);
					else if (c < 0x800) b.push(0xc0 | (c >> 6), 0x80 | (c & 63));
					else if (c < 0x10000) b.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
					else b.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
				}
				return Uint8Array.from(b);
			}
			encodeInto(s, dest) {
				const b = this.encode(s);
				const n = Math.min(b.length, dest.length);
				let k = n;
				while (k > 0 && k < b.length && (b[k] & 0xc0) === 0x80) k--; // do not cut a character
				dest.set(b.subarray(0, k));
				return { read: new TextDecoder().decode(b.subarray(0, k)).length, written: k };
			}
		};
	}
	if (typeof g.TextDecoder === "undefined") {
		g.TextDecoder = class TextDecoder {
			constructor(label = "utf-8", opts = {}) {
				const l = String(label).toLowerCase();
				if (l !== "utf-8" && l !== "utf8") throw new RangeError(`TextDecoder: only utf-8 is supported, not ${label}`);
				this.fatal = !!opts.fatal;
				this.ignoreBOM = !!opts.ignoreBOM;
			}
			get encoding() { return "utf-8"; }
			decode(input) {
				if (input === undefined) return "";
				const u = ArrayBuffer.isView(input) ? new Uint8Array(input.buffer, input.byteOffset, input.byteLength) : new Uint8Array(input);
				let i = 0, out = "";
				if (!this.ignoreBOM && u[0] === 0xef && u[1] === 0xbb && u[2] === 0xbf) i = 3;
				const bad = () => { if (this.fatal) throw new TypeError("The encoded data was not valid utf-8"); out += "�"; };
				while (i < u.length) {
					const c = u[i];
					const n = c < 0x80 ? 0 : c >= 0xc2 && c < 0xe0 ? 1 : c >= 0xe0 && c < 0xf0 ? 2 : c >= 0xf0 && c < 0xf5 ? 3 : -1;
					if (n < 0) { bad(); i++; continue; }
					let cp = n === 0 ? c : c & (0x3f >> n), j = 1;
					for (; j <= n; j++) {
						const d = u[i + j];
						// the second byte of E0, ED, F0, F4 has a narrower range (no overlongs, surrogates or > U+10FFFF)
						const lo = j === 1 ? (c === 0xe0 ? 0xa0 : c === 0xf0 ? 0x90 : 0x80) : 0x80;
						const hi = j === 1 ? (c === 0xed ? 0x9f : c === 0xf4 ? 0x8f : 0xbf) : 0xbf;
						if (d === undefined || d < lo || d > hi) break;
						cp = (cp << 6) | (d & 63);
					}
					if (j <= n) { bad(); i += j; continue; } // one U+FFFD for the maximal invalid prefix
					out += String.fromCodePoint(cp);
					i += n + 1;
				}
				return out;
			}
		};
	}

	// ---- URLSearchParams / URL ----
	const uspState = new WeakMap();
	const hexVal = (b) => (b >= 0x30 && b <= 0x39 ? b - 0x30 : b >= 0x41 && b <= 0x46 ? b - 0x37 : b >= 0x61 && b <= 0x66 ? b - 0x57 : -1);
	const formEncode = (s) => {
		const bytes = new g.TextEncoder().encode(String(s));
		let out = "";
		for (let i = 0; i < bytes.length; i++) {
			const b = bytes[i];
			if (b === 0x20) out += "+";
			else if ((b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5a) || (b >= 0x61 && b <= 0x7a) || b === 0x2a || b === 0x2d || b === 0x2e || b === 0x5f) {
				out += String.fromCharCode(b);
			} else {
				out += "%" + (b < 16 ? "0" : "") + b.toString(16).toUpperCase();
			}
		}
		return out;
	};
	const formDecode = (s) => {
		const raw = new g.TextEncoder().encode(String(s).replace(/\+/g, " "));
		const out = [];
		for (let i = 0; i < raw.length; i++) {
			if (raw[i] === 0x25 && i + 2 < raw.length) {
				const hi = hexVal(raw[i + 1]), lo = hexVal(raw[i + 2]);
				if (hi >= 0 && lo >= 0) {
					out.push((hi << 4) | lo);
					i += 2;
					continue;
				}
			}
			out.push(raw[i]);
		}
		return new g.TextDecoder("utf-8", { ignoreBOM: true }).decode(Uint8Array.from(out));
	};
	const parseQuery = (input) => {
		const list = [];
		const s = input.startsWith("?") ? input.slice(1) : input;
		if (!s) return list;
		for (const part of s.split("&")) {
			if (!part) continue;
			const eq = part.indexOf("=");
			if (eq === -1) list.push([formDecode(part), ""]);
			else list.push([formDecode(part.slice(0, eq)), formDecode(part.slice(eq + 1))]);
		}
		return list;
	};

	if (typeof g.URLSearchParams === "undefined") {
		g.URLSearchParams = class URLSearchParams {
			constructor(init) {
				const list = [];
				if (init !== undefined) {
					if (typeof init === "string") {
						list.push(...parseQuery(init));
					} else if (init && typeof init === "object") {
						if (typeof init[Symbol.iterator] === "function") {
							for (const pair of init) {
								if (!pair || typeof pair !== "object" || typeof pair[Symbol.iterator] !== "function") {
									throw new TypeError("URLSearchParams: iterable entry must be a [name, value] pair");
								}
								const arr = Array.from(pair);
								if (arr.length !== 2) throw new TypeError("URLSearchParams: each pair must have length 2");
								list.push([String(arr[0]), String(arr[1])]);
							}
						} else {
							for (const k of Object.keys(init)) list.push([String(k), String(init[k])]);
						}
					} else {
						list.push(...parseQuery(String(init)));
					}
				}
				uspState.set(this, { list, onChange: null });
			}
			get size() { return uspState.get(this).list.length; }
			append(name, value) {
				const st = uspState.get(this);
				st.list.push([String(name), String(value)]);
				st.onChange?.();
			}
			delete(name, value) {
				const st = uspState.get(this);
				const k = String(name);
				const hasVal = value !== undefined;
				const v = hasVal ? String(value) : "";
				st.list = st.list.filter(([ek, ev]) => !(ek === k && (!hasVal || ev === v)));
				st.onChange?.();
			}
			get(name) {
				const k = String(name);
				for (const [ek, ev] of uspState.get(this).list) if (ek === k) return ev;
				return null;
			}
			getAll(name) {
				const k = String(name);
				const out = [];
				for (const [ek, ev] of uspState.get(this).list) if (ek === k) out.push(ev);
				return out;
			}
			has(name, value) {
				const k = String(name);
				const hasVal = value !== undefined;
				const v = hasVal ? String(value) : "";
				for (const [ek, ev] of uspState.get(this).list) if (ek === k && (!hasVal || ev === v)) return true;
				return false;
			}
			set(name, value) {
				const st = uspState.get(this);
				const k = String(name), v = String(value);
				let placed = false;
				const next = [];
				for (const entry of st.list) {
					if (entry[0] === k) {
						if (!placed) { next.push([k, v]); placed = true; }
					} else {
						next.push(entry);
					}
				}
				if (!placed) next.push([k, v]);
				st.list = next;
				st.onChange?.();
			}
			sort() {
				const st = uspState.get(this);
				st.list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
				st.onChange?.();
			}
			toString() {
				return uspState.get(this).list.map(([k, v]) => `${formEncode(k)}=${formEncode(v)}`).join("&");
			}
			*entries() { for (const [k, v] of uspState.get(this).list) yield [k, v]; }
			*keys() { for (const [k] of uspState.get(this).list) yield k; }
			*values() { for (const [, v] of uspState.get(this).list) yield v; }
			forEach(cb, thisArg) { for (const [k, v] of uspState.get(this).list) cb.call(thisArg, v, k, this); }
			[Symbol.iterator]() { return this.entries(); }
			get [Symbol.toStringTag]() { return "URLSearchParams"; }
		};
	}

	if (typeof g.URL === "undefined") {
		const SPECIAL_PORTS = { "http:": "80", "https:": "443", "ws:": "80", "wss:": "443", "ftp:": "21", "file:": "" };
		const isSpecial = (proto) => Object.prototype.hasOwnProperty.call(SPECIAL_PORTS, proto);
		const urlState = new WeakMap();
		const cleanInput = (s) => String(s).replace(/^[\u0000-\u0020]+|[\u0000-\u0020]+$/g, "").replace(/[\t\n\r]/g, "");
		const normalizePath = (p) => {
			if (!p) return "";
			const leading = p.startsWith("/");
			const parts = (leading ? p.slice(1) : p).split("/");
			const out = [];
			for (let i = 0; i < parts.length; i++) {
				const seg = parts[i];
				const last = i === parts.length - 1;
				if (seg === ".") {
					if (last) out.push("");
				} else if (seg === "..") {
					if (out.length > 0) out.pop();
					if (last) out.push("");
				} else {
					out.push(seg);
				}
			}
			return (leading ? "/" : "") + out.join("/");
		};
		const splitQueryHash = (rest) => {
			let hash = "", search = "", path = rest;
			const h = path.indexOf("#");
			if (h !== -1) { hash = path.slice(h); path = path.slice(0, h); }
			const q = path.indexOf("?");
			if (q !== -1) { search = path.slice(q); path = path.slice(0, q); }
			return { path, search: search === "?" ? "" : search, hash: hash === "#" ? "" : hash };
		};
		const parsePort = (raw, proto) => {
			if (raw === "") return "";
			if (!/^\d+$/.test(raw)) throw new TypeError(`Invalid URL: invalid port "${raw}"`);
			const n = Number(raw);
			if (n > 65535) throw new TypeError(`Invalid URL: port out of range "${raw}"`);
			if (proto === "file:") throw new TypeError("Invalid URL: file URL cannot have a port");
			const norm = String(n);
			return SPECIAL_PORTS[proto] === norm ? "" : norm;
		};
		const parseAuthority = (auth, proto) => {
			let username = "", password = "", hostport = auth;
			const at = auth.lastIndexOf("@");
			if (at !== -1) {
				const userinfo = auth.slice(0, at);
				hostport = auth.slice(at + 1);
				const colon = userinfo.indexOf(":");
				if (colon !== -1) { username = userinfo.slice(0, colon); password = userinfo.slice(colon + 1); }
				else { username = userinfo; }
			}
			let hostname = "", port = "";
			if (hostport.startsWith("[")) {
				const rb = hostport.indexOf("]");
				if (rb === -1) throw new TypeError("Invalid URL: unterminated IPv6 host");
				hostname = hostport.slice(0, rb + 1).toLowerCase();
				const after = hostport.slice(rb + 1);
				if (after !== "") {
					if (!after.startsWith(":")) throw new TypeError("Invalid URL: unexpected characters after IPv6 host");
					port = parsePort(after.slice(1), proto);
				}
			} else {
				const colon = hostport.lastIndexOf(":");
				if (colon !== -1) { hostname = hostport.slice(0, colon); port = parsePort(hostport.slice(colon + 1), proto); }
				else { hostname = hostport; }
				if (/[\u0000-\u0020/?#\\[\]:<>"]/.test(hostname)) throw new TypeError(`Invalid URL: invalid host "${hostname}"`);
				hostname = hostname.toLowerCase();
			}
			if (isSpecial(proto) && proto !== "file:" && !hostname) throw new TypeError("Invalid URL: missing host");
			return { username, password, hostname, port };
		};
		const parseURL = (rawInput, rawBase) => {
			const input = cleanInput(rawInput);
			const base = rawBase !== undefined ? (rawBase instanceof g.URL ? urlState.get(rawBase) : parseURL(rawBase)) : null;
			const schemeMatch = input.match(/^([A-Za-z][A-Za-z0-9+.-]*):(.*)$/);
			if (schemeMatch) {
				const protocol = schemeMatch[1].toLowerCase() + ":";
				let rest = schemeMatch[2];
				const special = isSpecial(protocol);
				if (special) {
					const slashed = rest.replace(/^[/\\]{2}/, "//");
					if (!slashed.startsWith("//") && protocol !== "file:") {
						if (base && base.protocol === protocol) {
							const auth = (base.username || base.password ? `${base.username}${base.password ? ":" + base.password : ""}@` : "") + (base.port ? `${base.hostname}:${base.port}` : base.hostname);
							return parseURL(rest, `${base.protocol}//${auth}${base.pathname}${base.search}`);
						}
						throw new TypeError(`Invalid URL: ${rawInput}`);
					}
					let authRaw = "", tailRaw = "";
					if (slashed.startsWith("//")) {
						const afterSlashes = slashed.slice(2);
						const delim = afterSlashes.search(/[/\\?#]/);
						authRaw = delim === -1 ? afterSlashes : afterSlashes.slice(0, delim);
						tailRaw = delim === -1 ? "" : afterSlashes.slice(delim);
					} else {
						// file:/path or file:path
						tailRaw = "/" + slashed.replace(/^[/\\]+/, "");
					}
					const { username, password, hostname, port } = parseAuthority(authRaw, protocol);
					const { path, search, hash } = splitQueryHash(tailRaw);
					const norm = normalizePath((path || "/").replace(/\\/g, "/"));
					return { protocol, hasAuthority: true, username, password, hostname, port, pathname: norm || "/", search, hash };
				}
				if (rest.startsWith("//")) {
					const afterSlashes = rest.slice(2);
					const delim = afterSlashes.search(/[/?#]/);
					const authRaw = delim === -1 ? afterSlashes : afterSlashes.slice(0, delim);
					const tailRaw = delim === -1 ? "" : afterSlashes.slice(delim);
					const { username, password, hostname, port } = parseAuthority(authRaw, protocol);
					const { path, search, hash } = splitQueryHash(tailRaw);
					return { protocol, hasAuthority: true, username, password, hostname, port, pathname: normalizePath(path), search, hash };
				}
				const { path, search, hash } = splitQueryHash(rest);
				return { protocol, hasAuthority: false, username: "", password: "", hostname: "", port: "", pathname: path, search, hash };
			}
			// Relative reference: requires a valid base URL
			if (!base) throw new TypeError(`Invalid URL: ${rawInput}`);
			if (input === "") {
				return { ...base, hash: "" };
			}
			if (input.startsWith("#")) {
				const h = input === "#" ? "" : input;
				return { ...base, hash: h };
			}
			if (input.startsWith("?")) {
				const { search, hash } = splitQueryHash(input);
				return { ...base, search, hash };
			}
			if (input.startsWith("//") || (isSpecial(base.protocol) && input.startsWith("\\\\"))) {
				return parseURL(base.protocol + "//" + input.slice(2));
			}
			if (!base.hasAuthority) throw new TypeError(`Invalid URL: cannot resolve relative URL against opaque base`);
			const special = isSpecial(base.protocol);
			const { path: rawPath, search, hash } = splitQueryHash(input);
			const relPath = special ? rawPath.replace(/\\/g, "/") : rawPath;
			let combined;
			if (relPath.startsWith("/")) {
				combined = relPath;
			} else {
				const slash = base.pathname.lastIndexOf("/");
				const dir = slash === -1 ? "/" : base.pathname.slice(0, slash + 1);
				combined = dir + relPath;
			}
			const pathname = normalizePath(combined) || (special ? "/" : "");
			return { protocol: base.protocol, hasAuthority: base.hasAuthority, username: base.username, password: base.password, hostname: base.hostname, port: base.port, pathname, search, hash };
		};
		const syncParamsFromSearch = (params, search) => {
			const pst = uspState.get(params);
			if (pst) {
				pst.list = parseQuery(search);
			} else {
				for (const k of Array.from(params.keys())) params.delete(k);
				for (const [k, v] of parseQuery(search)) params.append(k, v);
			}
		};

		g.URL = class URL {
			constructor(input, base) {
				if (arguments.length === 0) throw new TypeError("URL constructor requires at least 1 argument");
				const st = parseURL(input, base);
				const params = new g.URLSearchParams(st.search);
				const pst = uspState.get(params);
				if (pst) {
					pst.onChange = () => {
						const q = params.toString();
						st.search = q ? "?" + q : "";
					};
				}
				st.params = params;
				urlState.set(this, st);
			}
			static canParse(input, base) {
				if (arguments.length === 0) return false;
				try { new g.URL(input, base); return true; } catch { return false; }
			}
			get href() {
				const st = urlState.get(this);
				let out = st.protocol;
				if (st.hasAuthority) {
					out += "//";
					if (st.username || st.password) out += st.username + (st.password ? ":" + st.password : "") + "@";
					out += st.port ? `${st.hostname}:${st.port}` : st.hostname;
				}
				return out + st.pathname + st.search + st.hash;
			}
			set href(v) {
				const next = parseURL(v);
				const st = urlState.get(this);
				Object.assign(st, next);
				syncParamsFromSearch(st.params, st.search);
			}
			get origin() {
				const st = urlState.get(this);
				if (isSpecial(st.protocol) && st.protocol !== "file:") {
					return `${st.protocol}//${st.port ? `${st.hostname}:${st.port}` : st.hostname}`;
				}
				return "null";
			}
			get protocol() { return urlState.get(this).protocol; }
			set protocol(v) {
				const m = String(v).match(/^([A-Za-z][A-Za-z0-9+.-]*):?/);
				if (!m) return;
				const st = urlState.get(this);
				const next = m[1].toLowerCase() + ":";
				if (isSpecial(st.protocol) !== isSpecial(next)) return;
				st.protocol = next;
				if (SPECIAL_PORTS[next] === st.port) st.port = "";
			}
			get username() { return urlState.get(this).username; }
			set username(v) { const st = urlState.get(this); if (st.hasAuthority) st.username = String(v); }
			get password() { return urlState.get(this).password; }
			set password(v) { const st = urlState.get(this); if (st.hasAuthority) st.password = String(v); }
			get host() { const st = urlState.get(this); return st.port ? `${st.hostname}:${st.port}` : st.hostname; }
			set host(v) {
				const st = urlState.get(this);
				const raw = String(v);
				if (!st.hasAuthority || raw.includes("@")) return;
				try {
					const parsed = parseAuthority(raw, st.protocol);
					st.hostname = parsed.hostname;
					st.port = parsed.port;
				} catch {}
			}
			get hostname() { return urlState.get(this).hostname; }
			set hostname(v) {
				const st = urlState.get(this);
				const raw = String(v);
				if (!st.hasAuthority || raw.includes("@")) return;
				if (!raw.startsWith("[") && raw.includes(":")) return;
				try {
					const parsed = parseAuthority(raw, st.protocol);
					if (parsed.port === "") st.hostname = parsed.hostname;
				} catch {}
			}
			get port() { return urlState.get(this).port; }
			set port(v) {
				const st = urlState.get(this);
				if (!st.hasAuthority || st.protocol === "file:") return;
				try { st.port = parsePort(String(v), st.protocol); } catch {}
			}
			get pathname() { return urlState.get(this).pathname; }
			set pathname(v) {
				const st = urlState.get(this);
				if (!st.hasAuthority) return;
				const raw = String(v);
				const special = isSpecial(st.protocol);
				const p = special ? (raw.startsWith("/") ? raw : "/" + raw).replace(/\\/g, "/") : raw;
				st.pathname = normalizePath(p) || (special ? "/" : "");
			}
			get search() { return urlState.get(this).search; }
			set search(v) {
				const st = urlState.get(this);
				const s = String(v);
				st.search = !s || s === "?" ? "" : s.startsWith("?") ? s : "?" + s;
				syncParamsFromSearch(st.params, st.search);
			}
			get searchParams() { return urlState.get(this).params; }
			get hash() { return urlState.get(this).hash; }
			set hash(v) {
				const st = urlState.get(this);
				const s = String(v);
				st.hash = !s || s === "#" ? "" : s.startsWith("#") ? s : "#" + s;
			}
			toString() { return this.href; }
			toJSON() { return this.href; }
			get [Symbol.toStringTag]() { return "URL"; }
		};
	}

	// ---- structuredClone ----
	if (typeof g.structuredClone === "undefined") {
		const dataCloneError = (msg) => {
			const e = new Error(msg);
			e.name = "DataCloneError";
			return e;
		};
		g.structuredClone = function structuredClone(value) {
			const seen = new Map();
			const clone = (v) => {
				if (v === null || (typeof v !== "object" && typeof v !== "function")) {
					if (typeof v === "symbol") throw dataCloneError("Symbol value cannot be cloned");
					return v;
				}
				if (typeof v === "function") throw dataCloneError("Function cannot be cloned");
				if (seen.has(v)) return seen.get(v);
				if (v instanceof WeakMap || v instanceof WeakSet || v instanceof Promise) {
					throw dataCloneError(`${v.constructor?.name ?? "Object"} cannot be cloned`);
				}
				if (v instanceof g.Date || v instanceof Date) {
					const c = new g.Date(v.getTime());
					seen.set(v, c);
					return c;
				}
				if (v instanceof RegExp) {
					const c = new RegExp(v.source, v.flags);
					seen.set(v, c);
					return c;
				}
				if (v instanceof ArrayBuffer) {
					const c = v.slice(0);
					seen.set(v, c);
					return c;
				}
				if (ArrayBuffer.isView(v)) {
					const buf = clone(v.buffer);
					const c = v instanceof DataView
						? new DataView(buf, v.byteOffset, v.byteLength)
						: new v.constructor(buf, v.byteOffset, v.length);
					seen.set(v, c);
					return c;
				}
				if (v instanceof Map) {
					const c = new Map();
					seen.set(v, c);
					for (const [k, val] of v) c.set(clone(k), clone(val));
					return c;
				}
				if (v instanceof Set) {
					const c = new Set();
					seen.set(v, c);
					for (const val of v) c.add(clone(val));
					return c;
				}
				if (v instanceof Error) {
					let c;
					if (typeof AggregateError === "function" && v instanceof AggregateError) {
						c = new AggregateError([], v.message);
						seen.set(v, c);
						c.errors = clone(v.errors);
					} else {
						const Ctor = v instanceof TypeError ? TypeError
							: v instanceof RangeError ? RangeError
							: v instanceof ReferenceError ? ReferenceError
							: v instanceof SyntaxError ? SyntaxError
							: v instanceof URIError ? URIError
							: v instanceof EvalError ? EvalError
							: Error;
						c = new Ctor(v.message);
						seen.set(v, c);
					}
					if (v.name && v.name !== c.name) c.name = String(v.name);
					if (typeof v.stack === "string") c.stack = v.stack;
					if ("cause" in v) c.cause = clone(v.cause);
					return c;
				}
				if (v instanceof Boolean) { const c = new Boolean(v.valueOf()); seen.set(v, c); return c; }
				if (v instanceof Number) { const c = new Number(v.valueOf()); seen.set(v, c); return c; }
				if (v instanceof String) { const c = new String(v.valueOf()); seen.set(v, c); return c; }
				if (Array.isArray(v)) {
					const c = new Array(v.length);
					seen.set(v, c);
					for (const k of Object.keys(v)) c[k] = clone(v[k]);
					return c;
				}
				const c = Object.getPrototypeOf(v) === null ? Object.create(null) : {};
				seen.set(v, c);
				for (const k of Object.keys(v)) c[k] = clone(v[k]);
				return c;
			};
			return clone(value);
		};
	}
}

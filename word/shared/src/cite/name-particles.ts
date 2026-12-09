// Clean-room CSL 1.0.2 name-particle and suffix parser for Word add-ins.
// Matches Zinc's Rust implementation in gpui-rs/crates/zn-cite-runtime/src/csl_convert.rs.

export type ParsedName = {
	family: string;
	given: string;
	suffix?: string;
	"comma-suffix"?: boolean;
	"non-dropping-particle"?: string;
	"dropping-particle"?: string;
	"comma-dropping-particle"?: string;
};

const LINE_BREAK_RE = /[\n\r\u2028\u2029]/;
const UNICODE_WS_RE = /^[\t\n\v\f\r \u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000\ufeff]$/;

function isUnicodeWs(ch: string): boolean {
	return UNICODE_WS_RE.test(ch);
}

function isLineBreak(ch: string): boolean {
	return ch === "\n" || ch === "\r" || ch === "\u2028" || ch === "\u2029";
}

function isParticleLeadIgnorable(ch: string): boolean {
	return ch === "-" || ch === "'" || ch === "\u02bb" || ch === "\u2019" || isUnicodeWs(ch);
}

function hasDistinctUppercase(ch: string): boolean {
	return ch.toUpperCase() !== ch;
}

function isLowercaseParticle(chunk: string): boolean {
	if (!LINE_BREAK_RE.test(chunk)) {
		for (const ch of chunk) {
			if (!isParticleLeadIgnorable(ch)) return hasDistinctUppercase(ch);
		}
		return false;
	}

	let afterLastLb = 0;
	for (let i = 0; i < chunk.length; i++) {
		if (isLineBreak(chunk[i]!)) afterLastLb = i + 1;
	}

	if (afterLastLb < chunk.length) {
		let allIgnorable = true;
		for (const ch of chunk.slice(0, afterLastLb)) {
			if (!isParticleLeadIgnorable(ch)) {
				allIgnorable = false;
				break;
			}
		}
		if (allIgnorable) {
			for (const ch of chunk.slice(afterLastLb)) {
				if (!isParticleLeadIgnorable(ch)) return hasDistinctUppercase(ch);
			}
			return false;
		}
	}

	for (const ch of chunk) {
		if (hasDistinctUppercase(ch)) return true;
	}
	return false;
}

function familyRemainderStart(s: string, afterSep: number): number | undefined {
	if (afterSep >= s.length) return undefined;
	let pos = afterSep;
	while (pos < s.length && s[pos] === " ") pos++;
	if (pos >= s.length) pos = s.length - 1;
	if (LINE_BREAK_RE.test(s.slice(pos))) return undefined;
	return pos;
}

function nextFamilyParticleEnd(s: string): number | undefined {
	if (s.length < 2 || s[0] === " ") return undefined;
	const firstCp = s.codePointAt(0)!;
	const firstLen = firstCp > 0xffff ? 2 : 1;
	if (firstLen >= s.length) return undefined;

	const firstSp = s.indexOf(" ");
	const limit = firstSp === -1 ? s.length : firstSp;

	if (firstSp !== -1) {
		const rest = familyRemainderStart(s, firstSp + 1);
		if (rest !== undefined) return rest;
		if (firstSp + 1 < s.length && LINE_BREAK_RE.test(s.slice(firstSp + 1))) return undefined;
	}

	for (let i = limit - 1; i >= firstLen; i--) {
		const ch = s[i]!;
		if (ch === "-" || ch === "'" || ch === "\u02bb" || ch === "\u2019") {
			const rest = familyRemainderStart(s, i + 1);
			if (rest !== undefined) return rest;
		}
	}
	return undefined;
}

function splitFamilyParticles(family: string): [string, string] {
	let offset = 0;
	while (offset < family.length) {
		const step = nextFamilyParticleEnd(family.slice(offset));
		if (step === undefined) break;
		const candidate = family.slice(offset, offset + step);
		if (!isLowercaseParticle(candidate)) break;
		offset += step;
	}
	return [family.slice(0, offset), family.slice(offset)];
}

function nextGivenParticleStart(s: string): number | undefined {
	if (s.length === 0 || s[s.length - 1] === " ") return undefined;
	const lastSp = s.lastIndexOf(" ");
	if (lastSp === -1) return undefined;

	let cut = lastSp;
	while (cut > 0 && s[cut - 1] === " ") cut--;
	if (cut === 0) {
		if (lastSp === 0) return undefined;
		cut = 1;
	}
	return LINE_BREAK_RE.test(s.slice(0, cut)) ? undefined : cut;
}

function splitGivenParticles(given: string): [string, string] {
	let end = given.length;
	while (end > 0) {
		const cut = nextGivenParticleStart(given.slice(0, end));
		if (cut === undefined) break;
		const candidate = given.slice(cut, end);
		if (!isLowercaseParticle(candidate)) break;
		end = cut;
	}
	return [given.slice(0, end), given.slice(end)];
}

function trimNonDroppingParticle(raw: string): string {
	const trimmed = raw.trim();
	const last = trimmed[trimmed.length - 1];
	const keepSpace = raw.endsWith(" ") && (last === "'" || last === "\u2019");
	return keepSpace ? `${trimmed} ` : trimmed;
}

function isEtAlSuffix(s: string): boolean {
	return s.replace(/\./g, "") === "et al";
}

/** Splits CSL 1.0.2 name particles and comma-delimited suffixes out of `family` and `given`, in place. */
export function parseParticles(nameObj: ParsedName): void {
	const family = nameObj.family ?? "";
	const given = nameObj.given ?? "";

	const [familyPrefix, familyTail] = splitFamilyParticles(family);
	const nonDropping = familyPrefix ? trimNonDroppingParticle(familyPrefix) : "";

	let givenBeforeComma = given;
	let suffix: string | undefined;
	let commaSuffix = false;
	let droppingEtAl: string | undefined;

	const comma = given.indexOf(",");
	if (comma !== -1) {
		givenBeforeComma = given.slice(0, comma).trimEnd();
		const afterComma = given.slice(comma + 1);
		let bangs = 0;
		while (bangs < afterComma.length && afterComma[bangs] === "!") bangs++;
		const possibleSuffix = afterComma.slice(bangs).trimStart();
		if (isEtAlSuffix(possibleSuffix)) {
			droppingEtAl = possibleSuffix;
		} else {
			commaSuffix = bangs === 1;
			suffix = possibleSuffix;
		}
	}

	const [givenHead, givenParticles] = splitGivenParticles(givenBeforeComma);
	const dropping = givenParticles.trim();

	nameObj.family = familyTail;
	nameObj.given = givenHead;

	if (nonDropping) nameObj["non-dropping-particle"] = nonDropping;
	else delete nameObj["non-dropping-particle"];

	if (suffix !== undefined) {
		nameObj.suffix = suffix;
		if (commaSuffix) nameObj["comma-suffix"] = true;
		else delete nameObj["comma-suffix"];
	} else {
		delete nameObj.suffix;
		delete nameObj["comma-suffix"];
	}

	if (droppingEtAl !== undefined) {
		nameObj["dropping-particle"] = droppingEtAl;
		nameObj["comma-dropping-particle"] = ",";
	} else if (dropping) {
		nameObj["dropping-particle"] = dropping;
		delete nameObj["comma-dropping-particle"];
	} else {
		delete nameObj["dropping-particle"];
		delete nameObj["comma-dropping-particle"];
	}
}

// Name-particle parsing, ported from Zotero.Utilities.Item.parseParticles (zotero/utilities, utilities_item.js), which is
// itself a port of citeproc-js splitParticles/parseSuffix. Zotero turns citeproc-js `parse_names` off and parses names here
// instead (itemToCSLJSON), so every engine fed by zotero-next must receive names parsed the same way.
// The Rust twin is gpui-rs/crates/zn-cite-runtime/src/csl_convert.rs (`parse_particles`); keep the two in step.
//
// Copyright (c) 2009-2019 Frank Bennett (citeproc-js), used under CPAL / AGPL as Zotero does.

export type ParsedName = {
	family: string;
	given: string;
	suffix?: string;
	"comma-suffix"?: boolean;
	"non-dropping-particle"?: string;
	"dropping-particle"?: string;
	"comma-dropping-particle"?: string;
};

const PARTICLE_GIVEN_REGEXP = /^([^ ]+(?:\u02bb |\u2019 | |' ) *)(.+)$/;
const PARTICLE_FAMILY_REGEXP = /^([^ ]+(?:-|\u02bb|\u2019| |') *)(.+)$/;

function splitParticles(nameValue: string, firstNameFlag?: boolean): [boolean, string, string[]] {
	let origNameValue = nameValue;
	const particleList: string[] = [];
	let hasParticle = false;
	let rex: RegExp;
	if (firstNameFlag) {
		nameValue = nameValue.split("").reverse().join("");
		rex = PARTICLE_GIVEN_REGEXP;
	} else {
		rex = PARTICLE_FAMILY_REGEXP;
	}
	let m = nameValue.match(rex);
	while (m) {
		const m1 = firstNameFlag ? m[1]!.split("").reverse().join("") : m[1]!;
		const firstChar = m1.replace(/^[-'\u02bb\u2019\s]*(.).*$/, "$1");
		hasParticle = firstChar.toUpperCase() !== firstChar;
		if (!hasParticle) break;
		if (firstNameFlag) {
			particleList.push(origNameValue.slice(m1.length * -1));
			origNameValue = origNameValue.slice(0, m1.length * -1);
		} else {
			particleList.push(origNameValue.slice(0, m1.length));
			origNameValue = origNameValue.slice(m1.length);
		}
		nameValue = m[2]!;
		m = nameValue.match(rex);
	}
	if (firstNameFlag) {
		nameValue = nameValue.split("").reverse().join("");
		particleList.reverse();
		for (let i = 1; i < particleList.length; i++) {
			if (particleList[i]!.slice(0, 1) === " ") particleList[i - 1] += " ";
		}
		for (let i = 0; i < particleList.length; i++) {
			if (particleList[i]!.slice(0, 1) === " ") particleList[i] = particleList[i]!.slice(1);
		}
		nameValue = origNameValue.slice(0, nameValue.length);
	} else {
		nameValue = origNameValue.slice(nameValue.length * -1);
	}
	return [hasParticle, nameValue, particleList];
}

function trimLast(str: string): string {
	const lastChar = str.slice(-1);
	str = str.trim();
	if (lastChar === " " && ["'", "\u2019"].includes(str.slice(-1))) str += " ";
	return str;
}

function parseSuffix(nameObj: ParsedName): void {
	if (!nameObj.suffix && nameObj.given) {
		const m = nameObj.given.match(/(\s*,!*\s*)/);
		if (m) {
			const idx = nameObj.given.indexOf(m[1]!);
			const possibleSuffix = nameObj.given.slice(idx + m[1]!.length);
			const possibleComma = nameObj.given.slice(idx, idx + m[1]!.length).replace(/\s*/g, "");
			if (possibleSuffix.replace(/\./g, "") === "et al" && !nameObj["dropping-particle"]) {
				// An explicit "et al." in the authorship information of the work.
				nameObj["dropping-particle"] = possibleSuffix;
				nameObj["comma-dropping-particle"] = ",";
			} else {
				if (possibleComma.length === 2) nameObj["comma-suffix"] = true;
				nameObj.suffix = possibleSuffix;
			}
			nameObj.given = nameObj.given.slice(0, idx);
		}
	}
}

/** Zotero's parseParticles: split particles and a suffix out of `family` / `given`, in place. */
export function parseParticles(nameObj: ParsedName): void {
	// Non-dropping particle(s) from the family name
	const [, familyRest, familyParticles] = splitParticles(nameObj.family);
	nameObj.family = familyRest;
	const nonDroppingParticle = trimLast(familyParticles.join(""));
	if (nonDroppingParticle) nameObj["non-dropping-particle"] = nonDroppingParticle;
	// Split off the suffix first of all
	parseSuffix(nameObj);
	// Dropping particle(s) from the given name
	const [, givenRest, givenParticles] = splitParticles(nameObj.given, true);
	nameObj.given = givenRest;
	const droppingParticle = givenParticles.join("").trim();
	if (droppingParticle) nameObj["dropping-particle"] = droppingParticle;
}

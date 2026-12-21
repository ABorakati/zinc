#!/usr/bin/env bun
// Signs a local Velopack releases folder so an update can be tried without a GitHub release: writes
// zinc-packages.json (the packages and their hashes) and zinc-packages.json.sig next to releases.<channel>.json.
// The release workflow signs real releases itself (.github/workflows/gpui-rs.yml, "Sign the update package list").
//
//   bun gpui-rs/scripts/sign-update-list.ts new-key <private-key.json>   prints the matching public key
//   bun gpui-rs/scripts/sign-update-list.ts sign <private-key.json> <releases folder>

import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/** The entry of `zinc-packages.json` for one asset of a Velopack feed; throws when a field is missing. */
function listEntry(asset: unknown, feed: string) {
	if (
		asset &&
		typeof asset === "object" &&
		"FileName" in asset && typeof asset.FileName === "string" &&
		"Version" in asset && typeof asset.Version === "string" &&
		"Size" in asset && typeof asset.Size === "number" &&
		"SHA256" in asset && typeof asset.SHA256 === "string"
	) {
		return { file: asset.FileName, version: asset.Version, size: asset.Size, sha256: asset.SHA256.toLowerCase() };
	}
	throw new Error(`${feed} has an asset without a file name, version, size or SHA-256.`);
}

export async function newKey(keyPath: string): Promise<string> {
	const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
	const jwk = await crypto.subtle.exportKey("jwk", pair.privateKey);
	writeFileSync(keyPath, JSON.stringify(jwk) + "\n", { mode: 0o600, flag: "wx" });
	return Buffer.from(await crypto.subtle.exportKey("raw", pair.publicKey)).toString("base64");
}

export async function signFolder(keyPath: string, folder: string): Promise<number> {
	const feeds = readdirSync(folder).filter((name) => /^releases\..+\.json$/.test(name));
	if (feeds.length === 0) throw new Error(`No releases.<channel>.json in ${folder}.`);
	const packages = feeds.flatMap((name) => {
		const feed: unknown = JSON.parse(readFileSync(join(folder, name), "utf8"));
		if (!feed || typeof feed !== "object" || !("Assets" in feed) || !Array.isArray(feed.Assets)) {
			throw new Error(`${name} has no Assets list.`);
		}
		return feed.Assets.map((asset: unknown) => listEntry(asset, name));
	});
	const list = Buffer.from(JSON.stringify({ packages }) + "\n");
	const key = await crypto.subtle.importKey("jwk", JSON.parse(readFileSync(keyPath, "utf8")), { name: "Ed25519" }, false, ["sign"]);
	const signature = await crypto.subtle.sign({ name: "Ed25519" }, key, list);
	writeFileSync(join(folder, "zinc-packages.json"), list);
	writeFileSync(join(folder, "zinc-packages.json.sig"), Buffer.from(signature).toString("base64"));
	return packages.length;
}

if (import.meta.main) {
	const [command, keyPath, folder] = process.argv.slice(2);
	if (command === "new-key" && keyPath) {
		console.log(await newKey(keyPath));
	} else if (command === "sign" && keyPath && folder) {
		console.log(`Signed ${await signFolder(keyPath, folder)} packages in ${folder}.`);
	} else {
		console.error("Usage: sign-update-list.ts new-key <private-key.json> | sign <private-key.json> <releases folder>");
		process.exit(1);
	}
}

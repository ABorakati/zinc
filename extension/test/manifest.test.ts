// SPDX-License-Identifier: Apache-2.0

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import {
	buildExtension,
	buildFirefoxUpdatesManifest,
	parseArgs,
	parseExtensionVersion,
	transformManifestForTarget,
	writeZip,
} from "../build.ts";
import { readZip } from "../reader/zip.ts";

const EXT_ROOT = resolve(import.meta.dir, "..");

interface ExtensionManifest {
	key?: string;
	manifest_version: number;
	name: string;
	version: string;
	version_name?: string;
	description: string;
	permissions: string[];
	host_permissions: string[];
	optional_host_permissions?: string[];
	content_security_policy?: {
		extension_pages?: string;
	};
	background?: {
		service_worker?: string;
		scripts?: string[];
		type?: string;
	};
	action?: {
		default_popup?: string;
		default_title?: string;
		default_icon?: Record<string, string>;
	};
	options_ui?: {
		page?: string;
		open_in_tab?: boolean;
	};
	icons?: Record<string, string>;
	commands?: Record<string, { suggested_key?: Record<string, string>; description?: string }>;
	browser_specific_settings?: {
		gecko?: { id?: string; strict_min_version?: string; update_url?: string };
	};
}

function loadManifest(): ExtensionManifest {
	const raw = readFileSync(resolve(EXT_ROOT, "manifest.json"), "utf8");
	return JSON.parse(raw) as ExtensionManifest;
}

describe("manifest.json — MV3 validity, least-privilege permissions, and CSP", () => {
	test("key gives unpacked installs the one id the desktop app lets reach its native host", () => {
		// Chrome's id: the first 16 bytes of SHA-256 over the DER public key, hex digits mapped to a-p.
		const der = Buffer.from(loadManifest().key ?? "", "base64");
		const id = createHash("sha256")
			.update(der)
			.digest("hex")
			.slice(0, 32)
			.replace(/./g, (c) => "abcdefghijklmnop"[Number.parseInt(c, 16)]!);
		const integrations = readFileSync(
			resolve(EXT_ROOT, "..", "gpui-rs", "crates", "zn-engine-ctl", "src", "integrations.rs"),
			"utf8",
		);
		const allowed = integrations.match(/CONNECTOR_EXTENSION_ID: &str = "([a-p]{32})"/)?.[1];
		expect(allowed).toBeDefined();
		expect(id).toBe(allowed!);
		expect(transformManifestForTarget({ ...loadManifest() }, "firefox").key).toBeUndefined();
		expect(transformManifestForTarget({ ...loadManifest() }, "chrome").key).toBeDefined();
	});

	test("declares valid Manifest V3 core metadata and service worker", () => {
		const manifest = loadManifest();
		expect(manifest.manifest_version).toBe(3);
		expect(manifest.name.trim().length).toBeGreaterThan(0);
		expect(manifest.description.trim().length).toBeGreaterThan(0);
		expect(manifest.version).toMatch(/^\d+(\.\d+){0,3}$/);

		expect(manifest.background?.service_worker).toBe("background.js");
		expect(manifest.background?.type).toBe("module");
	});

	test("uses least-privilege permissions and restricts host_permissions to localhost only", () => {
		const manifest = loadManifest();

		// Required MV3 permissions
		for (const required of [
			"activeTab",
			"scripting",
			"storage",
			"contextMenus",
			"nativeMessaging",
			"offscreen",
		]) {
			expect(manifest.permissions).toContain(required);
		}

		// Forbid overly broad or MV2-only permissions
		for (const forbidden of [
			"<all_urls>",
			"*://*/*",
			"tabs",
			"webRequest",
			"webRequestBlocking",
			"cookies",
			"history",
			"debugger",
		]) {
			expect(manifest.permissions).not.toContain(forbidden);
		}

		// Host permissions must strictly target local Zinc Desktop endpoints
		expect(manifest.host_permissions.length).toBeGreaterThan(0);
		for (const host of manifest.host_permissions) {
			expect(host).toMatch(/^http:\/\/(127\.0\.0\.1|localhost)\/\*$/);
		}

		// Optional host permissions must be restricted strictly to GitHub translator origins
		const optionalHosts = manifest.optional_host_permissions ?? [];
		expect(optionalHosts).toEqual([
			"https://api.github.com/*",
			"https://raw.githubusercontent.com/*",
			"https://codeload.github.com/*",
		]);
		for (const host of optionalHosts) {
			expect(host).not.toBe("<all_urls>");
			expect(host).not.toBe("*://*/*");
			expect(host).toMatch(/^https:\/\/[a-z0-9.-]+\/\*$/);
		}
	});

	test("enforces strict MV3 extension_pages CSP without unsafe-inline or unsafe-eval", () => {
		const manifest = loadManifest();
		const csp = manifest.content_security_policy?.extension_pages ?? "";
		expect(csp).toContain("script-src 'self'");
		expect(csp).toContain("'wasm-unsafe-eval'");
		expect(csp).toContain("object-src 'self'");
		expect(csp).not.toContain("'unsafe-inline'");
		expect(csp).not.toContain("'unsafe-eval'");
		expect(csp).not.toMatch(/https?:/i);
	});

	test("all declared icons, popup, options page, commands, and gecko settings are valid", () => {
		const manifest = loadManifest();

		// Icons exist on disk
		const iconSets = [manifest.icons ?? {}, manifest.action?.default_icon ?? {}];
		for (const icons of iconSets) {
			expect(Object.keys(icons).sort()).toEqual(["128", "16", "32", "48"]);
			for (const relPath of Object.values(icons)) {
				expect(existsSync(resolve(EXT_ROOT, relPath))).toBe(true);
			}
		}

		// Dynamic item-type toolbar icons exist on disk (16px and 32px)
		for (const iconKey of [
			"article",
			"preprint",
			"pdf",
			"book",
			"newspaper",
			"encyclopedia",
			"blog",
			"video",
			"multiple",
			"webpage",
		]) {
			expect(existsSync(resolve(EXT_ROOT, `assets/types/${iconKey}-16.png`))).toBe(true);
			expect(existsSync(resolve(EXT_ROOT, `assets/types/${iconKey}-32.png`))).toBe(true);
		}

		// Popup and options HTML sources exist
		expect(manifest.action?.default_popup).toBe("popup/popup.html");
		expect(existsSync(resolve(EXT_ROOT, "src", "popup", "popup.html"))).toBe(true);
		expect(manifest.options_ui?.page).toBe("options/options.html");
		expect(existsSync(resolve(EXT_ROOT, "src", "options", "options.html"))).toBe(true);

		// Keyboard shortcut and Firefox gecko metadata
		expect(manifest.commands?._execute_action?.suggested_key?.default).toBeTruthy();
		expect(manifest.commands?._execute_action?.suggested_key?.mac).toBeTruthy();
		expect(manifest.browser_specific_settings?.gecko?.id).toContain("@");
		expect(manifest.browser_specific_settings?.gecko?.strict_min_version).toMatch(/^\d+\.\d+$/);
	});
});

describe("build.ts — version stamping and ZIP packaging helpers", () => {
	test("parseExtensionVersion converts semver and prerelease tags to MV3 manifest versions", () => {
		expect(parseExtensionVersion("0.4.4")).toEqual({ version: "0.4.4" });
		expect(parseExtensionVersion("v1.2.3")).toEqual({ version: "1.2.3" });
		expect(parseExtensionVersion("v0.4.4-beta.1")).toEqual({
			version: "0.4.4.1",
			version_name: "0.4.4-beta.1",
		});
		expect(parseExtensionVersion("0.0.0-ci.42")).toEqual({
			version: "0.0.0.42",
			version_name: "0.0.0-ci.42",
		});
		expect(parseExtensionVersion("1.2-alpha")).toEqual({
			version: "1.2.0.0",
			version_name: "1.2-alpha",
		});
		expect(parseExtensionVersion("1.2.3+sha.abc")).toEqual({
			version: "1.2.3",
			version_name: "1.2.3+sha.abc",
		});
	});

	test("parseExtensionVersion rejects invalid, empty, or out-of-range version strings", () => {
		expect(() => parseExtensionVersion("")).toThrow();
		expect(() => parseExtensionVersion("   ")).toThrow();
		expect(() => parseExtensionVersion("01.2.3")).toThrow();
		expect(() => parseExtensionVersion("1.2.3.4.5")).toThrow();
		expect(() => parseExtensionVersion("1.70000.0")).toThrow();
		expect(() => parseExtensionVersion("1.2.3.4-beta.1")).toThrow();
		expect(() => parseExtensionVersion("1.2.3-beta.70000")).toThrow();
	});

	test("writeZip produces a valid ZIP archive readable by reader/zip.ts", async () => {
		const enc = new TextEncoder();
		const bigText = "Zinc MV3 build packager test.\n".repeat(120);
		const zipBytes = writeZip([
			{ name: "manifest.json", data: enc.encode('{"manifest_version":3}') },
			{ name: "assets/long.txt", data: enc.encode(bigText) },
		]);

		const archive = readZip(zipBytes);
		expect(archive.list()).toEqual(["manifest.json", "assets/long.txt"]);
		expect(await archive.readText("manifest.json")).toBe('{"manifest_version":3}');
		expect(await archive.readText("assets/long.txt")).toBe(bigText);
	});

	test("parseArgs parses --firefox, --update-url, --updates-json, and --download-url cleanly", () => {
		expect(parseArgs([]).firefox).toBe(false);
		expect(parseArgs(["--firefox"]).firefox).toBe(true);
		expect(parseArgs(["--firefox", "--minify"]).minify).toBe(true);

		const updateUrl = "https://github.com/ABorakati/zinc/releases/latest/download/firefox-updates.json";
		const downloadUrl =
			"https://github.com/ABorakati/zinc/releases/download/v0.4.13/Zinc-Web-Firefox-0.4.13.xpi";

		const spaceArgs = parseArgs([
			"--firefox",
			"--update-url",
			updateUrl,
			"--updates-json",
			"ext-out/firefox-updates.json",
			"--download-url",
			downloadUrl,
		]);
		expect(spaceArgs.firefox).toBe(true);
		expect(spaceArgs.updateUrl).toBe(updateUrl);
		expect(spaceArgs.updatesJsonPath).toBe(resolve("ext-out/firefox-updates.json"));
		expect(spaceArgs.downloadUrl).toBe(downloadUrl);

		const eqArgs = parseArgs([
			"--firefox",
			`--update-url=${updateUrl}`,
			"--updates-json=ext-out/firefox-updates.json",
			`--download-url=${downloadUrl}`,
		]);
		expect(eqArgs.updateUrl).toBe(updateUrl);
		expect(eqArgs.updatesJsonPath).toBe(resolve("ext-out/firefox-updates.json"));
		expect(eqArgs.downloadUrl).toBe(downloadUrl);

		expect(() => parseArgs(["--update-url"])).toThrow();
		expect(() => parseArgs(["--update-url="])).toThrow();
		expect(() => parseArgs(["--updates-json"])).toThrow();
		expect(() => parseArgs(["--updates-json="])).toThrow();
		expect(() => parseArgs(["--download-url"])).toThrow();
		expect(() => parseArgs(["--download-url="])).toThrow();
	});

	test("transformManifestForTarget sets gecko.update_url for Firefox only and strips version_name", () => {
		const base = {
			...(loadManifest() as unknown as Record<string, unknown>),
			version: "0.4.13.1",
			version_name: "0.4.13-beta.1",
		};
		const updateUrl =
			"https://github.com/ABorakati/zinc/releases/latest/download/firefox-updates.json";

		const firefoxOut = transformManifestForTarget(
			base,
			"firefox",
			updateUrl,
		) as unknown as ExtensionManifest;
		expect(firefoxOut.permissions).not.toContain("offscreen");
		expect(firefoxOut.background).toEqual({
			scripts: ["background.js"],
			type: "module",
		});
		expect(firefoxOut.version).toBe("0.4.13.1");
		expect(firefoxOut.version_name).toBeUndefined();
		expect(firefoxOut.browser_specific_settings?.gecko).toEqual({
			id: "zinc-connector@zinc.app",
			strict_min_version: "121.0",
			update_url: updateUrl,
		});

		const chromeOut = transformManifestForTarget(
			base,
			"chrome",
			updateUrl,
		) as unknown as ExtensionManifest;
		expect(chromeOut.permissions).toContain("offscreen");
		expect(chromeOut.background).toEqual({
			service_worker: "background.js",
			type: "module",
		});
		expect(chromeOut.version_name).toBe("0.4.13-beta.1");
		expect(chromeOut.browser_specific_settings?.gecko?.update_url).toBeUndefined();

		expect(() =>
			transformManifestForTarget(base, "firefox", "http://insecure.example/updates.json"),
		).toThrow(/https:\/\//);
		expect(() => transformManifestForTarget(base, "firefox", "not a url")).toThrow(/https:\/\//);
	});

	test("buildFirefoxUpdatesManifest builds exact Mozilla WebExtensions updates.json schema", () => {
		const hash = "A".repeat(64);
		const updateLink =
			"https://github.com/ABorakati/zinc/releases/download/v0.4.13/Zinc-Web-Firefox-0.4.13.xpi";

		expect(
			buildFirefoxUpdatesManifest({
				addonId: "zinc-connector@zinc.app",
				version: "0.4.13",
				updateLink,
				sha256: hash,
			}),
		).toEqual({
			addons: {
				"zinc-connector@zinc.app": {
					updates: [
						{
							version: "0.4.13",
							update_link: updateLink,
							update_hash: `sha256:${"a".repeat(64)}`,
						},
					],
				},
			},
		});

		expect(
			buildFirefoxUpdatesManifest({
				addonId: "zinc-connector@zinc.app",
				version: "0.4.13.1",
				updateLink,
				sha256: `sha256:${"0123456789abcdef".repeat(4)}`,
			}).addons["zinc-connector@zinc.app"]?.updates[0]?.update_hash,
		).toBe(`sha256:${"0123456789abcdef".repeat(4)}`);

		expect(() =>
			buildFirefoxUpdatesManifest({
				addonId: "zinc-connector@zinc.app",
				version: "0.4.13",
				updateLink: "http://example.com/addon.xpi",
				sha256: hash,
			}),
		).toThrow(/https:\/\//);

		expect(() =>
			buildFirefoxUpdatesManifest({
				addonId: "zinc-connector@zinc.app",
				version: "0.4.13",
				updateLink,
				sha256: "not-a-valid-sha256",
			}),
		).toThrow(/64 hex/);
	});

	test("buildExtension packages Firefox .xpi and matching firefox-updates.json end-to-end", async () => {
		const tmpRoot = mkdtempSync(join(tmpdir(), "zinc-ext-firefox-xpi-"));
		try {
			const firefoxDir = join(tmpRoot, "dist-firefox");
			const xpiPath = join(tmpRoot, "out", "Zinc-Web-Firefox-0.4.13-beta.1.xpi");
			const updatesJsonPath = join(tmpRoot, "out", "firefox-updates.json");
			const updateUrl =
				"https://github.com/ABorakati/zinc/releases/latest/download/firefox-updates.json";
			const downloadUrl =
				"https://github.com/ABorakati/zinc/releases/download/v0.4.13-beta.1/Zinc-Web-Firefox-0.4.13-beta.1.xpi";

			await buildExtension({
				outDir: firefoxDir,
				readerOnly: false,
				firefox: true,
				version: "0.4.13-beta.1",
				zipPath: xpiPath,
				updateUrl,
				updatesJsonPath,
				downloadUrl,
				minify: false,
			});

			expect(existsSync(xpiPath)).toBe(true);
			expect(existsSync(updatesJsonPath)).toBe(true);

			const xpiBytes = readFileSync(xpiPath);
			const archive = readZip(new Uint8Array(xpiBytes));
			expect(archive.list()).toContain("manifest.json");
			expect(archive.list()).toContain("background.js");

			const xpiManifest = JSON.parse(await archive.readText("manifest.json")) as ExtensionManifest;
			expect(xpiManifest.manifest_version).toBe(3);
			expect(xpiManifest.version).toBe("0.4.13.1");
			expect(xpiManifest.version_name).toBeUndefined();
			expect(xpiManifest.permissions).not.toContain("offscreen");
			expect(xpiManifest.background).toEqual({
				scripts: ["background.js"],
				type: "module",
			});
			expect(xpiManifest.browser_specific_settings?.gecko).toEqual({
				id: "zinc-connector@zinc.app",
				strict_min_version: "121.0",
				update_url: updateUrl,
			});

			const actualSha256 = createHash("sha256").update(xpiBytes).digest("hex");
			const updatesJson = JSON.parse(readFileSync(updatesJsonPath, "utf8"));
			expect(updatesJson).toEqual({
				addons: {
					"zinc-connector@zinc.app": {
						updates: [
							{
								version: "0.4.13.1",
								update_link: downloadUrl,
								update_hash: `sha256:${actualSha256}`,
							},
						],
					},
				},
			});
		} finally {
			rmSync(tmpRoot, { recursive: true, force: true });
		}
	});

	test("transformManifestForTarget produces valid Chrome MV3 and Firefox MV3 manifests", () => {
		const base = loadManifest() as unknown as Record<string, unknown>;

		const chromeOut = transformManifestForTarget(base, "chrome") as unknown as ExtensionManifest;
		expect(chromeOut.manifest_version).toBe(3);
		expect(chromeOut.permissions).toContain("offscreen");
		expect(chromeOut.background).toEqual({
			service_worker: "background.js",
			type: "module",
		});
		expect(chromeOut.browser_specific_settings?.gecko?.id).toBe("zinc-connector@zinc.app");

		const firefoxOut = transformManifestForTarget(
			base,
			"firefox",
		) as unknown as ExtensionManifest;
		expect(firefoxOut.manifest_version).toBe(3);
		expect(firefoxOut.permissions).not.toContain("offscreen");
		expect(firefoxOut.permissions).toContain("activeTab");
		expect(firefoxOut.permissions).toContain("nativeMessaging");
		expect(firefoxOut.permissions).toContain("storage");
		expect(firefoxOut.background).toEqual({
			scripts: ["background.js"],
			type: "module",
		});
		expect(firefoxOut.background?.service_worker).toBeUndefined();
		expect(firefoxOut.browser_specific_settings?.gecko).toEqual({
			id: "zinc-connector@zinc.app",
			strict_min_version: "121.0",
		});

		// Base manifest object must not be mutated in place
		expect((base as unknown as ExtensionManifest).permissions).toContain("offscreen");
		expect((base as unknown as ExtensionManifest).background?.service_worker).toBe("background.js");
	});

	test("buildExtension stages valid Chrome MV3 and Firefox MV3 bundles on disk", async () => {
		const tmpRoot = mkdtempSync(join(tmpdir(), "zinc-ext-parity-"));
		try {
			const chromeDir = join(tmpRoot, "chrome");
			const firefoxDir = join(tmpRoot, "firefox");

			await buildExtension({
				outDir: chromeDir,
				readerOnly: false,
				firefox: false,
				minify: false,
			});
			await buildExtension({
				outDir: firefoxDir,
				readerOnly: false,
				firefox: true,
				minify: false,
			});

			const chromeManifest = JSON.parse(
				readFileSync(join(chromeDir, "manifest.json"), "utf8"),
			) as ExtensionManifest;
			expect(chromeManifest.permissions).toContain("offscreen");
			expect(chromeManifest.background?.service_worker).toBe("background.js");
			expect(chromeManifest.background?.scripts).toBeUndefined();

			const firefoxManifest = JSON.parse(
				readFileSync(join(firefoxDir, "manifest.json"), "utf8"),
			) as ExtensionManifest;
			expect(firefoxManifest.manifest_version).toBe(3);
			expect(firefoxManifest.permissions).not.toContain("offscreen");
			expect(firefoxManifest.background).toEqual({
				scripts: ["background.js"],
				type: "module",
			});
			expect(firefoxManifest.background?.service_worker).toBeUndefined();
			expect(firefoxManifest.browser_specific_settings?.gecko?.id).toBe(
				"zinc-connector@zinc.app",
			);
			expect(existsSync(join(firefoxDir, "background.js"))).toBe(true);
			expect(existsSync(join(firefoxDir, "detect.js"))).toBe(true);
			expect(existsSync(join(chromeDir, "detect.js"))).toBe(true);
			expect(existsSync(join(chromeDir, "assets", "types", "article-32.png"))).toBe(true);

			// QuickJS WASM binary is staged into both Chrome and Firefox MV3 bundles (not --reader-only)
			for (const dir of [chromeDir, firefoxDir]) {
				const wasmPath = join(dir, "wasm", "quickjs.wasm");
				expect(existsSync(wasmPath)).toBe(true);
				const wasmBytes = readFileSync(wasmPath);
				expect(Array.from(wasmBytes.subarray(0, 4))).toEqual([0x00, 0x61, 0x73, 0x6d]);
				const bgSource = readFileSync(join(dir, "background.js"), "utf8");
				expect(bgSource).not.toMatch(/\beval\s*\(/);
				expect(bgSource).not.toMatch(/\bnew\s+Function\s*\(/);
			}

			const readerOnlyDir = join(tmpRoot, "reader-only");
			await buildExtension({
				outDir: readerOnlyDir,
				readerOnly: true,
				minify: false,
			});
			expect(existsSync(join(readerOnlyDir, "reader", "reader.js"))).toBe(true);
			expect(existsSync(join(readerOnlyDir, "wasm", "quickjs.wasm"))).toBe(false);
		} finally {
			rmSync(tmpRoot, { recursive: true, force: true });
		}
	});
});

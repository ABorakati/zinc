// SPDX-License-Identifier: Apache-2.0

import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import {
	buildExtension,
	parseArgs,
	parseExtensionVersion,
	transformManifestForTarget,
	writeZip,
} from "../build.ts";
import { readZip } from "../reader/zip.ts";

const EXT_ROOT = resolve(import.meta.dir, "..");

interface ExtensionManifest {
	manifest_version: number;
	name: string;
	version: string;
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
		gecko?: { id?: string; strict_min_version?: string };
	};
}

function loadManifest(): ExtensionManifest {
	const raw = readFileSync(resolve(EXT_ROOT, "manifest.json"), "utf8");
	return JSON.parse(raw) as ExtensionManifest;
}

describe("manifest.json — MV3 validity, least-privilege permissions, and CSP", () => {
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

	test("parseArgs parses --firefox flag cleanly", () => {
		expect(parseArgs([]).firefox).toBe(false);
		expect(parseArgs(["--firefox"]).firefox).toBe(true);
		expect(parseArgs(["--firefox", "--minify"]).minify).toBe(true);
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

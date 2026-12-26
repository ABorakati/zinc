// Rules the GitHub workflows (.github/workflows) must keep. They cannot be run here, so this reads them: it parses every file and
// checks the structure that matters for supply-chain safety and for the hand-off of release files between jobs.
import { describe, expect, test } from "bun:test";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const DIR = join(import.meta.dir, "..", ".github", "workflows");
interface Step {
	uses?: string;
	with?: Record<string, unknown>;
	run?: string;
	name?: string;
	if?: string;
	env?: Record<string, string>;
}
interface Job {
	"runs-on"?: unknown;
	needs?: string | string[];
	permissions?: Record<string, string>;
	steps?: Step[];
	if?: string;
	strategy?: {
		matrix?: {
			os?: string[];
		};
	};
}
interface Workflow {
	permissions?: Record<string, string>;
	jobs: Record<string, Job>;
}

const files = readdirSync(DIR).filter((f) => f.endsWith(".yml"));
const text = (f: string) => readFileSync(join(DIR, f), "utf8").replace(/\r\n/g, "\n");
const parse = (f: string): Workflow => Bun.YAML.parse(text(f)) as Workflow;
const needsOf = (j: Job) => (j.needs === undefined ? [] : Array.isArray(j.needs) ? j.needs : [j.needs]);
const WRITE = /^(write|write-all)$/;
const writes = (p?: Record<string, string>) => Object.values(p ?? {}).some((v) => WRITE.test(v));

describe("workflows", () => {
	test("there are workflows to check", () => {
		expect(files.length).toBeGreaterThanOrEqual(6);
	});

	test("every action is pinned to a full commit with a version comment", () => {
		for (const f of files) {
			for (const line of text(f).split("\n")) {
				const m = line.match(/^\s*(?:- )?uses:\s*(\S+)(.*)$/);
				if (!m || m[1]!.startsWith("./")) continue;
				expect(m[1], `${f}: ${line.trim()}`).toMatch(/^[\w.-]+\/[\w./-]+@[0-9a-f]{40}$/);
				expect(m[2], `${f}: ${line.trim()}`).toMatch(/^\s+# v\d/);
			}
		}
	});

	test("no checkout leaves credentials in the work tree", () => {
		for (const f of files) {
			for (const [id, job] of Object.entries(parse(f).jobs)) {
				for (const s of job.steps ?? []) {
					if (s.uses?.startsWith("actions/checkout@")) expect(s.with?.["persist-credentials"], `${f} ${id}`).toBe(false);
				}
			}
		}
	});

	test("the token is read-only except in the jobs that attach files, and those run no repository code", () => {
		for (const f of files) {
			const wf = parse(f);
			expect(writes(wf.permissions), `${f}: workflow-level permissions`).toBe(false);
			for (const [id, job] of Object.entries(wf.jobs)) {
				if (!writes(job.permissions)) continue;
				expect(id, `${f}: ${id} has write permissions`).toMatch(/^(release|pages)/);
				for (const s of job.steps ?? []) {
					expect(s.uses ?? "", `${f} ${id}`).not.toMatch(/^(actions\/checkout|oven-sh\/setup-bun|actions\/cache)@/);
					// the step may gather the files first (gpui-rs.yml), but what it runs is `gh release upload`;
					// the only other steps allowed are pure-shell steps (re-checking the release tag via `gh api`,
					// verifying downloaded Velopack feed versions via `jq`, signing the package list with `openssl`)
					// that run no repo code
					if (
						s.run &&
						(s.name === "Verify the release tag points to the workflow commit" ||
							s.name === "Verify packaged version matches release tag" ||
							s.name === "Sign the update package list")
					) {
						expect(s.run, `${f} ${id}`).not.toMatch(/\.\/|\bbun\b|\bcargo\b|\bnpm\b|\bnode\b|\bpwsh\b|\bpython\b/);
						continue;
					}
					if (s.run) expect(s.run, `${f} ${id}`).toMatch(/(^|\n)\s*gh release upload /);
				}
			}
		}
	});

	test("every artifact a release job downloads is uploaded by a job it depends on, and only that is used", () => {
		for (const f of files) {
			const wf = parse(f);
			for (const [id, job] of Object.entries(wf.jobs)) {
				if (!id.startsWith("release")) continue;
				const downloads = (job.steps ?? []).filter((s) => s.uses?.startsWith("actions/download-artifact@"));
				// normally 1 download step; gpui-rs.yml has 2 mutually exclusive steps (current run vs gate-verified promoted run)
				expect(downloads.length === 1 || downloads.length === 2, `${f} ${id}: expected 1 or 2 download steps`).toBe(true);
				const dl = downloads[0]!;
				const dir = String(dl.with?.path);
				if (downloads.length === 2) {
					const [current, promoted] = downloads as [Step, Step];
					expect(current.if, `${f} ${id}`).toBe("needs.gate.outputs.promote_run_id == ''");
					expect(promoted.if, `${f} ${id}`).toBe("needs.gate.outputs.promote_run_id != ''");
					expect(promoted.with?.["run-id"], `${f} ${id}`).toBe("${{ needs.gate.outputs.promote_run_id }}");
					expect(String(promoted.with?.name ?? promoted.with?.pattern), `${f} ${id}`).toBe(
						String(current.with?.name ?? current.with?.pattern),
					);
					expect(String(promoted.with?.path), `${f} ${id}`).toBe(dir);
				}
				// one artifact by name, or several by pattern (gpui-rs.yml: one per runner OS, merged)
				const name = String(dl.with?.name ?? dl.with?.pattern);
				const matches = (uploaded: unknown) => {
					if (typeof uploaded !== "string") return false;
					if (dl.with?.name !== undefined) return uploaded === name;
					const glob = new RegExp(`^${name.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*")}$`);
					return glob.test(uploaded.replace(/\$\{\{\s*matrix\.os\s*\}\}/g, "windows-latest").replace(/\$\{\{[^}]*\}\}/g, "x"));
				};
				// the job that uploads it is one of its needs (or behind one)
				const reach = new Set<string>();
				const walk = (j: string) => {
					if (reach.has(j)) return;
					reach.add(j);
					for (const n of needsOf(wf.jobs[j]!)) walk(n);
				};
				for (const n of needsOf(job)) walk(n);
				const uploader = [...reach].find((j) =>
					(wf.jobs[j]!.steps ?? []).some((s) => s.uses?.startsWith("actions/upload-artifact@") && matches(s.with?.name)),
				);
				expect(uploader, `${f} ${id}: nothing uploads "${name}"`).toBeDefined();
				// everything the job attests and uploads comes from the download folder
				const paths: string[] = [];
				for (const s of job.steps ?? []) {
					if (s.uses?.startsWith("actions/attest-build-provenance@")) paths.push(...String(s.with?.["subject-path"]).split("\n"));
					if (s.run) paths.push(...(s.run.match(/\S+\*?\.\S+/g) ?? []).filter((w) => /\.(zip|xpi|AppImage|dmg|sha256|version)["']?$/.test(w)));
				}
				expect(paths.length, `${f} ${id}`).toBeGreaterThan(0);
				for (const p of paths.map((x) => x.replace(/^"|"$/g, "").trim()).filter(Boolean))
					expect(p.startsWith(dir + "/"), `${f} ${id}: ${p} is not under ${dir}/`).toBe(true);
			}
		}
	});

	test("the upload steps of the build jobs send exactly what the release jobs read", () => {
		// web.yml: website & hosted demo only (no duplicate release job; Zinc Web releases ship from extension.yml)
		const web = parse("web.yml");
		expect(web.jobs.release).toBeUndefined();
		expect(web.jobs.pages).toBeDefined();
		expect(web.jobs.build!.steps!.find((s) => s.with?.name === "zotero-next-web")!.with!.path).toBe("gpui-rs/dist/web");
		expect(web.jobs.build!.steps!.find((s) => s.with?.name === "website")!.with!.path).toBe("website/dist");
		// extension.yml: unified Zinc Web packages (Chrome/Edge .zip, Firefox .xpi, firefox-updates.json)
		const ext = parse("extension.yml");
		expect(ext.jobs.extension!.steps!.find((s) => s.with?.name === "zinc-web-chrome-unpacked")!.with!.path).toBe("extension/dist");
		expect(ext.jobs.extension!.steps!.find((s) => s.with?.name === "zinc-web-firefox-unpacked")!.with!.path).toBe("extension/dist-firefox");
		const pkgUp = ext.jobs.extension!.steps!.find((s) => s.with?.name === "zinc-web-packages")!;
		expect(pkgUp.if).toBe("github.event_name == 'release' || inputs.release_tag != ''");
		const pkgPaths = String(pkgUp.with!.path)
			.split("\n")
			.map((line) => line.trim())
			.filter(Boolean);
		expect(pkgPaths).toEqual([
			"ext-out/Zinc-Web-Chrome-*.zip",
			"ext-out/Zinc-Web-Firefox-*.xpi",
			"ext-out/firefox-updates.json",
		]);
	});

	test("extension.yml builds cleanly in-repo with zero Zotero or AGPL clones", () => {
		const raw = text("extension.yml");
		const ext = parse("extension.yml");
		expect(raw).not.toContain("ABorakati/zinc-connector");
		expect(raw).not.toContain("zotero/reader");
		expect(raw).not.toContain("zotero/document-worker");
		expect(raw).not.toContain("build-docworker.sh");
		expect(raw).not.toContain("reader-host");
		expect(raw).not.toContain("READER_COMMIT");
		expect(raw).not.toContain("citeproc-2.4.63.tgz");
		expect(raw).toContain("bun test extension/test/");
		expect(raw).toContain("gpui-rs/scripts/build-wasm-app.sh --target extension --release");
		expect(raw).toContain("bun extension/build.ts");
		// Only a single in-repo checkout (no second repository checkout)
		const checkouts = (ext.jobs.extension!.steps ?? []).filter((s) => s.uses?.startsWith("actions/checkout@"));
		expect(checkouts.length).toBe(1);
		expect(checkouts[0]!.with?.repository).toBeUndefined();
	});

	test("core/native is tested on Windows, Linux and macOS, and only one job asks for a Mac", () => {
		expect(parse("ci.yml").jobs.core!.strategy?.matrix?.os).toEqual(["windows-latest", "ubuntu-latest"]);
		const steps = parse("gpui-rs.yml").jobs.macos!.steps ?? [];
		const core = steps.findIndex((s) => s.run?.includes("core/native/Cargo.toml --workspace"));
		expect(core).toBeGreaterThanOrEqual(0);
		expect(steps[core]!.if).toContain("needs.gate.outputs.macos_test == 'true'");
		// A release reuses the job only when this step passed too.
		expect(steps.findIndex((s) => s.name === "Full citation and fuzz suites passed")).toBeGreaterThan(core);

		const macs = files.flatMap((file) =>
			Object.entries(parse(file).jobs)
				.filter(([, job]) => /macos/.test(JSON.stringify([job["runs-on"], job.strategy])))
				.map(([id]) => `${file} ${id}`),
		);
		expect(macs).toEqual(["gpui-rs.yml macos"]);
	});

	test("verify.yml is read-only and configures miri, verus, mutants-pr, and mutants-nightly", () => {
		expect(files).toContain("verify.yml");
		const wf = parse("verify.yml");
		expect(wf.permissions).toEqual({ contents: "read" });
		expect(writes(wf.permissions)).toBe(false);

		for (const jobId of ["miri", "verus", "mutants-pr", "mutants-nightly"]) {
			const job = wf.jobs[jobId];
			expect(job, `verify.yml missing job ${jobId}`).toBeDefined();
			expect(writes(job!.permissions), `verify.yml ${jobId} has write permissions`).toBe(false);
		}

		// Verus verifies the zn-sync conflict/retry state machine with a SHA-256 pinned binary
		const verusRuns = (wf.jobs.verus!.steps ?? []).map((s) => s.run ?? "").join("\n");
		expect(verusRuns).toContain("sha256sum -c -");
		expect(verusRuns).toContain("docs/spikes/verus-zn-sync/sync_state_machine.rs");
		expect(verusRuns).toContain("docs/spikes/verus-zinc-doc-session/doc_session_state_machine.rs");

		// Miri checks pure-Rust core/native crates and AVX2+FMA SIMD kernels under Tree Borrows
		const miriRuns = (wf.jobs.miri!.steps ?? []).map((s) => s.run ?? "").join("\n");
		expect(miriRuns).toContain("cargo +nightly miri test");
		expect(miriRuns).toContain("-p zn-onnx");
		expect(miriRuns).toContain("repair_mlp::tests");

		// PR mutation testing is PR-only, fetches full history for diffing, and uses --in-diff
		const mutantsPr = wf.jobs["mutants-pr"]!;
		expect(mutantsPr.if).toBe("github.event_name == 'pull_request'");
		const prCheckout = (mutantsPr.steps ?? []).find((s) => s.uses?.startsWith("actions/checkout@"));
		expect(prCheckout?.with?.["fetch-depth"]).toBe(0);
		expect(prCheckout?.with?.["persist-credentials"]).toBe(false);
		const prRuns = (mutantsPr.steps ?? []).map((s) => s.run ?? "").join("\n");
		expect(prRuns).toContain("--in-diff /tmp/pr.diff");

		// Nightly mutation testing runs on schedule or opt-in workflow_dispatch
		const mutantsNightly = wf.jobs["mutants-nightly"]!;
		expect(mutantsNightly.if).toContain("github.event_name == 'schedule'");
		expect(mutantsNightly.if).toContain("inputs.run_full_mutants");
		const nightlyRuns = (mutantsNightly.steps ?? []).map((s) => s.run ?? "").join("\n");
		expect(nightlyRuns).toContain("-p zn-sync");
		expect(nightlyRuns).toContain("-p zn-connector");
		expect(nightlyRuns).toContain("-p zn-onnx");
		expect(nightlyRuns).toContain("-p zn-cite");
	});

	test("gpui-rs.yml supports optional targets selection, merged macOS test+package, and on-demand wasm builds", () => {
		const raw = text("gpui-rs.yml");
		const wf = parse("gpui-rs.yml") as Workflow & {
			on?: {
				workflow_dispatch?: {
					inputs?: Record<string, { default?: string; required?: boolean }>;
				};
			};
		};
		const targetsInput = wf.on?.workflow_dispatch?.inputs?.targets;
		expect(targetsInput).toBeDefined();
		expect(targetsInput?.required).toBe(false);
		expect(targetsInput?.default).toBe("all");

		// macOS tests and packaging are merged into one single-runner `macos` job (no separate `package-macos`).
		expect(wf.jobs["package-macos"]).toBeUndefined();
		const macos = wf.jobs.macos!;
		expect(macos).toBeDefined();
		// It waits for the browser extension it packages, and still runs when a test-only run skips that job.
		expect(needsOf(macos)).toEqual(["gate", "browser-extension"]);
		expect(macos.if).toContain("!cancelled()");
		expect(macos.if).toContain("needs.gate.outputs.macos_package != 'true'");
		expect(needsOf(wf.jobs.package!)).toContain("browser-extension");
		const macRuns = (macos.steps ?? []).map((s) => s.run ?? "").join("\n");
		expect(macRuns).toContain("package-velopack-unix.sh");
		expect(macRuns).toContain("citeproc_commonjs.js");
		expect(raw).toContain('ZN_CITEPROC_JS: ""');
		expect(
			(macos.steps ?? []).some(
				(s) => s.uses?.startsWith("actions/upload-artifact@") && s.with?.name === "zinc-gpui-rs-macos-latest",
			),
		).toBe(true);

		// On-demand WASM package job is read-only and never runs on release runs.
		const pkgWasm = wf.jobs["package-wasm"]!;
		expect(pkgWasm).toBeDefined();
		expect(writes(pkgWasm.permissions)).toBe(false);
		expect(pkgWasm.if).toContain("inputs.release_tag == ''");
		expect(pkgWasm.if).toContain("needs.gate.outputs.run_package_wasm == 'true'");
		expect(
			(pkgWasm.steps ?? []).some(
				(s) => s.uses?.startsWith("actions/upload-artifact@") && s.with?.name === "zinc-web-wasm",
			),
		).toBe(true);

		// On-demand fast Windows portable job (`cargo-xwin` on Ubuntu) is read-only, isolated from release artifacts, and never runs on release runs.
		const pkgWinFast = wf.jobs["package-windows-portable"]!;
		expect(pkgWinFast).toBeDefined();
		expect(writes(pkgWinFast.permissions)).toBe(false);
		expect(pkgWinFast.if).toContain("inputs.release_tag == ''");
		expect(pkgWinFast.if).toContain("needs.gate.outputs.run_package_win_portable == 'true'");
		expect(
			(pkgWinFast.steps ?? []).some(
				(s) => s.uses?.startsWith("actions/upload-artifact@") && s.with?.name === "zinc-win-fast-portable",
			),
		).toBe(true);

		// The on-demand fast Linux portable job keeps the same limits.
		const pkgLinuxFast = wf.jobs["package-linux-portable"]!;
		expect(pkgLinuxFast).toBeDefined();
		expect(writes(pkgLinuxFast.permissions)).toBe(false);
		expect(pkgLinuxFast.if).toContain("inputs.release_tag == ''");
		expect(pkgLinuxFast.if).toContain("needs.gate.outputs.run_package_linux_portable == 'true'");
		expect(
			(pkgLinuxFast.steps ?? []).some(
				(s) => s.uses?.startsWith("actions/upload-artifact@") && s.with?.name === "zinc-linux-fast-portable",
			),
		).toBe(true);

		// Release job still requires both desktop packaging jobs (`package` and `macos`).
		expect(needsOf(wf.jobs.release!)).toContain("package");
		expect(needsOf(wf.jobs.release!)).toContain("macos");
		expect(wf.jobs.release!.if).toContain("needs.macos.result == 'success'");
	});

	test("gpui-rs.yml diff-gates slow citeproc-js and fuzz_rust on PRs and main pushes, excludes Windows Defender build dirs, and skips empty gpui-rs doctests", () => {
		const raw = text("gpui-rs.yml");
		const wf = parse("gpui-rs.yml");

		for (const jobId of ["test", "macos"] as const) {
			const job = wf.jobs[jobId]!;
			const stepsText = JSON.stringify(job.steps ?? []);
			expect(stepsText, `${jobId} missing PUSH_BEFORE_SHA`).toContain("PUSH_BEFORE_SHA");
			expect(stepsText, `${jobId} missing github.event.before`).toContain("github.event.before");
			expect(stepsText, `${jobId} missing run_cite_runtime`).toContain("run_cite_runtime");
			expect(stepsText, `${jobId} missing run_fuzz_rust`).toContain("run_fuzz_rust");
			expect(stepsText, `${jobId} missing -p zn-ui-tests --test ui`).toContain("-p zn-ui-tests --test ui");
		}

		for (const jobId of ["test", "package"] as const) {
			const defender = (wf.jobs[jobId]!.steps ?? []).find((s) => (s.run ?? "").includes("Add-MpPreference"));
			expect(defender, `${jobId} missing Windows Defender exclusion step`).toBeDefined();
			expect(defender!.if, `${jobId} Defender exclusion not gated on windows-latest`).toBe("matrix.os == 'windows-latest'");
			expect(defender!.run, `${jobId} Defender exclusion missing D:\\t`).toContain("D:\\t");
		}

		expect(raw).not.toContain("Run gpui-rs doctests");
		expect(raw).not.toContain("--doc");
	});

	test("gpui-rs.yml builds release packages with plain cargo and keeps the build store's keys in the test steps", () => {
		const wf = parse("gpui-rs.yml");
		const pkg = wf.jobs.package!.steps ?? [];
		expect(pkg.length).toBeGreaterThan(0);
		expect(pkg.filter((s) => /Forge/.test(s.name ?? ""))).toEqual([]);
		expect(JSON.stringify(pkg)).not.toMatch(/\bforge (build|test|check|doctor)\b|KACHE_S3/);
		expect(text("gpui-rs.yml")).not.toContain("ZN_CARGO");
		for (const [id, job] of Object.entries(wf.jobs)) {
			for (const s of job.steps ?? []) {
				if (s.run?.includes("GITHUB_ENV")) expect(s.run, `gpui-rs.yml ${id}: ${s.name}`).not.toContain("S3_");
			}
		}
	});

	test("gpui-rs.yml reuses a test job on a release only when the slow citation and fuzz suites ran in it", () => {
		const wf = parse("gpui-rs.yml");
		const marker = "Full citation and fuzz suites passed";
		for (const jobId of ["test", "macos"] as const) {
			const steps = wf.jobs[jobId]!.steps ?? [];
			const tests = steps.findIndex((s) => s.run?.includes("forge test"));
			const at = steps.findIndex((s) => s.name === marker);
			expect(tests, jobId).toBeGreaterThanOrEqual(0);
			expect(at, jobId).toBeGreaterThan(tests);
			expect(steps[at]!.if, jobId).toBe(
				"steps.cite-scope.outputs.run_cite_runtime == 'true' && steps.cite-scope.outputs.run_fuzz_rust == 'true'",
			);
		}
		const gate = (wf.jobs.gate!.steps ?? []).map((s) => s.run ?? "").join("\n");
		expect(gate).toContain(`.name == "${marker}" and .conclusion == "success"`);
	});

	test("gpui-rs.yml signs the update package list before attaching it, and fails without the key", () => {
		const steps = parse("gpui-rs.yml").jobs.release!.steps ?? [];
		const sign = steps.findIndex((s) => s.name === "Sign the update package list");
		const attach = steps.findIndex((s) => s.name === "Attach desktop packages to the release");
		expect(sign).toBeGreaterThanOrEqual(0);
		expect(attach).toBeGreaterThan(sign);
		const step = steps[sign]!;
		expect(step.if).toBeUndefined();
		expect(step.env?.ZN_UPDATE_KEY_JWK).toBe("${{ secrets.ZN_UPDATE_KEY }}");
		expect(step.run).toMatch(/-z "\$ZN_UPDATE_KEY_JWK" \]; then[\s\S]*?exit 1/);
		expect(step.run).toMatch(/"\$public" != "\$expected" \]; then[\s\S]*?exit 1/);
		for (const channel of ["win", "osx-arm64", "linux-x64"]) expect(step.run).toContain(channel);
		expect(step.run).not.toMatch(/set -x|\b(echo|cat)\b[^\n]*\$\{?(ZN_UPDATE_KEY_JWK|seed)\b/);
		expect(steps[attach]!.run).toContain("release-assets/zinc-packages.json\n");
		expect(steps[attach]!.run).toContain("release-assets/zinc-packages.json.sig\n");
	});

	test("extension.yml signs Firefox with pinned web-ext only when AMO secrets are set and never uploads an unsigned .xpi", () => {
		const steps = parse("extension.yml").jobs.extension!.steps ?? [];
		const check = steps.find((s) => s.env?.HAS_AMO_SECRETS !== undefined);
		expect(check?.if).toBe("github.event_name == 'release' || inputs.release_tag != ''");
		expect(check?.env?.HAS_AMO_SECRETS).toBe("${{ secrets.AMO_JWT_ISSUER != '' && secrets.AMO_JWT_SECRET != '' }}");
		const sign = steps.find((s) => s.run?.includes("web-ext"));
		expect(sign?.if).toContain("steps.amo-check.outputs.signed == 'true'");
		expect(sign?.run).toMatch(/bunx web-ext@\d+\.\d+\.\d+ sign/);
		expect(sign?.run).not.toContain("exit 0");
		const drop = steps.find((s) => s.run?.includes("rm -f ext-out/Zinc-Web-Firefox-*.xpi"));
		expect(drop?.if).toContain("steps.amo-check.outputs.signed != 'true'");
	});

	test("web.yml and extension.yml run the headless browser smoke test with pinned playwright-core and read-only permissions", () => {
		const web = parse("web.yml");
		const ext = parse("extension.yml");
		expect(writes(web.jobs.build!.permissions)).toBe(false);
		expect(writes(ext.jobs.extension!.permissions)).toBe(false);

		const webSmoke = (web.jobs.build!.steps ?? []).find((s) => s.run?.includes("web-smoke.ts"));
		expect(webSmoke, "web.yml missing web-smoke.ts step").toBeDefined();
		expect(webSmoke!.env?.PLAYWRIGHT_VERSION).toMatch(/^\d+\.\d+\.\d+$/);
		expect(webSmoke!.run).toContain("playwright-core@${PLAYWRIGHT_VERSION}");
		expect(webSmoke!.run).toContain("--web-dir gpui-rs/dist/web");

		const extSmoke = (ext.jobs.extension!.steps ?? []).find((s) => s.run?.includes("web-smoke.ts"));
		expect(extSmoke, "extension.yml missing web-smoke.ts step").toBeDefined();
		expect(extSmoke!.env?.PLAYWRIGHT_VERSION).toMatch(/^\d+\.\d+\.\d+$/);
		expect(extSmoke!.run).toContain("playwright-core@${PLAYWRIGHT_VERSION}");
		expect(extSmoke!.run).toContain("--extension-dir extension/dist");
	});

	test("gpui-rs.yml and verify.yml fetch SHA-256 verified zinc-citeproc-worker matching citeproc_install.rs", () => {
		const gpui = parse("gpui-rs.yml");
		const verify = parse("verify.yml");
		const gpuiRaw = text("gpui-rs.yml");

		for (const jobId of ["test", "no-default-features", "macos"] as const) {
			const stepsText = JSON.stringify(gpui.jobs[jobId]!.steps ?? []);
			expect(stepsText, `gpui-rs.yml ${jobId} missing fetch-citeproc-worker.sh`).toContain(
				"gpui-rs/scripts/fetch-citeproc-worker.sh",
			);
			expect(stepsText, `gpui-rs.yml ${jobId} missing ZN_CITEPROC_WORKER`).toContain("ZN_CITEPROC_WORKER");
		}
		expect(gpuiRaw).toContain('ZN_CITEPROC_WORKER: ""');
		expect(gpuiRaw).toContain("test ! -f gpui-rs/dist/zinc/vendor/zinc-citeproc-worker");

		for (const jobId of ["mutants-pr", "mutants-nightly-cite-runtime"] as const) {
			const stepsText = JSON.stringify(verify.jobs[jobId]!.steps ?? []);
			expect(stepsText, `verify.yml ${jobId} missing fetch-citeproc-worker.sh`).toContain(
				"gpui-rs/scripts/fetch-citeproc-worker.sh",
			);
			expect(stepsText, `verify.yml ${jobId} missing ZN_CITEPROC_WORKER`).toContain("ZN_CITEPROC_WORKER");
		}

		// Every pinned SHA-256 digest in citeproc_install.rs must appear in fetch-citeproc-worker.sh.
		const installRs = readFileSync(
			join(import.meta.dir, "..", "gpui-rs", "crates", "zn-cite-runtime", "src", "citeproc_install.rs"),
			"utf8",
		);
		const fetchSh = readFileSync(
			join(import.meta.dir, "..", "gpui-rs", "scripts", "fetch-citeproc-worker.sh"),
			"utf8",
		);
		const rustDigests = [...installRs.matchAll(/CITEPROC_JS_TARBALL_SHA256:\s*&str\s*=\s*"([0-9a-f]{64})"/g)].map(
			(m) => m[1]!,
		);
		expect(rustDigests.length).toBeGreaterThanOrEqual(4);
		for (const digest of rustDigests) {
			expect(fetchSh, `fetch-citeproc-worker.sh missing digest ${digest}`).toContain(digest);
		}
	});
});

// Unit tests for scripts/commit-lint.ts (Conventional Commits 1.0.0 validator).
import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { COMMIT_TYPES, formatIssues, isExemptMessage, stripGitNoise, validateCommitMessage } from "./commit-lint";

const rules = (msg: string) => validateCommitMessage(msg).map((i) => i.rule);

describe("stripGitNoise", () => {
	test("normalizes CRLF, removes comment lines, and stops at git scissor cut-line", () => {
		const raw = [
			"feat(sync): handle ETag 304 responses\r",
			"\r",
			"# Please enter the commit message for your changes.\r",
			"Skips redundant item downloads.\r",
			"# ------------------------ >8 ------------------------\r",
			"diff --git a/foo.rs b/foo.rs\r",
			"this line is far longer than one hundred characters and would fail body length checks if it were not stripped by the scissor line",
		].join("\n");
		expect(stripGitNoise(raw)).toBe("feat(sync): handle ETag 304 responses\n\nSkips redundant item downloads.");
	});
});

describe("validateCommitMessage — valid headers & bodies", () => {
	test("accepts every allowed commit type", () => {
		for (const type of COMMIT_TYPES) {
			expect(rules(`${type}: concise summary`)).toEqual([]);
		}
	});

	test("accepts optional scopes, breaking bang, uppercase proper nouns, and ellipsis", () => {
		expect(rules("feat(gpui-rs/reader): render PDF annotations")).toEqual([]);
		expect(rules("fix(word.addin)!: drop legacy COM signature")).toEqual([]);
		expect(rules("docs: update macOS and Word setup notes")).toEqual([]);
		expect(rules("feat: stream results...")).toEqual([]);
	});

	test("exempts git-generated merge, revert, fixup, squash, and amend headers", () => {
		for (const header of [
			"Merge pull request #42 from ABorakati/main",
			"Merge branch 'main' into feat/relicense",
			'Revert "feat: add experimental cache"',
			"fixup! fix(sync): guard timer reset",
			"squash! docs: clarify setup",
			"amend! chore: bump rust toolchain",
		]) {
			expect(isExemptMessage(header)).toBe(true);
			expect(rules(header)).toEqual([]);
		}
	});

	test("accepts multi-paragraph bodies, URLs, fenced code blocks, and trailers", () => {
		const msg = [
			"fix(cite): match CSL locale fallback",
			"",
			"Detailed explanation wrapped under 100 chars.",
			"See https://github.com/ABorakati/zinc/issues/99999999999999999999999999999999999999999999999999999999",
			"",
			"```rust",
			"let very_long_code_example_inside_a_fenced_block_is_not_rejected_for_exceeding_one_hundred_characters = true;",
			"```",
			"",
			"BREAKING CHANGE: locale selection now requires BCP-47 tags.",
			"Co-Authored-By: Example Contributor With A Very Long Display Name <example-contributor-very-long-address@users.noreply.github.com>",
		].join("\n");
		expect(rules(msg)).toEqual([]);
	});
});

describe("validateCommitMessage — rule violations", () => {
	test("rejects empty or comment-only messages", () => {
		expect(rules("")).toEqual(["empty-message"]);
		expect(rules("# only comments\n# nothing else\n")).toEqual(["empty-message"]);
	});

	test("rejects malformed headers, bad types, bad scopes, and bad spacing", () => {
		expect(rules("add dark mode")).toContain("header-format");
		expect(rules("Feat: uppercase type")).toContain("type-case");
		expect(rules("feature: unknown type")).toContain("type-enum");
		expect(rules("fix(): empty scope")).toContain("scope-empty");
		expect(rules("fix(Bad Scope): invalid scope")).toContain("scope-format");
		expect(rules("fix:missing space")).toContain("header-spacing");
		expect(rules("fix:  two spaces")).toContain("header-spacing");
		expect(rules("fix:   ")).toContain("subject-empty");
	});

	test("rejects trailing period on subject and headers over 80 chars", () => {
		expect(rules("fix: remove stray period.")).toEqual(["subject-full-stop"]);
		const eighty = "feat: " + "a".repeat(74);
		const eightyOne = "feat: " + "a".repeat(75);
		expect(eighty.length).toBe(80);
		expect(rules(eighty)).toEqual([]);
		expect(rules(eightyOne)).toEqual(["header-max-length"]);
	});

	test("requires blank line before body and enforces 100-char body wrap", () => {
		expect(rules("fix: header\nbody without blank line")).toContain("body-leading-blank");
		const okLine = "x".repeat(100);
		const longLine = "x".repeat(101);
		expect(rules(`fix: header\n\n${okLine}`)).toEqual([]);
		expect(rules(`fix: header\n\n${longLine}`)).toEqual(["body-max-line-length"]);
	});

	test("rejects empty BREAKING CHANGE footer", () => {
		expect(rules("feat!: change API\n\nBREAKING CHANGE:   ")).toContain("breaking-change-empty");
	});

	test("formats readable diagnostics with line numbers and rule ids", () => {
		const issues = validateCommitMessage("Fix: bad.");
		const text = formatIssues(issues, "Header check:");
		expect(text).toContain("Header check:");
		expect(text).toContain("[type-case]");
		expect(text).toContain("[subject-full-stop]");
		expect(text).toContain("line 1:");
	});
});

describe("CLI modes", () => {
	const script = join(import.meta.dir, "commit-lint.ts");

	test("--message exits 0 on valid input and 1 on invalid input", () => {
		const ok = Bun.spawnSync(["bun", script, "--message", "chore(ci): verify commit lint"]);
		expect(ok.exitCode).toBe(0);

		const bad = Bun.spawnSync(["bun", script, "--message", "not conventional."]);
		expect(bad.exitCode).toBe(1);
		expect(bad.stderr.toString()).toContain("header-format");
	});

	test("--file validates a commit message file", () => {
		const dir = mkdtempSync(join(tmpdir(), "zinc-commit-lint-"));
		try {
			const msgFile = join(dir, "COMMIT_EDITMSG");
			writeFileSync(msgFile, "docs: explain release steps\n\n# comment line\n", "utf8");
			const ok = Bun.spawnSync(["bun", script, "--file", msgFile]);
			expect(ok.exitCode).toBe(0);

			writeFileSync(msgFile, "bad header\n", "utf8");
			const bad = Bun.spawnSync(["bun", script, "--file", msgFile]);
			expect(bad.exitCode).toBe(1);
		} finally {
			rmSync(dir, { recursive: true, force: true });
		}
	});
});

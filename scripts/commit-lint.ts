#!/usr/bin/env bun
/**
 * Conventional Commits validator for Zinc.
 *
 * Usage:
 *   bun scripts/commit-lint.ts --file <path>      Validate a commit message file (used by .githooks/commit-msg)
 *   bun scripts/commit-lint.ts --message <text>   Validate a single message string (used for PR titles in CI)
 *   bun scripts/commit-lint.ts <base>..<head>     Validate every non-merge commit in a git revision range
 *
 * Clean-room implementation against Conventional Commits 1.0.0.
 * Acknowledgment: Andrea Alberti originally introduced Conventional Commits enforcement to Zinc.
 */
import { readFileSync } from "node:fs";

export const COMMIT_TYPES = [
	"build",
	"chore",
	"ci",
	"docs",
	"feat",
	"fix",
	"perf",
	"refactor",
	"revert",
	"style",
	"test",
] as const;

export type CommitType = (typeof COMMIT_TYPES)[number];

export interface LintOptions {
	maxHeaderLength?: number;
	maxBodyLineLength?: number;
}

export interface LintIssue {
	rule: string;
	message: string;
	line?: number;
}

const VALID_TYPE_SET: ReadonlySet<string> = new Set(COMMIT_TYPES);
const HEADER_PATTERN = /^([a-zA-Z]+)(?:\(([^()\r\n]*)\))?(!)?:(.*)$/;
const SCOPE_PATTERN = /^[a-z0-9][a-z0-9._/-]*$/;
const GIT_SCISSOR_PATTERN = /^#\s*-{4,}\s*>8\s*-{4,}\s*$/;
const EXEMPT_HEADER_PATTERNS = [
	/^Merge\b/,
	/^Revert "/,
	/^(?:fixup|squash|amend)!\s+/,
];
const TRAILER_PATTERN = /^(?:BREAKING[ -]CHANGE|[A-Za-z][A-Za-z0-9-]*)(?::\s|\s#)/;
const URL_PATTERN = /\bhttps?:\/\/\S+/;
const MD_REF_DEF_PATTERN = /^\s*\[[^\]]+\]:\s+\S+/;

/**
 * Normalize line endings and remove git commit-edit metadata (scissor cut-line
 * and comment lines starting with `#`).
 */
export function stripGitNoise(raw: string): string {
	const normalized = raw.replace(/\r\n?/g, "\n");
	const kept: string[] = [];
	for (const line of normalized.split("\n")) {
		if (GIT_SCISSOR_PATTERN.test(line)) break;
		if (line.startsWith("#")) continue;
		kept.push(line);
	}
	// Trim leading and trailing blank lines while preserving internal layout.
	while (kept.length > 0 && kept[0]!.trim() === "") kept.shift();
	while (kept.length > 0 && kept[kept.length - 1]!.trim() === "") kept.pop();
	return kept.join("\n");
}

/** Git-generated headers that bypass Conventional Commits checks. */
export function isExemptMessage(header: string): boolean {
	return EXEMPT_HEADER_PATTERNS.some((re) => re.test(header));
}

/** Validate a commit message and return any rule violations (empty = valid). */
export function validateCommitMessage(raw: string, opts: LintOptions = {}): LintIssue[] {
	const maxHeader = opts.maxHeaderLength ?? 80;
	const maxBodyLine = opts.maxBodyLineLength ?? 100;
	const cleaned = stripGitNoise(raw);
	if (!cleaned) {
		return [{ rule: "empty-message", message: "Commit message must not be empty.", line: 1 }];
	}

	const lines = cleaned.split("\n");
	const header = lines[0]!;
	if (isExemptMessage(header)) return [];

	const issues: LintIssue[] = [];
	const match = HEADER_PATTERN.exec(header);

	if (!match) {
		issues.push({
			rule: "header-format",
			message: `Header must follow "type(scope): subject" (allowed types: ${COMMIT_TYPES.join(", ")}).`,
			line: 1,
		});
	} else {
		const [, rawType = "", rawScope, _bang, rawRest = ""] = match;

		if (rawType !== rawType.toLowerCase()) {
			issues.push({
				rule: "type-case",
				message: `Commit type "${rawType}" must be lowercase.`,
				line: 1,
			});
		} else if (!VALID_TYPE_SET.has(rawType)) {
			issues.push({
				rule: "type-enum",
				message: `Unknown commit type "${rawType}". Expected one of: ${COMMIT_TYPES.join(", ")}.`,
				line: 1,
			});
		}

		if (rawScope !== undefined) {
			if (rawScope.length === 0) {
				issues.push({
					rule: "scope-empty",
					message: "Scope parentheses must not be empty; omit them if there is no scope.",
					line: 1,
				});
			} else if (!SCOPE_PATTERN.test(rawScope)) {
				issues.push({
					rule: "scope-format",
					message: `Scope "${rawScope}" must use lowercase letters, digits, ".", "_", "/", or "-".`,
					line: 1,
				});
			}
		}

		if (!rawRest.startsWith(" ")) {
			issues.push({
				rule: "header-spacing",
				message: 'Add a single space after ":" before the subject.',
				line: 1,
			});
		} else if (rawRest.startsWith("  ")) {
			issues.push({
				rule: "header-spacing",
				message: 'Use only a single space after ":" before the subject.',
				line: 1,
			});
		}

		const subject = rawRest.trim();
		if (subject.length === 0) {
			issues.push({
				rule: "subject-empty",
				message: "Commit subject after \": \" must not be empty.",
				line: 1,
			});
		} else if (subject.endsWith(".") && !subject.endsWith("...")) {
			issues.push({
				rule: "subject-full-stop",
				message: "Commit subject must not end with a trailing period.",
				line: 1,
			});
		}
	}

	if (header.length > maxHeader) {
		issues.push({
			rule: "header-max-length",
			message: `Header is ${header.length} characters (maximum is ${maxHeader}).`,
			line: 1,
		});
	}

	if (lines.length > 1) {
		if (lines[1]!.trim() !== "") {
			issues.push({
				rule: "body-leading-blank",
				message: "Separate the header from the body with a blank line.",
				line: 2,
			});
		}

		let inCodeFence = false;
		for (let i = 1; i < lines.length; i++) {
			const line = lines[i]!;
			const lineNo = i + 1;

			if (/^\s*```/.test(line)) {
				inCodeFence = !inCodeFence;
				continue;
			}
			if (inCodeFence) continue;

			const breakingMatch = /^BREAKING[ -]CHANGE:(.*)$/.exec(line);
			if (breakingMatch && breakingMatch[1]!.trim().length === 0) {
				issues.push({
					rule: "breaking-change-empty",
					message: "BREAKING CHANGE footer must include a description.",
					line: lineNo,
				});
			}

			if (
				line.length > maxBodyLine &&
				!URL_PATTERN.test(line) &&
				!MD_REF_DEF_PATTERN.test(line) &&
				!TRAILER_PATTERN.test(line)
			) {
				issues.push({
					rule: "body-max-line-length",
					message: `Line ${lineNo} is ${line.length} characters (maximum is ${maxBodyLine}; URLs, code blocks, and trailers are exempt).`,
					line: lineNo,
				});
			}
		}
	}

	return issues;
}

/** Format validation issues for terminal or CI output. */
export function formatIssues(issues: readonly LintIssue[], label?: string): string {
	const prefix = label ? `${label}\n` : "";
	return (
		prefix +
		issues
			.map((issue) => {
				const loc = issue.line !== undefined ? `line ${issue.line}: ` : "";
				return `  - [${issue.rule}] ${loc}${issue.message}`;
			})
			.join("\n")
	);
}

interface GitCommitEntry {
	sha: string;
	message: string;
}

function readGitRange(range: string): GitCommitEntry[] {
	const proc = Bun.spawnSync(
		["git", "--no-pager", "log", "--no-merges", "--format=%H%x1f%B%x1e", range],
		{ stdout: "pipe", stderr: "pipe" },
	);
	if (proc.exitCode !== 0) {
		const err = proc.stderr.toString().trim() || `git log exited with status ${proc.exitCode}`;
		throw new Error(`Failed to read commit range "${range}": ${err}`);
	}
	const raw = proc.stdout.toString();
	const entries: GitCommitEntry[] = [];
	for (const chunk of raw.split("\x1e")) {
		const trimmed = chunk.trim();
		if (!trimmed) continue;
		const sep = trimmed.indexOf("\x1f");
		if (sep === -1) continue;
		entries.push({
			sha: trimmed.slice(0, sep),
			message: trimmed.slice(sep + 1),
		});
	}
	return entries;
}

function usageError(): never {
	console.error(
		"Usage:\n" +
			"  bun scripts/commit-lint.ts --file <path>\n" +
			"  bun scripts/commit-lint.ts --message <text>\n" +
			"  bun scripts/commit-lint.ts <base>..<head>",
	);
	process.exit(2);
}

function runCli(argv: string[]): number {
	if (argv.length === 0) usageError();

	if (argv[0] === "--file") {
		const filePath = argv[1];
		if (!filePath || argv.length !== 2) usageError();
		let text: string;
		try {
			text = readFileSync(filePath, "utf8");
		} catch (err) {
			console.error(`Could not read commit message file "${filePath}": ${(err as Error).message}`);
			return 2;
		}
		const issues = validateCommitMessage(text);
		if (issues.length > 0) {
			console.error(formatIssues(issues, `Invalid commit message in ${filePath}:`));
			return 1;
		}
		return 0;
	}

	if (argv[0] === "--message") {
		const msg = argv[1];
		if (msg === undefined || argv.length !== 2) usageError();
		const issues = validateCommitMessage(msg);
		if (issues.length > 0) {
			console.error(formatIssues(issues, `Invalid commit message "${msg.split(/\r?\n/)[0]}":`));
			return 1;
		}
		return 0;
	}

	if (argv.length === 1 && argv[0]!.includes("..")) {
		let commits: GitCommitEntry[];
		try {
			commits = readGitRange(argv[0]!);
		} catch (err) {
			console.error((err as Error).message);
			return 2;
		}
		let failed = false;
		for (const commit of commits) {
			const issues = validateCommitMessage(commit.message);
			if (issues.length > 0) {
				failed = true;
				const firstLine = stripGitNoise(commit.message).split("\n")[0] ?? "";
				console.error(formatIssues(issues, `Commit ${commit.sha.slice(0, 8)} ("${firstLine}"):`));
			}
		}
		return failed ? 1 : 0;
	}

	usageError();
}

if (import.meta.main) {
	process.exit(runCli(process.argv.slice(2)));
}

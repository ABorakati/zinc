// Tests the current change on a GitHub machine and prints what failed. Your computer builds nothing, so any number of
// workspaces can do this at the same time.
//
//   bun scripts/quick-test.ts -p zn-chat-ui
//   bun scripts/quick-test.ts -p zn-ui-tests --test ui keyboard_shortcuts::
//   bun scripts/quick-test.ts --core -p zn-sync
//
// It pushes the current change to the branch `quick/<folder name>` and starts .github/workflows/quick.yml on it.
import { $ } from "bun";
import { basename } from "node:path";

const REPO = "ABorakati/zinc";
const args = process.argv.slice(2);
const core = args[0] === "--core";
if (core) args.shift();
if (!args.length) {
	console.error('usage: bun scripts/quick-test.ts [--core] -p <crate> [cargo test arguments]');
	process.exit(2);
}

const started = Date.now();
const root = (await $`jj root`.text()).trim();
const branch = `quick/${basename(root.replaceAll("\\", "/"))}`;
await $`jj bookmark set ${branch} -r @ --allow-backwards`.quiet();
await $`jj git push --bookmark ${branch} --allow-empty-description`.quiet();
const sha = (await $`jj log --no-graph -r @ -T commit_id`.text()).trim();

const out = await $`gh workflow run quick.yml -R ${REPO} --ref main -f ref=${sha} -f workspace=${core ? "core/native" : "gpui-rs"} -f args=${args.join(" ")}`.text();
const run = out.match(/runs\/(\d+)/)?.[1];
if (!run) throw new Error(`GitHub gave no run number: ${out}`);
console.log(`https://github.com/${REPO}/actions/runs/${run}`);

let result = { status: "", conclusion: "" };
while (result.status !== "completed") {
	await Bun.sleep(10_000);
	// A failed request is only a missed look: ask again.
	const look = await $`gh run view ${run} -R ${REPO} --json status,conclusion`.quiet().nothrow();
	if (look.exitCode === 0) result = JSON.parse(look.stdout.toString());
}

const job = (await $`gh api repos/${REPO}/actions/runs/${run}/jobs --jq .jobs[0].id`.text()).trim();
const log = (await $`gh api --allow-escape-sequences repos/${REPO}/actions/jobs/${job}/logs`.quiet().nothrow().text())
	.split(/\r?\n/)
	.map((l) => l.replace(/^\S+Z /, "").replace(/\x1b\[[0-9;]*m/g, ""));
const at = log.findIndex((l) => /^\s*(Compiling|Finished|error)/.test(l));
const shown = new Set<number>();
log.forEach((l, i) => {
	if (i < at) return;
	const context = /^error(\[|:)|panicked at/.test(l) ? 12 : /^\s*(FAIL|Summary|Finished|TIMEOUT)\b|^forge: \d+ units/.test(l) ? 0 : -1;
	for (let k = 0; k <= context; k++) shown.add(i + k);
});
console.log([...shown].sort((a, b) => a - b).slice(0, 200).map((i) => log[i]).join("\n"));
console.log(`${result.conclusion} after ${Math.round((Date.now() - started) / 1000)} s`);
process.exit(result.conclusion === "success" ? 0 : 1);

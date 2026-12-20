// `bun run lint [args]`: runs `bun lint` (rules in bunfig.toml [lint]).
// --no-script avoids recursing into package.json's "lint" script.
if (Bun.semver.order(Bun.version, "1.5.0") < 0) {
	console.error(`bun lint requires Bun 1.5.0 or newer (running ${Bun.version}).`);
	process.exit(2);
}
const args = process.argv.slice(2);
const proc = Bun.spawn([process.execPath, "lint", "--no-script", ...(args.length ? args : ["."])], {
	cwd: `${import.meta.dir}/..`,
	stdio: ["inherit", "inherit", "inherit"],
});
process.exit(await proc.exited);

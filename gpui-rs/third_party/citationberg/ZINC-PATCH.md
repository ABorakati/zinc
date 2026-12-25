# Zinc's copy of citationberg 0.6.1

Copied from the crates.io package. It exists only to use `quick-xml` 0.41, which fixes
RUSTSEC-2026-0194 and RUSTSEC-2026-0195.

## What differs from the published package

- `Cargo.toml`: `quick-xml` is `0.41` instead of `0.38.1`, and a comment at the top says so.
- `ZINC-PATCH.md`: this file.
- Left out: `.cargo-ok`, `.cargo_vcs_info.json`, `.github/`, `.gitignore`, `Cargo.lock`,
  `Cargo.toml.orig` and `rustfmt.toml`.

Every other file is the same, including `LICENSE-APACHE`, `LICENSE-MIT` and `NOTICE`.

## When to remove it

When crates.io has a `citationberg` with `quick-xml` 0.41 or newer and a `hayagriva` that uses it
without changing what Zinc prints. In December 2026, `hayagriva` 0.10.1 changed 57 of 123 test
citations and bibliographies.

Then delete this folder, the `citationberg` line under `[patch.crates-io]` in `gpui-rs/Cargo.toml`
and `core/native/Cargo.toml`, and its name in `scripts/third-party-licenses.ts`. Run that script
again.

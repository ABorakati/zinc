---
name: use-forge-locally
description: Local builds and tests on the maintainer's Windows computer run through Forge, not plain cargo
metadata:
  node_type: memory
  type: feedback
  modified: 2026-12-25T00:00:00.000Z
---

The maintainer said "use forge" (2026-12-25) after agents compiled the same crates again in new build folders.

**How to apply:** Forge 0.2.4 is on the PATH. Set `FORGE_EXPERIMENTAL_WINDOWS=1` and `RUSTUP_TOOLCHAIN=1.101.0`, then use `forge check`, `forge build` and `forge nextest run` in place of `cargo`. Give each worktree its own `--target-dir`; the main one is `C:/dev/cache/forge-target`.

**Why it helps:** its store is shared by all build folders. In an empty folder, the tests of `zn-wasm-runtime` took 356 of 390 compiled units from the store and were built in 4 minutes.

**Not for:** release builds and timings, because Forge replaces LLVM and does not optimise. Use the build GitHub makes (see [[dev-build-folder]]).

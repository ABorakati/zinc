# Verification: mutation testing and model checking

Two tools check that the pure-Rust core tests are strong, not only present.

| Tool | Question it answers | Scope |
| --- | --- | --- |
| `cargo-mutants` | Do the tests fail when the code is wrong? | `core/native/crates/*` (start with `zn-bbt`, `zn-sync`) |
| `cargo kani` | Does a property hold for all inputs, not only the tested ones? | Functions with `#[cfg(kani)] mod kani_proofs;` |

Neither tool runs in the required CI checks. Both are opt-in and slow.

## Mutation testing with cargo-mutants

`cargo-mutants` copies the source tree, changes one operator, constant or function body at a time, and
runs the tests. A mutant that no test fails on is called *missed*. A missed mutant is either a real test gap
or an equivalent change (the behaviour is identical, so no test can see it).

### Install

```powershell
cargo install cargo-mutants --locked --version 27.1.0
```

### Run

The workspace root is `core/native`, so pass `--dir core/native`. Shared exclusions (Kani modules, test files,
generated code) live in `core/native/.cargo/mutants.toml`.

```powershell
# Use a private target dir: cargo-mutants rebuilds the crate once per mutant.
$env:CARGO_TARGET_DIR = "$HOME/.cache/zinc-verify-target/mutants"

# List the mutants without running them.
cargo mutants --dir core/native -p zn-bbt --list

# Full run for one crate (hours for the large crates).
cargo mutants --dir core/native -p zn-bbt --test-tool=cargo --no-shuffle --timeout 120 -j 2

# Fast loop: one source file, or only mutants in functions matching a regex.
cargo mutants --dir core/native -p zn-bbt --test-tool=cargo -F src/types.rs
cargo mutants --dir core/native -p zn-bbt --test-tool=cargo -f src/formula.rs -F 'pad_year'
```

Use `-p <crate>`, never the whole workspace. Run only one `cargo-mutants` per target dir at a time.

### Read the result

Results go to `mutants.out/` in the current directory. The useful files:

- `mutants.out/missed.txt`: mutants that no test caught. Triage these.
- `mutants.out/caught.txt`, `timeout.txt`, `unviable.txt`: the other outcomes.
- `mutants.out/outcomes.json`: counts for scripts.

Exit codes: `0` all caught, `2` some missed, `3` some tests timed out, `4` the unmutated baseline fails.

Score = caught / (caught + missed + timeout). Unviable mutants (the mutated code does not compile) do not count.

### Triage

For every missed mutant, decide:

1. **Real gap**: a boundary, comparison, off-by-one, or arithmetic change that a test could observe. Add a test
   that asserts the exact output. Put it in `<crate>/tests/mutants_*.rs`.
2. **Equivalent**: the change cannot alter behaviour (for example, `<` to `<=` where equality is impossible).
   Leave it, and note why in the PR.
3. **Not worth testing**: debug formatting, logging, or code that needs a database or network. Exclude it in
   `core/native/.cargo/mutants.toml` with `exclude_re` or `exclude_globs`.

Do not add the `mutants` crate as a dependency to mark functions. Use the config file instead.

### CI

`.github/workflows/mutants.yml` runs weekly and on demand (`workflow_dispatch`). It never blocks merges. The
mutation report is uploaded as the `mutants-<run id>` artifact.

## Model checking with Kani

`cargo kani` proves properties for every input within a bound, using a bounded model checker (CBMC). Use it for small
pure functions: arithmetic, index math, state machines, parsers' length rules.

### Install

```powershell
cargo install --locked kani-verifier
cargo kani setup
```

Kani runs on Linux and macOS. On Windows, run it in WSL.

### Run

```powershell
cargo kani --manifest-path core/native/Cargo.toml -p <crate>
cargo kani --manifest-path core/native/Cargo.toml -p <crate> --harness <harness_name>
```

Harnesses are `#[kani::proof]` functions in a `kani_proofs.rs` module that is only compiled with `#[cfg(kani)]`.
Normal builds and `cargo-mutants` never see them.

## Kani harnesses

<!-- The parent adds the harness list for zn-bbt, zn-sync and the ZotMoov crate here. -->

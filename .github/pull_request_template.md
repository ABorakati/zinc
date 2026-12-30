<!-- What each point means: CONTRIBUTING.md, "What a pull request needs". Delete the points that do not apply to a small change. -->

## What changes for the user


## How I tested it

<!-- Commands and results. Systems you ran it on: Windows, macOS, Linux (Wayland or X11), browser. What you did not test. -->


## Checklist

- [ ] **AI review:** a current frontier model reviewed the whole diff. Model: … I fixed or answered every finding below.
- [ ] **Style:** it uses Zinc's existing helpers, components and crates.
- [ ] **Dependencies:** none added, or the reason, licence, size and `wasm32` support are below.
- [ ] **Tests:** the new ones fail without this change, and the whole test suite passes. A changed screen has a UI test.
- [ ] **Fuzzing:** anything that reads outside input has a fuzz target, run with 5,000 cases, or there is none.
- [ ] **Proofs:** `unsafe`, SIMD and sync or citation rules have a proof, Miri or a property test, and the existing proofs still pass, or there are none.
- [ ] **Benchmarks:** before and after with a large library, for everything this could affect (start-up, scrolling, search, opening a PDF, citations, sync, idle work), or this cannot affect speed or size because …
- [ ] **Memory:** before and after, at the start, after moving through 100 papers and after closing PDFs, or this keeps nothing in memory and starts nothing. A new cache has a limit in bytes.
- [ ] **Pictures:** before and after, light and dark, a GIF for movement, or nothing visible changes.
- [ ] **Changelog:** one bullet under `[Unreleased]`, in plain words.

## Open findings, new dependencies, numbers and pictures


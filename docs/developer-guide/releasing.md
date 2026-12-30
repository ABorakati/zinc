# Releasing

How a commit becomes release files, and how installed copies pick them up. GitHub Actions builds and attaches every file; nothing is built on a release machine. Packaging by hand is described in [Building](building.md) and `gpui-rs/scripts/PACKAGING.md`; the user-facing side of updates is in [Updates](../user-guide/updates.md).

## What a release runs

Publishing a GitHub release starts two workflows. The tag gives the version (`v0.9.0` is `0.9.0`). Publish beta builds as GitHub pre-releases tagged like `v0.9.0-beta.1`; installed copies on the **Beta** update channel follow those pre-releases. Publish betas as GitHub pre-releases tagged like `v0.9.0-beta.1` so users on the **Beta** update channel receive them while **Stable** stays on regular releases.

| Workflow | Attaches to the release |
| --- | --- |
| `.github/workflows/gpui-rs.yml` | Windows (`Zinc-win-Setup.exe`, portable ZIP), macOS (`.pkg`, portable ZIP) and Linux (`.AppImage`, `.tar.gz`) packages, the `.nupkg` update packages, the update feeds `releases.win.json`, `releases.osx-arm64.json` and `releases.linux-x64.json`, the signed package list `zinc-packages.json` with `zinc-packages.json.sig`, `assets.*.json`, `RELEASES`, and `.sha256` and `.version` files |
| `.github/workflows/extension.yml` | `Zinc-Web-Chrome-<v>.zip`, `Zinc-Web-Firefox-<v>.xpi` and `firefox-updates.json` (see [Releasing the browser extension](extension-release.md)) |

Both check that the release tag points to the commit they build, before building and again before attaching.

`gpui-rs.yml` builds the packages with plain `cargo` and no shared build store. Its test jobs compile with Forge. A test job is skipped on a release only when an earlier run on the same commit passed it **with** the slow citation and fuzz suites (its step "Full citation and fuzz suites passed" ran). The release job refuses to attach anything unless all three update feeds contain the tag's version.

## Secrets and variables

| Name | Needed for |
| --- | --- |
| `ZN_UPDATE_KEY` | Signing the update package list. **A release fails without it**, because installed copies refuse an unsigned release |
| `AMO_JWT_ISSUER`, `AMO_JWT_SECRET` | Signing the Firefox add-on. Without them a release has no Firefox package, because Firefox refuses unsigned add-ons; the Chrome/Edge package is still attached |
| `KACHE_S3_BUCKET`, `KACHE_S3_ENDPOINT`, `KACHE_S3_ACCESS_KEY_ID`, `KACHE_S3_SECRET_ACCESS_KEY` | Optional build cache for test jobs |
| `KACHE_S3_READONLY_ACCESS_KEY_ID`, `KACHE_S3_READONLY_SECRET_ACCESS_KEY` | The same cache for pull requests. Make this key read-only at the store. Without it, pull requests build without the cache |
| Variable `ZN_UPDATE_PUBKEY` | Optional. The public key built into the packages. Unset or empty: the key committed in `gpui-rs/assets/update-pubkey.txt` |
| Variable `ZN_UPDATE_URL` | Only the signed-feed updater (below) |

To add the signing key, put the private key file that matches the public key (`release-key.private.json`, a JSON key with a `d` value) in the repository secret. Keep the file off shared machines and out of the repository:

```
gh secret set ZN_UPDATE_KEY -R ABorakati/zinc < release-key.private.json
```

## Release checklist

1. Check that `main` is green in CI (`gpui-rs.yml`, `ci.yml`, `deny.yml`) and run the checks in [Testing](testing.md).
2. Write the [release notes](#release-notes).
3. Build candidate packages and look at them: `gh workflow run gpui-rs.yml -f version=<version>`. Install the candidate from the run's artifacts and use it. Compare its speed and memory with the last release: opening Zinc, scrolling, selecting, search and opening a PDF ([Benchmarks](https://github.com/ABorakati/zinc/blob/main/CONTRIBUTING.md#benchmarks)).
4. Tag that commit `v<version>` and publish the GitHub release. The release runs build and attach the files.
5. Check that both workflows passed and every file above is on the release.
6. Update `version` and `released` in `website/src/lib/release.ts` (also `webVersion` when the release has the Chrome package, and `firefoxWebVersion` when it has the signed Firefox one), then push. `web.yml` publishes the site.

To attach files to a release that exists already, run the workflows by hand from the tag:

```
gh workflow run gpui-rs.yml --ref v<version> -f release_tag=v<version>
gh workflow run extension.yml --ref v<version> -f release_tag=v<version>
```

`gpui-rs.yml` also accepts `-f promote_run_id=<run id>` with `release_tag`: it attaches the packages of that finished run instead of building them again. The run must have succeeded on the same commit, with the release's version.

To publish finished packages without building them again, create the tag, keep the release a draft, and run both workflows from the tag as above, with `promote_run_id` for `gpui-rs.yml`. Publish the draft when all files are attached, then cancel the two runs that publishing starts: they would replace the tested packages. The `homebrew` job cannot read a draft, so run that job again after publishing.

The release job also points the Homebrew cask in [`ABorakati/homebrew-tap`](https://github.com/ABorakati/homebrew-tap) at the new version. It needs the `HOMEBREW_TAP_TOKEN` secret: a fine-grained token with Contents read and write on that repository only. Without it the job warns and leaves the cask as it is.

## Release notes

Release notes are sourced from the matching version section in root `CHANGELOG.md` ([Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html)). When cutting a release:

1. Check every merged pull request since the previous tag and credit external contributors in `CHANGELOG.md` using plain `@handle` mentions (without backticks so GitHub Release pages link and tag them) alongside PR numbers, both inline on each bullet and in a `### Contributors` subsection at the end of the release entry.
2. Move `## [Unreleased]` to `## [<version>] - <YYYY-MM-DD>` and open a fresh `## [Unreleased]` section above it.
3. Update the comparison links at the bottom of `CHANGELOG.md` (`[unreleased]` to `compare/v<version>...HEAD`, plus `[<version>]` to `compare/v<previous>...v<version>`).
4. Add pictures for the two to four changes that people notice most (see below).
5. Paste that section (including `### Contributors`) into the GitHub release description.

A picture goes on its own line under its entry, indented by two spaces, with an empty line around it. The same line shows it on GitHub and in **What's New**:

```
- **Two pages side by side:** a new button on the preview shows two pages.

  ![The preview with two pages](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.9.6-two-pages.webp)
```

- Take it from a made-up library at 200% scaling, crop it to the part that changed (at most 1080 pixels wide), and save it as WebP of at most 60 KB in `gpui-rs/assets/whats-new/<version>-<name>.webp`. For example: `ffmpeg -i shot.png -vf crop=1080:376:1708:240 -c:v libwebp -quality 90 out.webp`.
- List it with its size in `RELEASE_PICTURES` (`gpui-rs/crates/zn-ui-state/src/backend/whats_new.rs`): the pictures are built into Zinc, so What's New needs no network. A test fails when one is missing or no longer used.
- Push the picture to `main` before you publish the release, because GitHub loads it from there. Never delete the file: old release pages still use it.

## How installed copies update

Copies installed by the packages above update with Velopack. They read `releases.<platform>.json` from `https://github.com/ABorakati/zinc/releases/latest/download`, so publishing a release is what offers it to users.

The feeds themselves are not signed. What is signed is `zinc-packages.json`, the list of every package in the three feeds with its version, size and SHA-256; `zinc-packages.json.sig` is the base64 Ed25519 signature of that file. Zinc installs a package only when the signature verifies against the key built into it and the download matches its entry. Updates download the full package (no deltas).

The release job writes and signs the list. It takes the platforms from the feeds that are there, and fails when one of the three is missing, when `ZN_UPDATE_KEY` is unset, or when the key does not match the public key the packages embed.

### Trying a signed update locally

Never use the release key for this; make a test key.

1. Make a test key and keep its public half: `$env:ZN_UPDATE_PUBKEY = bun gpui-rs/scripts/sign-update-list.ts new-key <folder>\test-key.json`.
2. In the same shell, build the first copy, so that it embeds the test key. Build the second copy too.
3. Run `pwsh -NoProfile -File gpui-rs/scripts/velopack-trial.ps1 -Build1 <dir> -Build2 <dir> -SigningKey <folder>\test-key.json`. It packs both, signs the releases folder and installs the first one.
4. Follow the steps it prints.

To sign a releases folder you made another way: `bun gpui-rs/scripts/sign-update-list.ts sign <folder>\test-key.json <releases folder>`.

Zinc also has an updater for installs that Velopack does not manage, which reads an Ed25519-signed `latest.json`. The workflows publish no `latest*.json`, so those installs are updated by hand.

## Code signing

| Platform | Release builds today |
| --- | --- |
| Windows | Not signed, so SmartScreen warns. The packaging scripts sign when `ZN_SIGN_CERT` is set (`ZN_SIGN_PASSWORD`, `ZN_SIGN_TIMESTAMP`; see `gpui-rs/scripts/PACKAGING.md`), but the workflow sets none |
| macOS | Signed ad hoc and not notarised. `ZN_MACOS_SIGN_IDENTITY` or `APPLE_SIGN_IDENTITY` selects a real identity; the workflow sets neither |
| Linux | Not signed |

## Build provenance attestations

The desktop packages and the extension archives carry a [build provenance attestation](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations): a statement, signed through GitHub's OIDC token and recorded in Sigstore's public log, that a given workflow built the file from a given commit. Check one with `gh attestation verify <file> -R ABorakati/zinc`. The update feeds, the package list and the checksum files have none.

## Website

The website, with this documentation, is published on GitHub Pages at https://aborakati.github.io/zinc/ by `web.yml` on every push to `main` that changes it. The workflow builds the site under the base path `/zinc/` and its `pages` job deploys it (the repository's Pages source is "GitHub Actions").

Every action in the workflows is pinned to a full commit with its version in a comment (`scripts/workflows.test.ts` checks this); to update one, look up the new commit of its release tag and change both.

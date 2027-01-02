# Code Signing Policy

Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

## Team roles

All roles below are held by GitHub users with multi-factor authentication (MFA) enabled:

- **Authors / Committers:** [@ABorakati](https://github.com/ABorakati)
- **Reviewers:** [@ABorakati](https://github.com/ABorakati)
- **Approvers:** [@ABorakati](https://github.com/ABorakati)

External contributors may submit pull requests against [ABorakati/zinc](https://github.com/ABorakati/zinc). Every pull request is reviewed by a Reviewer before merge; no external contributor has direct push access to release branches or approval rights in SignPath.

## Build provenance

Official signed Windows binaries are built exclusively from the public repository [https://github.com/ABorakati/zinc](https://github.com/ABorakati/zinc) on GitHub-hosted `windows-latest` runners via [`.github/workflows/gpui-rs.yml`](.github/workflows/gpui-rs.yml). Signed release artifacts are never compiled or signed on developer workstations.

Signed Windows binaries in each release:

- `zinc-gpui.exe` — Windows desktop starter
- `zinc_app.dll` — Zinc desktop application library
- `bin/zinc.exe` — Zinc command-line tool
- `connector/zinc-host.exe` — Browser connector native-messaging host
- `word/addin/ZoteroNextWord.dll` — Microsoft Word COM add-in
- `Zinc-win-Setup.exe` — Velopack per-user installer

Bundled Microsoft runtime libraries (`vcruntime140.dll`, `vcruntime140_1.dll`, `Microsoft.Web.WebView2.*.dll`, `WebView2Loader.dll`) retain Microsoft's original digital signatures and are not re-signed.

## Privacy policy

Zinc is a local-first reference manager and does not collect telemetry, analytics, or crash reports, nor does it transmit your library or personal data to Zinc or its maintainer.

Network requests occur only for user-initiated or user-enabled features, such as:

- Syncing with [zotero.org](https://www.zotero.org) when you configure a Zotero account.
- Fetching bibliographic metadata, full-text links, or website favicons from scholarly and publisher services (for example CrossRef, OpenAlex, PubMed, arXiv, Unpaywall, or DOI resolvers) when you add or look up items.
- Checking GitHub Releases (`https://github.com/ABorakati/zinc/releases`) for application updates when automatic update checks are enabled.
- Calling third-party AI or text-to-speech providers that you explicitly configure and opt into in Settings.

# Releasing the browser extension

Zinc Web is the browser extension in `extension/`: it saves pages, and its library tab is the Zinc app compiled to WebAssembly (read-only). `.github/workflows/extension.yml` builds it for Chrome/Edge and Firefox. The desktop packages are in [Releasing](releasing.md).

## What the workflow does

- **When:** pushes to `main` and pull requests that touch `extension/`, `gpui-rs/`, `core/native/`, `connector-host/` or the workflow; a published release; and by hand (`workflow_dispatch`, optionally with `release_tag` for a release that exists).
- **Every run:** tests the extension, builds the library page and keeps both unpacked builds as artifacts.
- **For a release:** also checks that the tag points to the commit, attests the archives, and attaches `Zinc-Web-Chrome-<v>.zip`. When `AMO_JWT_ISSUER` and `AMO_JWT_SECRET` are set, it also signs the Firefox add-on through AMO (unlisted channel) and attaches `Zinc-Web-Firefox-<v>.xpi` and `firefox-updates.json`; without those secrets, unsigned Firefox files are skipped so Chrome/Edge releases still succeed.

The version comes from the tag: `v0.4.4` is `0.4.4`, and `v0.4.4-beta.1` is manifest version `0.4.4.1` with `version_name` `0.4.4-beta.1`.

## Building locally

```
cd extension && bun install && cd ..
bash gpui-rs/scripts/build-wasm-app.sh --target extension --release
bun extension/build.ts --library gpui-rs/dist/extension --version 0.4.4 --zip ext-out/Zinc-Web-Chrome-0.4.4.zip
```

Add `--firefox` for the Firefox build.

## The extension id

The `key` in `extension/manifest.json` gives every unpacked install the id `pakgagonakcalfbmckaolkpidcojacaf`. The desktop app and `connector-host/install.ps1` let only that id reach the native-messaging host, so do not change the key. `extension/test/manifest.test.ts` checks that the key and the app's id match. The Firefox build drops the key; Firefox uses the id in `browser_specific_settings`.

## Updates

- **Firefox:** a signed add-on checks `firefox-updates.json` on the latest release.
- **Unpacked Chrome/Edge with the desktop app (0.9.4 or later):** the app keeps an unpacked copy in one fixed folder and updates it with the app. The popup checks `manifest.json` on disk and shows a **Reload** button when the files change. Keep **Developer mode** on. When switching from a manually unzipped folder, load the new folder without removing the old one first so browser storage is kept. Uninstalling Zinc leaves the folder in place for browser-only mode.
- **Unpacked Chrome/Edge without the desktop app:** the browser cannot update it. Unpack the new zip over the folder, then click **Reload** in the popup or on the extensions page.
- **Store installs:** the browser updates them after you upload a new version.

## Store uploads

Nothing uploads to a store automatically, and no store listing exists yet.

1. Open a Chrome Web Store developer account or a Microsoft Partner Center account for Edge Add-ons.
2. Build the store zip: the local build above with `--store`, which removes the `key` (the stores refuse it).
3. Upload it as an **unlisted** (Edge: hidden) item and submit it for review.
4. Copy the item id each store assigns into `$KnownExtensionIds` in `connector-host/install.ps1`, and into the ids the desktop app allows. Until then a store install cannot reach the native-messaging host.
5. For each later release, upload a new store zip with a higher `version`.

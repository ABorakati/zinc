# Updates

Zinc can check a signed feed, download the update, verify it and install it: on Windows it runs the installer silently, on Linux it replaces its AppImage file, and on macOS it replaces Zinc.app.

Releases are signed with a release key, and the app has the matching public key built in. The feed it reads by default is the latest GitHub release (`https://github.com/ABorakati/zinc/releases/latest/download/latest.json`), so there is nothing to set up. Downloads need no GitHub sign-in.

Versions 0.1.11 and later update themselves. Earlier versions cannot: install a newer release over them by hand ([Install](install.md)). You can always install by hand. A build without the public key never updates.

## Settings

Under **Settings > Updates**:

| Setting | Meaning |
| --- | --- |
| Current version | The version of Zinc installed on this computer. |
| Update channel | **Stable** receives verified releases; **Beta** receives early previews of new features. |
| Check for updates | Checks now. This works even when automatic checks are off. |
| Automatic update check | On by default. Checks on startup and once daily. Off means nothing is requested. |
| Automatic downloads | Off by default. Downloads an update in the background as soon as one is found; it still installs only when you restart Zinc. |

A development build (run from source) is never offered an update.

## What you see

When a newer version exists, both the popup toast and the notification bell tray show the update with direct actions:

- **Download** — starts fetching the update right away, with a live progress bar showing percentage and downloaded size.
- **Restart to Update** — appears once the download completes and verifies. Waits for pending writes, closes the database, installs the update, and restarts Zinc automatically.
- **Release notes** — opens the notes for the new release.
- **Ignore for now** — dismisses the prompt until the next check or version.

How the update is installed:

- **Windows**: the installer runs silently in place. The Microsoft Word add-in is staged into an external versioned folder (`%LOCALAPPDATA%\zinc-word-addin\`) outside Zinc's app folder, so auto-updates apply cleanly even while Word documents are open. If another process locks an application file, pre-restart lock detection keeps the downloaded update ready to retry without re-downloading.
- **Linux**: the new AppImage is downloaded into the same folder as the one you run, as a hidden `.zinc-update-<version>.AppImage.download` file. When Zinc quits it takes the place of the old file, under the old file's name. So Zinc must be started from its AppImage, and you must be able to write to that folder.
- **macOS**: the new Zinc.app is downloaded and unpacked into a hidden `.zinc-update` folder next to Zinc.app. When Zinc quits, a small helper swaps the two apps and removes the folder. So Zinc must be in a folder you can write to, such as Applications, and not opened from the disk image.
- **macOS, installed from `Zinc-osx-arm64-Setup.pkg`**: the installer puts Zinc.app in Applications as the system's, not yours, so the first **Restart to Update** asks for an administrator password. The updated Zinc.app is then yours, and later updates don't ask.

If Zinc cannot replace itself (it is not running from an AppImage, or the folder is read-only), it still tells you about the new version, says why it cannot install it, and you install it by hand.

After an update, the new version uses its own files (the PDF library, the translators and the reader pages), not those of the install it replaced.

The browser connector has its own signed feed, `latest-extension.json`, separate from the app's.

## Safety

- The feed is a manifest signed with an Ed25519 key. The app only accepts a manifest that verifies against the public key built into it.
- The download is resumable. Zinc saves it in its `updates` folder under `%LOCALAPPDATA%` on Windows or `~/Library/Application Support` on macOS. On Linux it goes next to the AppImage. Its size and SHA-256 must match the signed manifest, or the file is deleted. It is checked again right before it is installed.
- Each platform has its own signed manifest, and Zinc refuses a manifest meant for another platform.
- A manifest can mark an older install as too old to update in place; it is then told to install by hand.
- Your library is migrated when the new version first opens it. A backup `library.backup-v<from>-to-v<to>-<time>.sqlite` is made next to the library first (the last 3 are kept). A library that is newer than the app understands is refused, unchanged.
- Update events are logged under the `update` area ([Logs](logs-and-reports.md)).

How releases are made and the feed is hosted: [Releasing](../developer-guide/releasing.md).

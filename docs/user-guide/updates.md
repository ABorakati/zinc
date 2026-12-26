# Updates

Zinc can check for a new release, download the update, check the download and install it: on Windows it runs the installer silently, on Linux it replaces its AppImage file, and on macOS it replaces Zinc.app.

Zinc reads the latest GitHub release (`https://github.com/ABorakati/zinc/releases/latest/download`), so there is nothing to set up. Downloads need no GitHub sign-in.

Versions 0.1.11 and later update themselves. Earlier versions cannot: install a newer release over them by hand ([Install](install.md)). You can always install by hand.

## Settings

Under **Settings > Updates**:

| Setting | Meaning |
| --- | --- |
| Current version | The version of Zinc installed on this computer. |
| Update channel | **Stable** receives verified releases; **Beta** follows GitHub pre-releases of upcoming features. Going back to **Stable** waits for a newer stable release. |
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

- **Windows**: the installer runs silently in place. The Microsoft Word add-in is staged into an external versioned folder (`%LOCALAPPDATA%\zinc-word-addin\`) outside Zinc's app folder, so auto-updates apply cleanly even while Word documents are open. If another process locks an application file, pre-restart lock detection keeps the downloaded update ready to retry without re-downloading. If you cite in Word while the update runs, Word waits until it is done.
- **Linux**: the new AppImage is downloaded into the same folder as the one you run, as a hidden `.zinc-update-<version>.AppImage.download` file. When Zinc quits it takes the place of the old file, under the old file's name. So Zinc must be started from its AppImage, and you must be able to write to that folder.
- **macOS**: the new Zinc.app is downloaded and unpacked into a hidden `.zinc-update` folder next to Zinc.app. When Zinc quits, a small helper swaps the two apps and removes the folder. So Zinc must be in a folder you can write to, such as Applications, and not opened from the disk image.
- **macOS, installed from `Zinc-osx-arm64-Setup.pkg`**: the installer puts Zinc.app in Applications as the system's, not yours, so the first **Restart to Update** asks for an administrator password. The updated Zinc.app is then yours, and later updates don't ask.

If Zinc cannot replace itself (it is not running from an AppImage, or the folder is read-only), it still tells you about the new version, says why it cannot install it, and you install it by hand.

After an update, the new version uses its own files (the PDF library, the translators and the reader pages), not those of the install it replaced.

The browser extension updates separately: see [Releasing the browser extension](../developer-guide/extension-release.md#updates).

## Safety

- Installed copies accept only releases whose list of update packages, `zinc-packages.json`, is signed with the release key. The download's size and SHA-256 must match that list, or Zinc does not install it.
- Zinc downloads the full package each time, not only the changed parts.
- Your library is migrated when the new version first opens it. A backup `library.backup-v<from>-to-v<to>-<time>.sqlite` is made next to the library first. Zinc keeps the backups of the last three upgrades, and starting an unfinished upgrade again replaces only its own backup. From version 0.9.3, Zinc first checks that the disk has about 1.25 times the size of your library free; if not, it changes nothing and says how much it needs. A library that is newer than the app understands is refused, unchanged.
- Update events are logged under the `update` area ([Logs](logs-and-reports.md)).

How releases are made: [Releasing](../developer-guide/releasing.md).

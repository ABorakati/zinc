# Sync

Zinc can keep its library in step with your Zotero library in two different ways, and you choose one of them (or neither). Both are set up in **Settings > Sync** (see the [settings reference](settings.md#sync)).

| Sync source | What it is | Needs |
| --- | --- | --- |
| **Local Zotero** (default) | Reads the Zotero data folder on this computer (`zotero.sqlite` and `storage/`), found through Zotero's profile (see [Folders](first-run.md#folders)). Can optionally write your changes back. | Zotero installed on this computer. No account. |
| **zotero.org** | Talks to your zotero.org library directly over the Zotero Web API. | A zotero.org API key. |
| **Off** | No sync. | Nothing. |

Only one source runs at a time. This is deliberate: desktop Zotero already syncs to zotero.org, so running both routes at once would pass every change back and forth. Switching the source stops the old one and starts the new one.

The **Sync source** row in Settings > Sync has the three-way choice: Local Zotero, zotero.org, Off.

## Local Zotero

With the source set to Local Zotero, Zinc reads your Zotero library from its data folder. There is no Zotero plug-in and no account involved.

- **Reading is always on.** Changes made in Zotero appear in Zinc. While Zotero is running, Zinc reads from a snapshot copy of its database, so it never disturbs Zotero.
- **Writing is opt-in.** The **Write changes into Zotero** switch starts off. Turned on, edits made in Zinc are written directly into Zotero's database and storage folder, but only while Zotero is closed. While Zotero is open, your changes wait in a queue ("changes waiting to write") and are written the next time Zotero is closed and Zinc syncs.
- **Backups.** Before every write session Zinc makes a backup of `zotero.sqlite` in its own backup folder inside the Zotero data folder, and keeps the last two, plus the first of each of the last five days of writing (each one is as big as your Zotero library). When you turn writing on you are asked to confirm that you have a backup ("I have a backup, turn on"); a backup of the whole Zotero data folder of your own is still sensible.
- **Checks.** After a write session the database is checked for integrity, and on any error the changes are rolled back and sync pauses with a visible error.

The **Zotero library** row in Settings shows the state of the data folder, when it was last read, how many changes are waiting and how many conflicts there are, and has a **Sync now** button. The **Zotero data folder** row shows which folder is in use; change it under [Files and folders](settings.md#files-and-folders) (**Find Zotero**, **Browse...**, **Validate**).

The same status and a **Sync now** button are in the sync indicator in the top bar, which also lists conflicts.

If another Zinc window (or a setting that turns sync off) owns the sync, the sync rows tell you so instead of showing a status.

In the desktop app these rows are grouped under **Settings > Sync > Zotero on this computer**:

- **Sync with Zotero on this computer** is the switch. It is off until you turn it on, and it stays on or off the next time Zinc starts. Turning it on makes Local Zotero the one sync source, so zotero.org sync stops. It needs a saved library, not the demo library.
- **Zotero data folder** shows the folder in use and where it came from (chosen here, found from Zotero's own settings, or set outside the app). **Find Zotero** lists the folders it finds, **Browse…** picks one, **Validate** checks a folder (or a path you paste) and tells you in plain words what is in it, and **Use automatic** goes back to the folder Zotero itself uses. A folder without a `zotero.sqlite` cannot be chosen.
- **Write changes into Zotero** is the second, separate switch described above.
- **Zotero library status** shows the state ("Zotero closed", "Zotero open", "Zotero not found", "Zotero unreadable"), when Zotero was last read, how many changes wait to be written and how many conflicts there are. **Sync now** reads Zotero at once and writes what is waiting.

Zinc reads Zotero when it starts, about every 30 seconds, and shortly after Zotero's files change. It writes shortly after you make an edit (while writing is on and Zotero is closed) and again when Zotero closes. If the same item was changed in both places, the newer change is kept and the other version is listed under the status row with a **Dismiss** button.

## zotero.org

To sync straight with zotero.org:

1. Create an API key at `https://www.zotero.org/settings/keys` with library read/write access and file access.
2. In **Settings > Sync**, set **Sync source** to **zotero.org**.
3. In the **zotero.org account** row, paste the key and click **Connect**. The key is checked with zotero.org, and the row then shows "Connected as <username> (user <id>)". The paste field masks what you type.
4. Click **Sync now** to start the first sync. While it runs, point at **Syncing…** in the status bar to see how many items or files are done. Your items appear when all of them have arrived, which can take several minutes for a large library, so keep Zinc open until then. The attachment files follow. **Sync now** in the **zotero.org status** row runs one on demand.

**Where the key is kept.** On Windows and macOS the API key is stored in the operating system's secret store: Windows Credential Manager or the macOS Keychain. On Linux it is a file in Zinc's settings folder that only your user account can read (mode 0600); the file is not encrypted. The key is never kept in the library database, logs or the app's API responses. After you click Connect the field is cleared and the key is never shown again. **Remove key** forgets it; **Replace key** swaps it for a different one. If the key is read-only the row says so (sending changes needs write access); if it has no file access, attachment files cannot be synced with zotero.org.

### Reading and sending

- zotero.org's changes are always read in while this source is running.
- **Send changes to zotero.org** is the push switch and is **on by default**. Off: nothing is sent. On: edits made in Zinc are uploaded.

### Attachment files

The **Attachment files** row has three choices:

| Choice | Meaning |
| --- | --- |
| **Off** | Attachment items and their metadata sync, but their files are neither downloaded nor uploaded. |
| **Download only** (default) | Files of imported attachments that are missing on this computer are downloaded. |
| **Download and upload** | Files are downloaded, and files you add are uploaded. |

Downloaded files go to Zinc's own storage folder (`storage/<KEY>/` next to the library file). The attachment metadata always syncs whatever you choose here.

### Files on a WebDAV server

The files of My Library can be kept on your own WebDAV server, such as Nextcloud, instead of zotero.org's storage. Zinc writes them in the same way as Zotero, so both programs can use the same server. Items, notes, tags and collections still sync through zotero.org, so you need an API key as well; it does not need file access.

1. In the **Where attachment files are kept** row, choose **WebDAV server**.
2. Enter the address, the user name and the password, and click **Save and test**. The files go into a folder named `zotero` below the address; use the same address as in Zotero, without `/zotero` at the end. For Nextcloud it looks like `https://cloud.example.com/remote.php/dav/files/<user>`, and an app password is the safer choice.
3. If the folder does not exist yet, click **Create folder**.
4. Set **Attachment files** to **Download and upload** if files should also go to the server. With **Download only**, the default, files you add in Zinc stay on this computer.

- **Password.** It is kept in the same place as the API key, not in the settings file. Zinc asks for it again when you change the address or the user name. **Remove server** deletes it from this computer; the files on the server stay.
- **Changes on two computers.** If a file changed on this computer and on the server, neither is replaced. The other version is saved beside yours when Zinc can download it.
- **Switching from zotero.org.** Files on this computer that already synced with zotero.org are uploaded to the WebDAV server during the next sync.
- **Switching back.** Files you added while using WebDAV are not uploaded to zotero.org.
- **Deleted items.** Zinc does not delete files from the server.
- **Group libraries** always keep their files on zotero.org.
- **Login.** The server must accept Basic login; servers that offer only Digest login do not work.
- The browser edition cannot use WebDAV.

### Online-only files check

Some attachments exist on zotero.org but not on this computer. Before you free up space by removing files from your zotero.org storage (or cancel a storage plan), check what would be lost:

1. In the **Online-only files** row, click **Check online-only files**. This works even with files set to **Off**. It needs a connected API key.
2. The result reads like "N imported attachments; M without a local file", and, for those M, how many are on zotero.org, how many are not on zotero.org, and how many are unknown, with a short sample (marked online, missing or ?).
3. If any are missing locally, click **Download missing files**. Progress is shown ("Downloaded X of Y files...").
4. Check again until none are left that are only on zotero.org. Only then clear the zotero.org storage.

Zinc never deletes files from zotero.org storage itself. The check only reports.

### Group libraries

Zinc finds the groups you belong to and syncs each one next to your personal library, in the same Sync now run. Each group shows up in the sidebar under **Group Libraries** (see [Group libraries](library.md#group-libraries)).

- **What your key allows.** The API key needs access to the groups, which you choose when you create it on zotero.org (all groups, or specific ones). The **Group libraries** row under zotero.org sync lists every group with its status. A group the key cannot read is listed as such and skipped.
- **Read-only groups never upload.** If you are only a member without editing rights (or the group's library editing is limited to admins), changes are pulled but nothing is pushed, and editing is turned off in the interface. Files follow the group's own file setting: a group that does not allow file editing for you does not receive uploads.
- **Leaving or losing a group.** If you leave a group, or it is deleted, the library is marked as removed. It stays on this computer until you remove it yourself; it is no longer synced.
- **Errors are per group.** One failing group (for example, no access) does not stop the others or your personal library; its error is shown on its own line.
- **Local Zotero route.** Sync through a local Zotero data folder still covers My Library only.

Keys are unique across the whole Zinc library. In the rare case that an item or collection in a group has the same key as one in another library here, Zinc skips that object and counts it in the sync result instead of overwriting anything.

### Syncing automatically

You start the first sync of a library yourself, with **Sync now**. After that, while **Settings > Sync > Sync automatically** is on (the default), Zinc syncs with zotero.org by itself:

- a few seconds after it starts;
- about 10 seconds after your last change, if **Send changes to zotero.org** is on;
- every 5 minutes.

Automatic syncs show no messages, except when a conflict needs your decision. While one runs, the status bar shows **Syncing…**. If Zinc cannot reach zotero.org, the status bar shows **Offline** and Zinc tries again after 1 minute, then after 2, 4 and so on, up to 30 minutes. **Sync now** tries at once. If a sync fails for another reason, the status bar shows **Sync error**; click it for the details.

Zinc does not sync with zotero.org by itself while local Zotero sync is on. If you open another library, it syncs automatically only after you have synced it once with **Sync now**.

### Status, rate limits and errors

The **zotero.org status** row shows the last sync time, the number of changes waiting to be sent, and the number of conflicts. zotero.org may ask clients to slow down; Zinc then pauses and shows "zotero.org asked us to wait; resuming at <time>". The last error, if any, is shown in red.

## Conflicts

A conflict happens when the same item or collection was changed both here and on the other side since the last sync. Zinc keeps one version and records the other:

- If only one side changed, that change wins.
- If both changed, the version with the newer modification date is kept, and the losing version is saved as a conflict.

Conflicts are counted in the status rows. The sync indicator in the top bar lists them side by side ("Zinc" and "Zotero"), marks which one was kept, and has a **Dismiss** button for each one you have reviewed.

## Not available yet

- Group sync with a local Zotero data folder: only My Library is shared.
- Trash, saved searches and drag-and-drop between libraries are not handled for group libraries yet.

## Related

- [First run](first-run.md): importing your existing Zotero library when you first start.
- [Attachment storage](zotmoov-storage.md): files that arrive by sync are never moved by the storage rules.
- [Troubleshooting](troubleshooting.md)
- For the protocol details see `core/src/websync/CONTRACT.md` and `core/src/sync/protocol.ts`.

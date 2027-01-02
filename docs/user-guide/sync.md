# Sync

Zinc can keep its library in step with your Zotero library in two ways. Use one of them, both together, or neither. Both are set up in **Settings > Sync** (see the [settings reference](settings.md#sync)).

| Sync source | What it is | Needs |
| --- | --- | --- |
| **Local Zotero** (default) | Reads the Zotero data folder on this computer (`zotero.sqlite` and `storage/`), found through Zotero's profile (see [Folders](first-run.md#folders)). Can optionally write your changes back. | Zotero installed on this computer. No account. |
| **zotero.org** | Talks to your zotero.org library directly over the Zotero Web API. | A zotero.org API key. |

## Before you start

Syncing changes libraries on both sides, and going back to a Zinc backup does not undo changes on zotero.org. Make a backup of your Zotero library first: close Zotero, then copy the whole Zotero data folder to another place. Settings > Sync > Zotero data folder shows where it is.

The first time a library syncs with zotero.org or with Zotero on this computer, Zinc reminds you of this and says how many changes are waiting to be sent. Nothing syncs, also not automatically, until you click **I have a backup, sync**. Writing into Zotero is then off, even when you allowed it long ago; turn it on again with **Write changes into Zotero**.

## Using both together

With both on, Zinc, Zotero on this computer and zotero.org stay in step. The two syncs take turns, and changes from all three sides are combined (see [Conflicts](#conflicts)).

- **Zotero uses the same zotero.org account.** Changes that you make in Zotero appear in Zinc at once, also before Zotero has sent them. Changes that you make in Zinc go to zotero.org, and Zotero gets them with its own sync. Zinc then writes nothing into Zotero's database, whatever **Write changes into Zotero** says.
- **Zotero has no account.** Zinc passes changes on in both directions. For changes to reach Zotero, turn on **Write changes into Zotero**; they are written while Zotero is closed.
- **Zotero uses another account.** Zinc does not mix two accounts. It says so in the status row and brings nothing over from Zotero.

If you connected an account but the library only syncs with Zotero on this computer, click **Sync with zotero.org too** in **Settings > Sync > Library sync status**. That sync sends what you changed in Zinc since the last one.

## Local Zotero

With this sync on, Zinc reads your Zotero library from its data folder. There is no Zotero plug-in and no account involved.

- **Reading is always on.** Changes made in Zotero appear in Zinc. While Zotero is running, Zinc reads from a snapshot copy of its database, so it never disturbs Zotero.
- **Writing is opt-in.** The **Write changes into Zotero** switch starts off. Turned on, edits made in Zinc are written directly into Zotero's database and storage folder, but only while Zotero is closed. While Zotero is open, your changes wait in a queue ("changes waiting to write") and are written the next time Zotero is closed and Zinc syncs.
- **Backups.** Before every write session Zinc makes a backup of `zotero.sqlite` in its own backup folder inside the Zotero data folder, and keeps the last two, plus the first of each of the last five days of writing (each one is as big as your Zotero library). When you turn writing on you are asked to confirm that you have a backup ("I have a backup, turn on"); a backup of the whole Zotero data folder of your own is still sensible.
- **Checks.** After a write session the database is checked for integrity, and on any error the changes are rolled back and sync pauses with a visible error.

The **Zotero library** row in Settings shows the state of the data folder, when it was last read, how many changes are waiting and how many conflicts there are, and has a **Sync now** button. The **Zotero data folder** row shows which folder is in use; change it under [Files and folders](settings.md#files--storage) (**Find Zotero**, **Browse...**, **Validate**).

The same status and a **Sync now** button are in the sync indicator in the top bar, which also lists conflicts.

If another Zinc window (or a setting that turns sync off) owns the sync, the sync rows tell you so instead of showing a status.

In the desktop app these rows are grouped under **Settings > Sync > Zotero on this computer**:

- **Sync with Zotero on this computer** is the switch. It is off until you turn it on, and it stays on or off the next time Zinc starts. A sync with zotero.org goes on beside it. It needs a saved library, not the demo library.
- **Zotero data folder** shows the folder in use and where it came from (chosen here, found from Zotero's own settings, or set outside the app). **Find Zotero** lists the folders it finds, **Browse…** picks one, **Validate** checks a folder (or a path you paste) and tells you in plain words what is in it, and **Use automatic** goes back to the folder Zotero itself uses. A folder without a `zotero.sqlite` cannot be chosen.
- **Write changes into Zotero** is the second, separate switch described above.
- **Zotero library status** shows the state ("Zotero closed", "Zotero open", "Zotero not found", "Zotero unreadable"), when Zotero was last read, how many changes wait to be written and how many conflicts there are. **Sync now** reads Zotero at once and writes what is waiting.

Zinc reads Zotero when it starts, about every 30 seconds, and shortly after Zotero's files change. It writes shortly after you make an edit (while writing is on and Zotero is closed) and again when Zotero closes. It shows a message only when something goes wrong or after **Sync Now**. Changes made in both places are combined (see [Conflicts](#conflicts)). Conflicts are listed under the status row with a **Dismiss** button.

## zotero.org

To sync straight with zotero.org:

1. Create an API key at `https://www.zotero.org/settings/keys` with library read/write access and file access.
2. In the **zotero.org account** row, paste the key and click **Connect**. The key is checked with zotero.org, and the row then shows "Connected as <username> (user <id>)". The paste field masks what you type.
3. Click **Sync now** to start the first sync, and confirm that you have a backup. While it runs, point at **Syncing…** in the status bar to see how many items or files are done. Your items appear as soon as they are saved, before the attachment files finish downloading. Keep Zinc open until the files follow. **Sync now** in the **zotero.org status** row runs one on demand.

**Where the key is kept.** On Windows and macOS the API key is stored in the operating system's secret store: Windows Credential Manager or the macOS Keychain. On Linux it is a file in Zinc's settings folder that only your user account can read (mode 0600); the file is not encrypted. The key is never kept in the library database, logs or the app's API responses. After you click Connect the field is cleared and the key is never shown again. **Remove key** forgets it; **Replace key** swaps it for a different one. If the key is read-only the row says so (sending changes needs write access); if it has no file access, attachment files cannot be synced with zotero.org.

### Reading and sending

- zotero.org's changes are always read in.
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

- **What your key allows.** The API key needs access to the groups, which you choose when you create it on zotero.org (all groups, or specific ones). Groups that the key cannot read are left out.
- **Read-only groups never upload.** If you are only a member without editing rights (or the group's library editing is limited to admins), changes are pulled but nothing is pushed, and editing is turned off in the interface. Files follow the group's own file setting: a group that does not allow file editing for you does not receive uploads.
- **Leaving or losing a group.** If you leave a group, or it is deleted, Zinc no longer shows or syncs it.
- **Errors are per group.** One failing group (for example, no access, or one that others keep changing while Zinc reads it) does not stop the others or your personal library. The message after the sync names the group and the reason.
- **Local Zotero route.** Sync through a local Zotero data folder still covers My Library only.

Keys are unique across the whole Zinc library. In the rare case that an item or collection in a group has the same key as one in another library here, Zinc skips that object instead of overwriting anything.

### Syncing automatically

You start the first sync of a library yourself, with **Sync now**. After that, while **Settings > Sync > Sync automatically** is on (the default), Zinc syncs with zotero.org by itself:

- a few seconds after it starts;
- when you come back to Zinc from another program, unless it synced less than a minute ago;
- about 10 seconds after your last change, if **Send changes to zotero.org** is on;
- when you quit before a change was sent: the window closes at once, and Zinc ends after the sync, at the latest after 10 seconds. A conflict found then is shown at the next start;
- a few seconds after something changed on zotero.org, for example from another computer;
- every 5 minutes.

For the changes on zotero.org, Zinc keeps a connection open to `stream.zotero.org`, as Zotero does. If your network blocks it, or reaches the internet only through a proxy, the other syncs go on as usual.

Automatic syncs show no messages, except when a conflict needs your decision. While one runs, the status bar shows **zotero.org: Syncing…**, or **zotero.org / WebDAV: Syncing…** when your files are on a WebDAV server. The sync with Zotero on this computer has its own place, **Local Zotero: Syncing…**. Both disappear when they are done. If Zinc cannot reach zotero.org, the status bar shows **Offline** and Zinc tries again after 1 minute, then after 2, 4 and so on, up to 30 minutes. **Sync now** tries at once. If a sync fails for another reason, the status bar shows **Sync error**; click it for the details.

If you open another library, it syncs automatically only after you have synced it once with **Sync now**.

### Status, rate limits and errors

The **zotero.org status** row shows the last sync time, the number of changes waiting to be sent, and the number of conflicts. zotero.org may ask clients to slow down; Zinc then pauses and shows "zotero.org asked us to wait; resuming at <time>". The last error, if any, is shown in red.

If zotero.org or your WebDAV server stops answering while syncing attachment files, Zinc stops that direction (uploading or downloading) after a few failures in a row instead of trying every remaining file, names the service that failed, and picks up the rest on the next sync.

## Conflicts

Zinc combines changes in the same way as Zotero, with zotero.org and with Zotero on this computer. When the same item changed on both sides since the last sync:

- Changes to different fields are both kept. So are tags and collections that either side added or removed.
- When both sides changed the same field to something different, that is a conflict. Zinc keeps the version with the newer modification date for that field, and records the other.

Conflicts are counted in the status rows. The sync indicator in the top bar lists them side by side ("Zinc" and "Zotero"), marks which one was kept, and lets you choose the other one or dismiss it.

## Backups

Zinc makes a daily backup: it copies your library file before its first sync, with zotero.org or with Zotero on this computer, and then once a day before it syncs. It also makes a backup before an update. It keeps two daily backups and, separately, three made before an update, beside your library. If the copy cannot be made, for example because the disk is full, Zinc does not sync and changes nothing.

If you back up this library with a third-party backup solution, you can turn the daily backup off: in **Settings > Files & Storage > Library backups**, switch off **Make a daily backup before syncing**. Zinc first asks you to confirm that you have such a backup, which you can do after 5 seconds. It can also delete the daily backups that are there. Backups made before a Zinc update stay. Zinc then makes no copy before a sync, also not before the first one, so after a sync that goes wrong you need your third-party backup. The switch is for this library only, and it stays as it is when you go back to a backup. Zinc still makes a backup before an update.

Most of a library file is the search index and the text extracted from your PDFs. Switch on **Exclude cache data from the daily backups**, and the daily backups leave both out. Zinc first asks you to confirm, which you can do after 5 seconds, because we recommend complete backups in most cases. A library of 1.3 GB with 10,000 PDFs then needs 62 MB for a backup. After a restore, Zinc rebuilds the search index and reads your PDFs again in the background; until it has finished, the search does not find all text. Text that Zinc recognised in scanned pages, and the text of files that are missing, stays in the backup. Text that Zotero extracted from a file that Zinc cannot read, such as a PDF with a password, does not come back. Zinc 0.10.1 and earlier do not rebuild the search index on their own: if you go back to such a backup there, choose **Rebuild** in **Settings > Files**.

If you use a third-party backup solution to save the data of your computer, configure it to back up your PDFs and other files, and at least one of Zinc's backups. For more frequent backups, let a script write a safe copy of your library for it with the command `zinc backup-library`: see [Back up the library](command-line.md#back-up-the-library). Do not copy `library.sqlite` itself while Zinc is open: the copy can be incomplete.

To go back to a backup:

1. Open **Settings > Files & Storage > Library backups**. The list names each one: a daily backup, or one made before a Zinc update, for example.
2. Click **Restore…** next to the one you want, then **Restore and restart**.

The library you replace is not deleted: it joins the list, so you can go back to it too. If your library cannot be opened at all, the page that says so offers its newest backup.

- **zotero.org is not changed.** Syncing stays off until you press **Sync now**. That sync brings in newer changes from zotero.org again, including any you wanted to undo.
- **PDFs and other files are not in these backups.** They stay in your storage folder as they are.
- **They do not replace a third-party backup of your computer.** The backups are on the same disk as your library. With them you can go back after a mistake, or when the library is damaged. Back up your computer as well, on an external storage device or in the cloud.

## Not available yet

- Group sync with a local Zotero data folder: only My Library is shared.
- Trash and saved searches are not handled for group libraries yet.

## Related

- [First run](first-run.md): importing your existing Zotero library when you first start.
- [Attachment storage](zotmoov-storage.md): files that arrive by sync are never moved by the storage rules.
- [Troubleshooting](troubleshooting.md)
- For the protocol details see `core/src/websync/CONTRACT.md` and `core/src/sync/protocol.ts`.

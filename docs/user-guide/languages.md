# Languages

Zinc's menus, buttons, dialogs, settings, tooltips, status bar and screen-reader labels can be shown in other languages, including right-to-left languages.

## Change the language

1. Open **Settings** (**Ctrl+,**) > **Appearance**.
2. Open the **Language** menu at the top of the page and choose a language.

The interface switches immediately, without restarting Zinc.

Zinc starts in **English** until you pick another language, regardless of your operating system or browser language. This holds for fresh installs, upgrades from older versions, first-run setup, the browser edition, and separate confirmation windows.

## System language

Choosing **System language** in **Settings > Appearance > Language** tells Zinc to follow your operating system or browser's ordered list of preferred languages and pick the first installed language that matches (including machine-translated languages). If none matches, Zinc uses English.

## Built-in languages

- **English** (`en`) — built in and used by default.
- **Simplified Chinese** (`简体中文`, `zh-Hans`) — included as a machine translation; native speakers have not checked it yet.
- **Arabic** (`العربية`, `ar`) — included as a machine translation with mirrored right-to-left layout; native speakers have not checked it yet.

So far, non-English languages and right-to-left layout have been tested on Linux only.

When a machine-translated language is active, Settings shows a note under the **Language** menu inviting native-speaker review.

## What is not translated

Changing the interface language never changes your library data:

- Item titles, authors, abstracts, notes, tags and collection names
- PDF, EPUB and web-snapshot text
- File names and folder paths
- What [AI Chat](ai-chat.md) tells the assistant, which stays in English. The questions Zinc asks you in the chat are translated, but names and values in them stay as they are.
- Formatted citations and bibliographies (set citation language under **Settings > Cite > Language**)

## Install a language pack

Languages are pluggable through the same installer as plugins. A language pack is a data-only `.znplugin` archive (or folder) with no executable code and no permissions.

1. Open **Settings** (**Ctrl+,**) > **Plugins** (or **Tools > Manage Plugins…**).
2. Click **+ Install Plugin…** (or **Install File…** / **Install Folder…**).
3. Choose the `.znplugin` (or `.zip`) package or unpacked language pack folder.
4. Review the prompt—it asks for no permissions—and click **Install**.
5. Open **Settings > Appearance > Language** and choose the newly installed language.

Packs must be installed or switched on in **Settings > Plugins**; copying a folder into the plugins directory does not turn it on.

Outside packs cannot replace English (`en`). If you install a pack for a language that already ships with Zinc (such as Simplified Chinese or Arabic), or two packs for the same language, both remain available in the **Language** menu—distinguished by the pack name—and the built-in translation stays active until you pick the installed pack.

Any message missing from a pack falls back to English on its own, so an older language pack keeps working after you update Zinc. For safety, third-party language packs cannot alter security-critical prompts such as plugin permissions, AI Chat approvals, pairing prompts or permanent-deletion confirmations; those stay in English unless the translation ships with Zinc.

To stop using an installed pack, switch it off or uninstall it under **Settings > Plugins**. If it was active, Zinc falls back cleanly to the built-in pack for that language (if one ships with Zinc) or to English, and remembers your choice so switching the pack back on restores it automatically.

To build a language pack or contribute a translation to Zinc, see [Translating Zinc](../developer-guide/translating-zinc.md).

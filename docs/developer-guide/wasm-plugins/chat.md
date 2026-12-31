# Prompts for AI Chat

A plugin can offer ready-made prompts in [AI Chat](../../user-guide/ai-chat.md). The WIT is `plugin-api/wit/chat.wit` (interface `chat`), in the worlds
`plugin`, `plugin-ui` and `plugin-minimal`. It needs **Zinc 0.10.0** or later. The sample is `plugin-api/samples/reading-prompts`.

## What the user sees

A button with a puzzle piece under the message box. It opens a menu with the prompts of every plugin, each group under the name of its plugin. Choosing one adds
its text after what the user has already written. The user reads it and sends it.

- While AI Chat is off, or no plugin has prompts, the button does not exist.
- In a narrow chat without room for the button, the prompts are in the paperclip's menu.

## What a plugin can and cannot do

`set-prompts(prompts)` replaces the plugin's own prompts. It needs no permission, because it only offers text. A plugin cannot send a message, is not told that a prompt was
chosen, and cannot read the conversation or answer a question of Zinc's.

```js
import { definePlugin, ext } from "<zinc>/plugin-api/sdk/js/src/index.ts";
import chat from "zinc:plugin/chat@0.1.0";

const plugin = definePlugin({
	lifecycle: {
		startup() {
			chat.setPrompts([
				ext.chatPrompt("summary", "Summary in five points", "Summarise {title} in five points.", "list"),
				ext.chatPrompt("gaps", "What is still open?", "Which questions do my papers on this topic leave open?"),
			]);
		},
	},
});
```

In Rust, with the feature `ui` or `full`: `host::chat::set_prompts(&[host::chat::Prompt { id, title, icon, text }])`; `plain("...")` and `l10n("...").build()` make the texts.

Prompts are dropped when the plugin stops or is disabled, so set them in `lifecycle.startup`. Call `set-prompts` again whenever they change; an empty list removes them.
Titles and texts are `localized-string`s, read from the plugin's messages in the language Zinc shows at the time of the call.

## Papers in a prompt

| In the text | Becomes |
|---|---|
| `{title}` | the title of the paper that goes with the message, in quotation marks; the first one, if there are more |
| `{titles}` | the titles of all of them, one per line, at most 20 |
| `{count}` | how many there are |

These are the papers the message box shows: the selected ones, the open PDF and the attached ones. A prompt that uses one of the three can be chosen only when there is a paper. A
title that itself contains such a word is left as it is.

## Limits

| | Limit | Otherwise |
|---|---|---|
| Prompts per plugin | 32 | `limit-exceeded` |
| Title | 80 characters, one line | `limit-exceeded` |
| Text | 2000 characters | `limit-exceeded` |
| Id | 1 to 64 characters, not twice in the list | `invalid-argument` |
| Title or text | not blank | `invalid-argument` |
| Start of the text | not `/` or `!`, which an assistant could take for a command | `invalid-argument` |

A list with one bad entry is refused as a whole, and the prompts from before stay. Zinc removes control characters, invisible characters and changes of text direction, and shortens
long runs of blank space, so that the user sees all of what is added. The icon is a `builtin` one; others, and signs of safety such as a shield, a lock or a check mark, are left out.

## Older versions of Zinc

Name the version in the manifest: `"zinc": { "api_version": "0.1", "min_version": "0.10.0" }`. An older Zinc still loads the plugin and answers `set-prompts` with the error `unavailable`.
A plugin that does other things too should catch it, so that its `startup` goes on:

```js
try { chat.setPrompts(prompts); } catch { /* this Zinc has no prompts */ }
```

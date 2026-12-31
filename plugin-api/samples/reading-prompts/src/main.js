// Reading Prompts: ready-made questions in AI Chat. Zinc shows them in a menu at the message box; choosing one adds its text to
// what the user is writing, and the user sends it. This plugin needs no permission and is never told what was chosen.
import { definePlugin, ext } from "../../../sdk/js/src/index.ts";
import chat from "zinc:plugin/chat@0.1.0";

const plugin = definePlugin({
	lifecycle: {
		startup() {
			chat.setPrompts([
				ext.chatPrompt(
					"summary",
					"Summary in five points",
					"Summarise {title} in five points: question, method, data, main result, limits. Give the page for each point.",
					"list",
				),
				ext.chatPrompt(
					"compare",
					"Compare the papers",
					"Compare these papers in a table with their question, method, sample and main result (papers: {count}):\n{titles}",
					"scale",
				),
				ext.chatPrompt(
					"gaps",
					"What is still open?",
					"Which questions do the papers in my library on this topic leave open? Name the papers each answer rests on.",
				),
			]);
		},
	},
});

export const { lifecycle, events, uiEvents, extendHandlers } = plugin;

// DOM -> GPUIX bridge: a minimal Document/Element/Event tree for plugin code and the Solid renderer that draws it (see ../README.md).
export {
	createPluginDocument,
	createPluginWindow,
	parsePluginMarkup,
	mainWindowAnchors,
	MAIN_WINDOW_ANCHORS,
	type MainWindowAnchors,
} from "./document";
export { renderPluginDom, flushPluginDom, imageSource } from "./render";
export { configurePluginDom, type PluginDomHooks } from "./hooks";
export { parseDeclarations, parseStylesheet } from "./cssparse";
export { translateTree } from "./l10n";

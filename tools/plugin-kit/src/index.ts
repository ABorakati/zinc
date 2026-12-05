// Zinc plugin kit: what the plugin SDK, the plugin skills and the website need to build, check and pack a plugin.
// It depends on nothing outside plugin-api/ (no app code, no old core). Running a plugin is the Rust runtime's job: see ./runner.
export { readZip, writeZip, ZipError } from "./zip";
export type { ZipFile, ZipLimits, ZipWriteEntry } from "./zip";
export { embedPackage, extractPackage, isWasm, stripPackage, PACKAGE_SECTION } from "./wasm-package";
export { validateManifest } from "./validate";
export { validateSchema } from "./json-schema";
export { KNOWN_CAPABILITIES, isKnownCapability, capabilityTier, manifestSchema } from "./ids";
export type { RiskTier } from "./ids";
export { describePermissions, declaredPermissions, permissionTier, netHostTier, requiredIds, optionalIds, NET_PREFIX } from "./risk";
export type { PromptGroup, PromptItem, DeclaredPermissions } from "./risk";
export { entryIsPrivate, isPrivateHost, matchNetHost, netHostAllowed, parseHostEntry } from "./nethosts";
export type { NetHostMatch, ParsedHostEntry } from "./nethosts";
export { readManifest, declaredGrants } from "./manifest";
export type { Grants, PluginManifest, PluginWorld } from "./manifest";
export { openPluginRun, findZincRoot, runnerCommand, uiProblem, PluginRunError } from "./runner";
export type { Answers, PluginRun, PluginRunInfo, RecordedCall, RunOptions } from "./runner";

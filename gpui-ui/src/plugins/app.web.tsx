// Browser builds (web/build.ts uses X.web.tsx in place of X.tsx): Zotero plugins need Bun (node:vm, the file system), so the browser
// library has no Settings > Plugins and starts none.
export async function startInstalledPlugins(): Promise<void> {}

// The current release. Every version, date and download link on the site comes from here: bump these with each release
// (docs/developer-guide/releasing.md). Zinc Web has its own versions: a release has
// the Firefox add-on only when it could be signed (docs/developer-guide/extension-release.md).
export const version = "0.10.0";
export const released = "31 December 2026";
export const webVersion = "0.10.0"; // Chrome and Edge
export const firefoxWebVersion = "0.8.0";

const at = (v: string) => `https://github.com/ABorakati/zinc/releases/download/v${v}/`;
const file = (v: string, name: string) => ({ name, url: at(v) + name });

export const allFiles = `https://github.com/ABorakati/zinc/releases/tag/v${version}`;
export const files = {
	winSetup: file(version, "Zinc-win-Setup.exe"),
	winPortable: file(version, "Zinc-win-Portable.zip"),
	macPkg: file(version, "Zinc-osx-arm64-Setup.pkg"),
	macPortable: file(version, "Zinc-osx-arm64-Portable.zip"),
	linuxAppImage: file(version, "Zinc-linux-x64.AppImage"),
	linuxTarGz: file(version, `Zinc-${version}-linux-x64.tar.gz`),
	webChrome: file(webVersion, `Zinc-Web-Chrome-${webVersion}.zip`),
	webFirefox: file(firefoxWebVersion, `Zinc-Web-Firefox-${firefoxWebVersion}.xpi`),
};

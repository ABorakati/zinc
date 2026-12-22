/** The visitor's desktop system, or null on phones and anything else Zinc has no app for. */
export function desktopSystem(): "windows" | "macos" | "linux" | null {
	if (/android|iphone|ipad|cros/i.test(navigator.userAgent) || (/mac/i.test(navigator.platform) && navigator.maxTouchPoints > 1)) return null;
	const nav = navigator as Navigator & { userAgentData?: { platform?: string } };
	const hint = (nav.userAgentData?.platform || navigator.platform || navigator.userAgent).toLowerCase();
	if (/mac|darwin/.test(hint)) return "macos";
	if (/linux|x11/.test(hint)) return "linux";
	return hint.includes("win") ? "windows" : null;
}

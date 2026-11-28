using System;

namespace ZoteroNext.Word
{
    /// <summary>What a WebView2 page of the add-in may be and do. No WebView2 or Word object is used here, so the harness can test it.</summary>
    internal static class WebGuard
    {
        internal const string PopupUrl = "https://zn-sidebar.local/popup.html";

        /// <summary>Whether the popup's own page (the one page it shows) is at uri: a message from, or a navigation to, any other address is refused.</summary>
        internal static bool IsPopupUri(string uri)
        {
            Uri u;
            return Uri.TryCreate(uri, UriKind.Absolute, out u) && u.Scheme == "https" && string.Equals(u.Host, "zn-sidebar.local", StringComparison.OrdinalIgnoreCase)
                && u.IsDefaultPort && u.UserInfo.Length == 0 && string.Equals(u.AbsolutePath, "/popup.html", StringComparison.OrdinalIgnoreCase);
        }

        /// <summary>DevTools stay off unless the ZN_DEVTOOLS environment variable is set (to anything).</summary>
        internal static bool DevTools(string zn_devtools)
        {
            return !string.IsNullOrEmpty(zn_devtools);
        }

        /// <summary>Test hooks (DevTools) are honoured in Debug builds, or in a Release build only when ZN_TEST_HOOKS=1 is also set (the test harness sets it).</summary>
        internal static bool TestHooksAllowed()
        {
#if DEBUG
            return true;
#else
            return Environment.GetEnvironmentVariable("ZN_TEST_HOOKS") == "1";
#endif
        }

        internal static bool DevToolsEnabled(string zn_devtools) { return TestHooksAllowed() && DevTools(zn_devtools); }

        /// <summary>Whether raw is a link the add-in may hand to the shell: absolute http(s), at most 4096 chars, no whitespace or control characters. Mirrors validateExternalUrl in word/officejs.</summary>
        internal static bool IsSafeExternalUrl(string raw)
        {
            if (raw == null || raw.Length == 0 || raw.Length > 4096) return false;
            if (!(raw.StartsWith("https://", StringComparison.Ordinal) || raw.StartsWith("http://", StringComparison.Ordinal))) return false;
            foreach (char c in raw) if (c <= 0x20 || c == 0x7f) return false;
            Uri u;
            return Uri.TryCreate(raw, UriKind.Absolute, out u) && (u.Scheme == "http" || u.Scheme == "https") && !string.IsNullOrEmpty(u.Host);
        }
    }
}

using System;
using System.Collections.Generic;
using System.IO;

namespace ZoteroNext.Word
{
    /// <summary>Per-user add-in settings (%APPDATA%\ZoteroNextWord\settings.json) and well-known paths.</summary>
    internal static class Settings
    {
        public static readonly string AppDataDir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "ZoteroNextWord");
        /// <summary>Downloaded styles/locales and the WebView2 profile live here (not in the library folder).</summary>
        public static string CacheDir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "ZoteroNextWord");
        static readonly object Lock = new object();
        /// <summary>Tests point this at a scratch file so the real settings are never touched.</summary>
        public static string OverrideFile;

        static string FilePath { get { return OverrideFile ?? Path.Combine(AppDataDir, "settings.json"); } }

        public static Dictionary<string, object> Load()
        {
            lock (Lock)
            {
                try { if (File.Exists(FilePath)) return Json.Obj(Json.Parse(File.ReadAllText(FilePath))) ?? new Dictionary<string, object>(); } catch { }
                return new Dictionary<string, object>();
            }
        }

        public static Dictionary<string, object> Patch(Dictionary<string, object> patch)
        {
            lock (Lock)
            {
                var cur = Load();
                foreach (var kv in patch)
                {
                    var s = kv.Value as string;
                    if (kv.Value == null || (s != null && s.Length == 0)) cur.Remove(kv.Key); else cur[kv.Key] = kv.Value;
                }
                Directory.CreateDirectory(Path.GetDirectoryName(FilePath));
                File.WriteAllText(FilePath, Json.Dump(cur));
                return cur;
            }
        }

        /// <summary>Keys the sidebar page may change. Everything else (the launcher path, apiBase, the MCP switches) is never writable from page script.</summary>
        // citeEngine: an override of Zinc's citation engine ("citeproc-rs" or "citeproc-js"); unset, documents use the engine chosen in Zinc's settings
        static readonly HashSet<string> PageKeys = new HashSet<string> { "style", "locale", "noteType", "autoUpdate", "dbPath", "userId", "citeEngine" };

        /// <summary>settings.set from the WebView: only whitelisted keys, plain strings/numbers/booleans.</summary>
        public static Dictionary<string, object> PatchFromPage(Dictionary<string, object> patch)
        {
            foreach (var kv in patch)
            {
                if (!PageKeys.Contains(kv.Key)) throw new ArgumentException("setting not changeable from the sidebar: " + kv.Key);
                var v = kv.Value;
                if (!(v == null || v is string || v is bool || v is int || v is long || v is double || v is decimal))
                    throw new ArgumentException("setting " + kv.Key + " must be a string, number or boolean");
            }
            return Patch(patch);
        }

        public static string Get(string key, string def = null) { return Json.Str(Load(), key, def); }

        /// <summary>The library path the zotero-next apps share: %APPDATA%\zotero-next-gpui\library.json {"path": "..."}. Tests point this at a scratch file.</summary>
        public static string SharedLibraryFile = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "zotero-next-gpui", "library.json");

        /// <summary>The saved library path (null when none). The apps write it: first-run choice, Settings > Files and folders > Change, adopting the legacy library.</summary>
        public static string SharedLibraryPath()
        {
            try
            {
                if (File.Exists(SharedLibraryFile)) return Json.Str(Json.Obj(Json.Parse(File.ReadAllText(SharedLibraryFile))), "path", null);
            }
            catch { }
            return null;
        }

        /// <summary>Where a new library is created by default (core/src/library-location.ts defaultLibraryPath).</summary>
        public static string DefaultLibraryPath()
        {
            return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "zotero-next", "library.sqlite");
        }

        /// <summary>
        /// Library database, the same rule as the apps (core/src/library-location.ts): ZN_DB / ZN_LIBRARY, this add-in's own "dbPath" setting,
        /// the shared saved path, the legacy library in the home folder (&lt;home&gt;\zotero-next\data\library.sqlite), the default location,
        /// then the copy next to this add-in's repo checkout and the Electrobun app's data folders. None exists: the default location.
        /// </summary>
        public static string DbPath()
        {
            foreach (var name in new[] { "ZN_DB", "ZN_LIBRARY" })
            {
                var env = Environment.GetEnvironmentVariable(name);
                if (!string.IsNullOrEmpty(env)) return env;
            }
            var set = Get("dbPath");
            if (!string.IsNullOrEmpty(set)) return set;
            var shared = SharedLibraryPath();
            if (!string.IsNullOrEmpty(shared)) return shared;
            var cands = new List<string>();
            cands.Add(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), "zotero-next", "data", "library.sqlite"));
            cands.Add(DefaultLibraryPath());
            try
            {
                // <repo>\word\dist\addin\ZoteroNextWord.dll -> <repo>\data\library.sqlite
                var dir = Path.GetDirectoryName(typeof(Settings).Assembly.Location);
                cands.Add(Path.GetFullPath(Path.Combine(dir, "..", "..", "..", "data", "library.sqlite")));
            }
            catch { }
            cands.Add(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "dev.zotero-next.app", "stable", "library.sqlite"));
            cands.Add(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "dev.zotero-next.app", "stable", "library.sqlite"));
            foreach (var c in cands) if (File.Exists(c)) return c;
            return DefaultLibraryPath();
        }

        public static string ApiBase() { return (Get("apiBase") ?? Environment.GetEnvironmentVariable("ZN_API") ?? "http://127.0.0.1:23120").TrimEnd('/'); }

        /// <summary>The per-user local API access token written by Zinc: %APPDATA%\zotero-next-gpui\api-token. Tests may override.</summary>
        public static string SharedApiTokenFile = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "zotero-next-gpui", "api-token");

        /// <summary>A file in Zinc's own settings folder: %APPDATA%\zotero-next-gpui, or below ZN_CONFIG_DIR.</summary>
        public static string ZincFile(string name)
        {
            var cfgDir = Environment.GetEnvironmentVariable("ZN_CONFIG_DIR");
            var root = string.IsNullOrWhiteSpace(cfgDir) ? Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData) : cfgDir.Trim();
            return Path.Combine(root, "zotero-next-gpui", name);
        }

        /// <summary>The file that is there while Zinc's updater replaces the program files (gpui-rs zn-updater update_marker.rs).</summary>
        public static string UpdateMarkerFile() { return ZincFile("updating"); }

        /// <summary>
        /// Per-user access token for Zinc's local HTTP API (Authorization: Bearer &lt;token&gt;):
        /// ZN_API_TOKEN, ZN_API_TOKEN_FILE, ZN_CONFIG_DIR/zotero-next-gpui/api-token, SharedApiTokenFile, or "apiToken" in settings.json.
        /// </summary>
        public static string ApiToken()
        {
            var envTok = Environment.GetEnvironmentVariable("ZN_API_TOKEN");
            if (!string.IsNullOrWhiteSpace(envTok)) return envTok.Trim();
            var candidates = new List<string>();
            var envFile = Environment.GetEnvironmentVariable("ZN_API_TOKEN_FILE");
            if (!string.IsNullOrWhiteSpace(envFile)) candidates.Add(envFile.Trim());
            var cfgDir = Environment.GetEnvironmentVariable("ZN_CONFIG_DIR");
            if (!string.IsNullOrWhiteSpace(cfgDir)) candidates.Add(Path.Combine(cfgDir.Trim(), "zotero-next-gpui", "api-token"));
            candidates.Add(SharedApiTokenFile);
            foreach (var path in candidates)
            {
                try
                {
                    if (!string.IsNullOrEmpty(path) && File.Exists(path))
                    {
                        var tok = File.ReadAllText(path).Trim();
                        if (tok.Length >= 32) return tok;
                    }
                }
                catch { }
            }
            var fromSettings = Get("apiToken");
            return string.IsNullOrWhiteSpace(fromSettings) ? null : fromSettings.Trim();
        }

        /// <summary>The registry key the installer's add-in registration (install.ps1) writes the Zinc executable path to (value "Launcher").</summary>
        public const string RegistryKey = @"Software\ZoteroNextWord";

        /// <summary>
        /// The Zinc executable to start (<see cref="ZincProcess"/>): ZN_LAUNCHER, the path install.ps1 registered, a "launcher" entry a person put in settings.json
        /// (page script cannot write it), then the places the installers put it (Velopack's Zinc\current, per-user Programs\Zinc and Programs\Zotero Next), the uninstall entries'
        /// InstallLocation, and last the old Electrobun launcher. Returns the first that exists, else the first candidate (so the message names it).
        /// </summary>
        public static string LauncherPath()
        {
            var cands = LauncherCandidates();
            foreach (var c in cands) if (File.Exists(c)) return c;
            return cands[0];
        }

        internal static List<string> LauncherCandidates()
        {
            var list = new List<string>();
            Action<string> add = p => { if (!string.IsNullOrWhiteSpace(p) && !list.Contains(p)) list.Add(p); };
            add(Environment.GetEnvironmentVariable("ZN_LAUNCHER"));
            try
            {
                using (var k = Microsoft.Win32.Registry.CurrentUser.OpenSubKey(RegistryKey))
                    if (k != null) add(k.GetValue("Launcher") as string);
            }
            catch { }
            add(Get("launcher"));
            var local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
            add(Path.Combine(local, "Zinc", "current", "zinc-gpui.exe"));
            foreach (var exeName in new[] { "zinc-gpui.exe", "zotero-next-gpui.exe" })
                foreach (var dir in new[] { "Zinc", "Zotero Next" })
                    add(Path.Combine(local, "Programs", dir, exeName));
            try
            {
                // the installer's uninstall entries, per user: NSIS (key "Zinc"), then Inno Setup (<AppId>_is1)
                var installLocations = new List<string>();
                using (var u = Microsoft.Win32.Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Uninstall"))
                {
                    using (var n = u == null ? null : u.OpenSubKey("Zinc"))
                    {
                        var nsisLoc = n == null ? null : n.GetValue("InstallLocation") as string;
                        if (!string.IsNullOrEmpty(nsisLoc)) installLocations.Add(nsisLoc);
                    }
                    if (u != null)
                        foreach (var name in u.GetSubKeyNames())
                        {
                            if (!name.EndsWith("_is1", StringComparison.OrdinalIgnoreCase)) continue;
                            using (var e = u.OpenSubKey(name))
                            {
                                var loc = e == null ? null : e.GetValue("InstallLocation") as string;
                                if (!string.IsNullOrEmpty(loc)) installLocations.Add(loc);
                            }
                        }
                }
                foreach (var exeName in new[] { "zinc-gpui.exe", "zotero-next-gpui.exe" })
                    foreach (var loc in installLocations)
                    {
                        var exe = Path.Combine(loc, exeName);
                        if (File.Exists(exe)) add(exe);
                    }
            }
            catch { }
            add(Path.Combine(local, "dev.zotero-next.app", "stable", "app", "bin", "launcher.exe"));
            return list;
        }
    }
}

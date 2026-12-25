using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace ZoteroNext.Word
{
    /// <summary>What answers on Zinc's API port: nothing, the windowless engine (zinc-gpui --serve), or the app with its window.</summary>
    internal enum ZincRole { None, Engine, App }

    /// <summary>The link to Zinc (HTTP API on 127.0.0.1:23120): formatting, "Open in Zinc", lookups. The library itself is read directly (Library.cs).</summary>
    internal static class ZnClient
    {
        static readonly HttpClient Http = new HttpClient { Timeout = TimeSpan.FromSeconds(6) };

        static void AddAuth(HttpRequestMessage req)
        {
            var token = Settings.ApiToken();
            if (!string.IsNullOrEmpty(token))
                req.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
        }

        /// <summary>
        /// Whether something listens on the API port. A program that listens is connected to at once, but Windows keeps trying a
        /// closed port for a second or two, so the wait is cut short. An API on another computer is not probed: its requests tell.
        /// </summary>
        public static bool Listening()
        {
            var api = new Uri(Settings.ApiBase());
            if (!api.IsLoopback) return true;
            IPAddress ip;
            if (!IPAddress.TryParse(api.DnsSafeHost, out ip)) ip = IPAddress.Loopback;
            try
            {
                using (var s = new Socket(ip.AddressFamily, SocketType.Stream, ProtocolType.Tcp))
                {
                    var connect = s.BeginConnect(ip, api.Port, null, null);
                    if (!connect.AsyncWaitHandle.WaitOne(100)) return false;
                    s.EndConnect(connect);
                    return true;
                }
            }
            catch (SocketException) { return false; }
        }

        /// <summary>Who answers on the API port. A Zinc from before the engine existed does not know the question: that is the app.</summary>
        public static ZincRole Role()
        {
            try
            {
                if (!Listening()) return ZincRole.None;
                using (var cts = new CancellationTokenSource(1000))
                using (var req = new HttpRequestMessage(HttpMethod.Get, Settings.ApiBase() + "/api/internal/role"))
                {
                    AddAuth(req);
                    using (var r = Http.SendAsync(req, cts.Token).GetAwaiter().GetResult())
                    {
                        if (!r.IsSuccessStatusCode) return ZincRole.App;
                        var role = Json.Str(Json.Obj(Json.Parse(r.Content.ReadAsStringAsync().GetAwaiter().GetResult())), "role");
                        return role == "daemon" ? ZincRole.Engine : ZincRole.App;
                    }
                }
            }
            catch { return ZincRole.None; }
        }

        /// <summary>Zinc answers, as the app or as the engine.</summary>
        static bool IsUp() { return Role() != ZincRole.None; }

        public static Dictionary<string, object> Status()
        {
            return Json.Map("up", IsUp(), "api", Settings.ApiBase(), "launcher", Settings.LauncherPath(), "launcherExists", File.Exists(Settings.LauncherPath()));
        }

        /// <summary>Abstract/metadata for a DOI via the app's lookup (OpenAlex/Crossref behind it). Null when the app is not running.</summary>
        public static object Lookup(string doi)
        {
            if (string.IsNullOrEmpty(doi) || !IsUp()) return null;
            try
            {
                var url = Settings.ApiBase() + "/api/references/lookup?doi=" + Uri.EscapeDataString(doi);
                using (var req = new HttpRequestMessage(HttpMethod.Get, url))
                {
                    AddAuth(req);
                    using (var r = Http.SendAsync(req).GetAwaiter().GetResult())
                    {
                        if (!r.IsSuccessStatusCode) return null;
                        var s = r.Content.ReadAsStringAsync().GetAwaiter().GetResult();
                        return Json.Parse(s);
                    }
                }
            }
            catch { return null; }
        }

        /// <summary>
        /// Show an item in Zinc: open its PDF / EPUB / snapshot, or select it in the library when it has none. Starts the app when only
        /// the engine runs (it answers a reveal with "ok" but has no window to show it in) or nothing does, then POSTs /api/ui/reveal
        /// {key, open: true}; an app that is still loading its library keeps the request. Returns {ok, started, error?}.
        /// </summary>
        public static Dictionary<string, object> Reveal(string key)
        {
            bool started = Role() != ZincRole.App;
            if (started)
            {
                string err = ZincProcess.StartApp();
                if (err != null) return Json.Map("ok", false, "started", false, "error", err);
            }
            try
            {
                // open: also open the item's PDF / EPUB / snapshot in Zinc's reader (the core picks it); an item with no file is selected
                using (var req = new HttpRequestMessage(HttpMethod.Post, Settings.ApiBase() + "/api/ui/reveal"))
                {
                    AddAuth(req);
                    req.Content = new StringContent(Json.Dump(Json.Map("key", key, "open", true)), Encoding.UTF8, "application/json");
                    using (var r = Http.SendAsync(req).GetAwaiter().GetResult())
                    {
                        var text = r.Content.ReadAsStringAsync().GetAwaiter().GetResult();
                        if (!r.IsSuccessStatusCode)
                        {
                            string err = text; try { err = Json.Str(Json.Obj(Json.Parse(text)), "error", text); } catch { }
                            if (err == "not found") err = "the running Zinc is too old to reveal items (update/restart it)";
                            return Json.Map("ok", false, "started", started, "error", err);
                        }
                    }
                }
            }
            catch (Exception e) { return Json.Map("ok", false, "started", started, "error", e.Message); }
            BringToFront();
            return Json.Map("ok", true, "started", started);
        }

        /// <summary>One request to Zinc's word-processor server (/connector/document/*, what Zotero's plugins use). {status, body}.</summary>
        public static Dictionary<string, object> WordProcessor(string path, object body)
        {
            using (var req = new HttpRequestMessage(HttpMethod.Post, Settings.ApiBase() + path))
            {
                AddAuth(req);
                req.Content = new StringContent(Json.Dump(body), Encoding.UTF8, "application/json");
                using (var r = CiteHttp.SendAsync(req).GetAwaiter().GetResult())
                {
                    var text = r.Content.ReadAsStringAsync().GetAwaiter().GetResult();
                    object parsed = text;
                    try { if (text.Length > 0) parsed = Json.Parse(text); } catch { }
                    return Json.Map("status", (int)r.StatusCode, "body", parsed);
                }
            }
        }

        /// <summary>Formatting a whole long document can take a while; nothing else here waits this long.</summary>
        static readonly HttpClient CiteHttp = new HttpClient { Timeout = TimeSpan.FromSeconds(120) };

        static readonly HashSet<string> CiteActions = new HashSet<string> { "", "update", "remove", "items", "bibliography", "close", "style" };

        /// <summary>
        /// The sidebar's citation formatting: one request to Zinc's document API (POST /api/cite/document[/action]), sent from
        /// here so the sidebar page needs no cross-origin access to Zinc. With Zinc closed its windowless engine is started.
        /// Returns {status, body} (body: Zinc's JSON answer); throws only when Zinc cannot be reached.
        /// </summary>
        public static Dictionary<string, object> CiteDocument(string action, object body)
        {
            action = action ?? "";
            if (!CiteActions.Contains(action)) throw new ArgumentException("unknown citation request: " + action);
            var url = Settings.ApiBase() + "/api/cite/document" + (action.Length > 0 ? "/" + action : "");
            var json = Json.Dump(body ?? Json.Map());
            for (int attempt = 0; ; attempt++)
            {
                if (!Listening())
                {
                    var err = ZincProcess.StartEngine();
                    if (err != null) throw new InvalidOperationException("Citations are formatted by Zinc. " + err);
                }
                try
                {
                    using (var req = new HttpRequestMessage(HttpMethod.Post, url))
                    {
                        AddAuth(req);
                        req.Content = new StringContent(json, Encoding.UTF8, "application/json");
                        using (var r = CiteHttp.SendAsync(req).GetAwaiter().GetResult())
                        {
                            var text = r.Content.ReadAsStringAsync().GetAwaiter().GetResult();
                            object parsed = text;
                            try { if (text.Length > 0) parsed = Json.Parse(text); } catch { }
                            return Json.Map("status", (int)r.StatusCode, "body", parsed);
                        }
                    }
                }
                // gone between the check and the request (the engine stops when idle and when the app takes over): once more
                catch (HttpRequestException) when (attempt == 0 && !Listening()) { }
                catch (HttpRequestException e)
                {
                    throw new InvalidOperationException("Could not reach Zinc at " + Settings.ApiBase() + " to format citations: " + e.Message);
                }
                catch (OperationCanceledException)   // HttpClient's timeout
                {
                    throw new InvalidOperationException("Zinc did not answer within " + (int)CiteHttp.Timeout.TotalSeconds +
                        " s while formatting citations. Check that Zinc is not stuck, then try again.");
                }
            }
        }

        // ---- raise the app window (title "Zinc"; class Zed::Window for the GPUI app, BasicWindowClass for the old one) ---
        delegate bool EnumProc(IntPtr h, IntPtr l);
        [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc cb, IntPtr l);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder sb, int n);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder sb, int n);
        [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
        [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
        [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h, int cmd);
        [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
        [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);

        public static void BringToFront()
        {
            try
            {
                EnumWindows((h, l) =>
                {
                    if (!IsWindowVisible(h)) return true;
                    var t = new StringBuilder(64); GetWindowText(h, t, 64);
                    var title = t.ToString(); if (title != "Zinc" && title != "zotero-next") return true;
                    var c = new StringBuilder(64); GetClassName(h, c, 64);
                    // Zed::Window: the GPUI app (zinc-gpui.exe / zotero-next-gpui.exe); BasicWindowClass: the old Electrobun app
                    var cls = c.ToString();
                    if (cls != "Zed::Window" && cls != "BasicWindowClass") return true;
                    uint pid; GetWindowThreadProcessId(h, out pid);
                    string name = "";
                    try { name = Process.GetProcessById((int)pid).ProcessName.ToLowerInvariant(); } catch { }
                    if (name != "zinc-gpui" && name != "zotero-next-gpui" && name != "zotero-next" && name != "launcher" && name != "bun") return true;
                    if (IsIconic(h)) ShowWindow(h, 9);
                    SetForegroundWindow(h);
                    return false;
                }, IntPtr.Zero);
            }
            catch { }
        }
    }
}

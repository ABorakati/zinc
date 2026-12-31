using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Sockets;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using ZoteroNext.Word;

internal static class Program
{
    static int Main(string[] args)
    {
        var dir = Environment.GetEnvironmentVariable(StandIn.DirVariable);
        return dir != null ? StandIn.Run(dir, args) : Tests.Run();
    }
}

internal static partial class Tests
{
    static string _dir, _exe, _library;
    static int _port;

    internal static int Run()
    {
        var tests = new List<KeyValuePair<string, Action>>();
        Action<string, Action> test = (name, run) => tests.Add(new KeyValuePair<string, Action>(name, run));

        test("citing with Zinc closed starts the engine, on the add-in's library, without a window", () =>
        {
            Cite();
            Starts(new[] { "--serve", "--on-demand", "--db", _library });
            Same(false, File.Exists(Path.Combine(_dir, "console.txt")), "a console window is on screen");
        });
        test("citing again uses the running engine", () => { Cite(); Cite(); Same(1, StartCount(), "starts"); });
        test("citing works again after the engine stopped", () => { Cite(); StopZinc(); Cite(); Same(2, StartCount(), "starts"); });
        test("two clicks at once start one engine", () =>
        {
            var errors = new List<string>();
            var clicks = Enumerable.Range(0, 2).Select(i => new Thread(() =>
            {
                try { Cite(); } catch (Exception e) { lock (errors) errors.Add(e.Message); }
            })).ToList();
            clicks.ForEach(t => t.Start());
            clicks.ForEach(t => t.Join());
            Same("", string.Join("; ", errors), "errors");
            Same(1, StartCount(), "starts");
        });
        test("a Zinc that does not know --on-demand is started with --serve", () =>
        {
            Set(StandIn.ModeVariable, "older");
            Cite();
            Starts(new[] { "--serve", "--on-demand", "--db", _library }, new[] { "--serve", "--db", _library });
        });
        test("a missing library file is not named: Zinc would create an empty library there", () =>
        {
            Set("ZN_DB", Path.Combine(_dir, "gone.sqlite"));
            Cite();
            Starts(new[] { "--serve", "--on-demand" });
        });
        test("a Zinc that stops at once is reported at once", () =>
        {
            Set(StandIn.ModeVariable, "broken");
            var clock = Stopwatch.StartNew();
            Contains("exit code 3", CiteError());
            Same(true, clock.Elapsed < TimeSpan.FromSeconds(8), "reported before the limit");
            Same(1, StartCount(), "starts");
        });
        test("a Zinc that never answers is given up on", () =>
        {
            Set(StandIn.ModeVariable, "silent");
            ZincProcess.EngineLimit = TimeSpan.FromSeconds(1);
            Contains("did not answer within 1 s", CiteError());
        });
        test("while Zinc is being updated nothing is started, and citing goes on when the update is done", () =>
        {
            var marker = MarkUpdate();
            int during = -1;
            var update = new Thread(() => { Thread.Sleep(1500); during = StartCount(); File.Delete(marker); });
            update.Start();
            Cite();
            update.Join();
            Same(0, during, "starts during the update");
            Starts(new[] { "--serve", "--on-demand", "--db", _library });
        });
        test("an update that takes long is named", () =>
        {
            MarkUpdate();
            ZincProcess.AppLimit = TimeSpan.FromSeconds(1);
            Contains("Zinc is being updated", CiteError());
            Same(0, StartCount(), "starts");
        });
        test("an update that broke off is forgotten", () =>
        {
            File.SetLastWriteTimeUtc(MarkUpdate(), DateTime.UtcNow.AddMinutes(-6));
            Cite();
            Same(1, StartCount(), "starts");
        });
        test("a missing Zinc is named", () =>
        {
            File.Delete(_exe);
            // a computer with Zinc installed finds that one instead: never start it
            if (Settings.LauncherPath() == _exe) Contains(_exe, CiteError());
        });
        test("Open in Zinc with Zinc closed starts the app", () =>
        {
            Open(true);
            Starts(new[] { "--db", _library });
        });
        test("Open in Zinc with only the engine running starts the app and asks the app", () =>
        {
            Cite();
            Open(true);
            Starts(new[] { "--serve", "--on-demand", "--db", _library }, new[] { "--db", _library });
        });
        test("Open in Zinc and citing use the running app", () =>
        {
            Open(true);
            Open(false);
            Cite();
            Same(1, StartCount(), "starts");
        });
        test("Open in Zinc with an app from before the engine starts nothing", () =>
        {
            Set(StandIn.ModeVariable, "no role");
            Open(true);
            Open(false);
            Same(1, StartCount(), "starts");
        });
        test("arguments arrive as they were given", () =>
        {
            Set(StandIn.ModeVariable, "broken");
            var args = new[] { @"C:\My library\a b.sqlite", @"D:\ends in a slash\", "say \"hi\"", "back\\\"slash", "", @"\\server\share\é" };
            using (var child = ZincProcess.Child.Start(_exe, args)) WaitUntil(() => child.ExitCode == 3, "the exit code");
            Starts(args);
        });
        test("the engine does not keep Word's own ports open", () =>
        {
            var words = new TcpListener(IPAddress.Loopback, 0);
            words.Start();
            int port = ((IPEndPoint)words.LocalEndpoint).Port;
            Cite();
            words.Stop();
            Same(false, StandIn.Connects(port), "a port Word closed still answers");
        });

        AddAiAppsTests(test);

        int failed = 0;
        foreach (var t in tests)
        {
            try { Prepare(); t.Value(); Console.WriteLine("pass  " + t.Key); }
            catch (Exception e) { failed++; Console.WriteLine("FAIL  " + t.Key + Environment.NewLine + "      " + e.Message); }
            finally { StopZinc(); CleanUp(); }
        }
        Console.WriteLine((tests.Count - failed) + " passed, " + failed + " failed");
        return failed == 0 ? 0 : 1;
    }

    static void Set(string name, string value) { Environment.SetEnvironmentVariable(name, value); }

    /// <summary>A scratch folder with spaces in its name, a free port, and nothing of the user's: no settings, token, library or Zinc.</summary>
    static void Prepare()
    {
        _dir = Path.Combine(Path.GetTempPath(), "zinc start test " + Guid.NewGuid().ToString("N"));
        _exe = Path.Combine(_dir, "Zinc app", "zinc-gpui.exe");
        _library = Path.Combine(_dir, "my library.sqlite");
        Directory.CreateDirectory(Path.GetDirectoryName(_exe));
        File.Copy(Assembly.GetExecutingAssembly().Location, _exe);
        File.WriteAllText(_library, "");
        var free = new TcpListener(IPAddress.Loopback, 0);
        free.Start();
        _port = ((IPEndPoint)free.LocalEndpoint).Port;
        free.Stop();
        Settings.OverrideFile = Path.Combine(_dir, "settings.json");
        ZincProcess.EngineLimit = TimeSpan.FromSeconds(15);
        ZincProcess.AppLimit = TimeSpan.FromSeconds(30);
        Set("ZN_CONFIG_DIR", _dir);
        Set("ZN_API", "http://127.0.0.1:" + _port);
        Set("ZN_API_TOKEN", "test");
        Set("ZN_LAUNCHER", _exe);
        Set("ZN_DB", _library);
        Set(StandIn.DirVariable, _dir);
        Set(StandIn.ModeVariable, null);
    }

    /// <summary>What Zinc does before it starts its updater (gpui-rs zn-updater update_marker.rs).</summary>
    static string MarkUpdate()
    {
        var marker = Path.Combine(_dir, "zotero-next-gpui", "updating");
        Directory.CreateDirectory(Path.GetDirectoryName(marker));
        File.WriteAllText(marker, "");
        return marker;
    }

    static void StopZinc()
    {
        StandIn.TryAsk(_port, "POST", "/quit");
        WaitUntil(() => !StandIn.Connects(_port), "Zinc's exit");
    }

    static void CleanUp()
    {
        // the program file is locked until its process is gone
        for (int i = 0; i < 50; i++)
        {
            try { Directory.Delete(_dir, true); return; }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            Thread.Sleep(100);
        }
    }

    static void Cite()
    {
        Same(200, ZnClient.CiteDocument("style", Json.Map("style", "apa"))["status"], "HTTP status");
    }

    static string CiteError()
    {
        try { ZnClient.CiteDocument("style", Json.Map("style", "apa")); }
        catch (InvalidOperationException e) { return e.Message; }
        throw new Exception("expected an error, but Zinc answered");
    }

    /// <summary>Open in Zinc: it says it worked, and it was the app (not the engine) that was asked for the item.</summary>
    static void Open(bool starts)
    {
        var r = ZnClient.Reveal("ABCD1234");
        Same(true, r["ok"], "ok (" + Json.Str(r, "error") + ")");
        Same(starts, r["started"], "started");
        Same("app POST /api/ui/reveal {\"key\":\"ABCD1234\",\"open\":true}", File.ReadAllLines(Path.Combine(_dir, "requests.txt")).Last(), "last request");
    }

    static string[] StartFiles() { return Directory.GetFiles(_dir, "start-*.txt").OrderBy(f => f, StringComparer.Ordinal).ToArray(); }
    static int StartCount() { return StartFiles().Length; }

    static void Starts(params string[][] expected)
    {
        Same(string.Join("\n", expected.Select(a => string.Join("|", a))), string.Join("\n", StartFiles().Select(f => string.Join("|", File.ReadAllLines(f)))), "arguments");
    }

    static void Same(object expected, object actual, string what)
    {
        if (!Equals(expected, actual)) throw new Exception(what + ": expected <" + expected + ">, got <" + actual + ">");
    }

    static void Contains(string expected, string actual)
    {
        if (actual.IndexOf(expected, StringComparison.Ordinal) < 0) throw new Exception("expected <" + expected + "> in <" + actual + ">");
    }

    static void WaitUntil(Func<bool> done, string what)
    {
        var clock = Stopwatch.StartNew();
        while (!done())
        {
            if (clock.Elapsed > TimeSpan.FromSeconds(20)) throw new Exception("waited 20 s for " + what);
            Thread.Sleep(50);
        }
    }
}

/// <summary>
/// zinc-gpui.exe for these tests: notes its arguments, then answers on the API port as the engine (--serve) or the app, until it is
/// told to stop. Uses nothing of the add-in: the copy that runs has no other file beside it.
/// Modes: "older" refuses --on-demand, "broken" exits, "silent" never answers, "no role" is an app from before the engine.
/// </summary>
internal static class StandIn
{
    internal const string DirVariable = "ZINC_START_TEST_DIR", ModeVariable = "ZINC_START_TEST_MODE";

    internal static int Run(string dir, string[] args)
    {
        File.WriteAllLines(Path.Combine(dir, "start-" + DateTime.UtcNow.Ticks + "-" + Process.GetCurrentProcess().Id + ".txt"), args);
        if (IsWindowVisible(GetConsoleWindow())) File.WriteAllText(Path.Combine(dir, "console.txt"), "");
        var mode = Environment.GetEnvironmentVariable(ModeVariable);
        if (mode == "older" && args.Contains("--on-demand")) return 2;
        if (mode == "broken") return 3;
        if (mode == "silent") { Thread.Sleep(3000); return 0; }
        int port = new Uri(Environment.GetEnvironmentVariable("ZN_API")).Port;
        bool engine = args.Length > 0 && args[0] == "--serve";
        if (!engine) TryAsk(port, "POST", "/api/internal/handoff");
        Thread.Sleep(300);   // long enough that a second click finds Zinc still starting
        Serve(dir, engine ? "daemon" : "app", mode == "no role", port);
        return 0;
    }

    static void Serve(string dir, string role, bool noRole, int port)
    {
        TcpListener listener;
        for (int i = 0; ; i++)
        {
            // the engine that hands over closes the port in its own time
            listener = new TcpListener(IPAddress.Loopback, port);
            try { listener.Start(); break; }
            catch (SocketException) when (i < 50) { Thread.Sleep(100); }
        }
        var life = Stopwatch.StartNew();
        bool stop = false;
        while (!stop && life.Elapsed < TimeSpan.FromSeconds(60))
        {
            if (!listener.Pending()) { Thread.Sleep(5); continue; }
            using (var client = listener.AcceptTcpClient())
            {
                client.ReceiveTimeout = 5000;
                try { stop = Answer(client.GetStream(), dir, role, noRole); }
                catch (IOException) { }
            }
        }
        listener.Stop();
    }

    /// <summary>Answer one request; true when it asks this program to stop.</summary>
    static bool Answer(NetworkStream stream, string dir, string role, bool noRole)
    {
        var request = Read(stream);
        if (request == null) return false;   // a look whether the port is open
        var line = request.Substring(0, request.IndexOf(" HTTP/", StringComparison.Ordinal));
        bool stop = line == "POST /quit" || line == "POST /api/internal/handoff";
        string status = "200 OK", body = "{\"ok\":true}";
        if (line == "GET /api/internal/role")
        {
            if (noRole) { status = "404 Not Found"; body = "{\"error\":\"not found\"}"; }
            else body = "{\"role\":\"" + role + "\"}";
        }
        else if (!stop) File.AppendAllText(Path.Combine(dir, "requests.txt"), role + " " + line + " " + request.Substring(request.IndexOf("\r\n\r\n", StringComparison.Ordinal) + 4) + Environment.NewLine);
        var bytes = Encoding.ASCII.GetBytes("HTTP/1.1 " + status + "\r\nContent-Type: application/json\r\nContent-Length: " + body.Length + "\r\nConnection: close\r\n\r\n" + body);
        stream.Write(bytes, 0, bytes.Length);
        return stop;
    }

    /// <summary>One HTTP message with its body (ASCII here); null when the other side closed without sending one.</summary>
    static string Read(NetworkStream stream)
    {
        var text = new StringBuilder();
        var buffer = new byte[4096];
        while (true)
        {
            int n = stream.Read(buffer, 0, buffer.Length);
            if (n == 0) return null;
            var s = text.Append(Encoding.ASCII.GetString(buffer, 0, n)).ToString();
            int head = s.IndexOf("\r\n\r\n", StringComparison.Ordinal);
            if (head < 0) continue;
            var length = Regex.Match(s, @"^content-length: *(\d+)", RegexOptions.IgnoreCase | RegexOptions.Multiline);
            if (s.Length - head - 4 >= (length.Success ? int.Parse(length.Groups[1].Value) : 0)) return s;
        }
    }

    internal static void TryAsk(int port, string method, string path)
    {
        try
        {
            using (var client = new TcpClient())
            {
                client.ReceiveTimeout = 5000;
                client.Connect(IPAddress.Loopback, port);
                var bytes = Encoding.ASCII.GetBytes(method + " " + path + " HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                client.GetStream().Write(bytes, 0, bytes.Length);
                Read(client.GetStream());
            }
        }
        catch (SocketException) { }
        catch (IOException) { }
    }

    internal static bool Connects(int port)
    {
        try { using (var client = new TcpClient()) { client.Connect(IPAddress.Loopback, port); return true; } }
        catch (SocketException) { return false; }
    }

    [DllImport("kernel32.dll")] static extern IntPtr GetConsoleWindow();
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
}

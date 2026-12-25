using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Xml;
using Microsoft.Win32;
using ZoteroNext.Word;

// Line protocol: one JSON request per stdin line -> one JSON response per stdout line.
//   {"id":1,"method":"h.start"}                       start a private invisible Word (refuses if any WINWORD.EXE already runs)
//   {"id":2,"method":"h.newDoc"} / h.open {path} / h.saveAs {path} / h.close / h.quit
//   {"id":3,"method":"h.type","params":{"text":"..."}}   type at the cursor;  h.cursorEnd;  h.text
//   h.table {rows, cols}                              insert a table at the end of the document (after a paragraph)
//   h.cell {table, row, col}                          put the cursor at the end of the text in cell (row, col) of 1-based table
//   anything else goes to the add-in Bridge (lib.*, style.*, doc.*), exactly what the sidebar sends.
// The user's own Word is never touched: with one running, h.start fails before creating anything.
internal static class Program
{
    static dynamic _app;
    static int _pid;
    static IntPtr _job;
    static Bridge _bridge;
    static System.Windows.Forms.Form _form;
    static PaneControl _paneCtl;
    static System.Windows.Forms.Control _inv;
    static McpServer _mcp;
    static readonly List<string> _questions = new List<string>();
    static readonly string HarnessUserFile = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "ZoteroNextWord",
        "harness-user.json");
    const string OfficeUserInfoKey = @"Software\Microsoft\Office\Common\UserInfo";
    static Dictionary<string, object> _savedUser;

    /// <summary>Load saved original Office user info from harness-user.json if present (e.g. after a killed run).</summary>
    static Dictionary<string, object> LoadSavedUserFile()
    {
        if (!File.Exists(HarnessUserFile)) return null;
        try { return Json.Obj(Json.Parse(File.ReadAllText(HarnessUserFile, new UTF8Encoding(false)))); }
        catch { return null; }
    }

    /// <summary>
    /// Save the user's original Office UserName, UserInitials, and UseLocalUserInfo to harness-user.json before the
    /// harness changes UserName. Written completely via temp+move; never overwrites an existing file.
    /// Throws if an existing file cannot be read or if Application.UserName cannot be read (refusing to change settings).
    /// </summary>
    static void SaveOriginalUserOnce()
    {
        if (_savedUser != null) return;
        if (File.Exists(HarnessUserFile))
        {
            var existing = LoadSavedUserFile();
            if (existing == null || string.IsNullOrEmpty(Json.Str(existing, "userName")))
                throw new InvalidOperationException("harness-user.json exists at '" + HarnessUserFile + "' but could not be read; refusing to change Word settings.");
            _savedUser = existing;
            return;
        }
        string userName = null, userInitials = null;
        bool hasLocal = false, useLocal = false;
        try { userName = (string)_app.UserName; } catch { }
        if (string.IsNullOrEmpty(userName))
            throw new InvalidOperationException("could not read Application.UserName from Word; refusing to change Word settings.");
        try { userInitials = (string)_app.UserInitials; } catch { }
        try { useLocal = (bool)_app.Options.UseLocalUserInfo; hasLocal = true; } catch { }
        var map = Json.Map(
            "userName", userName,
            "userInitials", userInitials,
            "hasUseLocalUserInfo", hasLocal,
            "useLocalUserInfo", useLocal);
        string dir = Path.GetDirectoryName(HarnessUserFile);
        if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
        string tmp = HarnessUserFile + "." + Process.GetCurrentProcess().Id + ".tmp";
        File.WriteAllText(tmp, Json.Dump(map), new UTF8Encoding(false));
        try
        {
            // Never overwrite an existing file (another run or earlier crash already captured the true original).
            if (!File.Exists(HarnessUserFile)) File.Move(tmp, HarnessUserFile);
            else { try { File.Delete(tmp); } catch { } }
        }
        catch
        {
            try { File.Delete(tmp); } catch { }
            if (!File.Exists(HarnessUserFile)) throw;
        }
        var loaded = LoadSavedUserFile();
        if (loaded == null || string.IsNullOrEmpty(Json.Str(loaded, "userName")))
            throw new InvalidOperationException("could not verify saved harness-user.json; refusing to change Word settings.");
        _savedUser = loaded;
    }

    /// <summary>Apply saved original user info back onto the running Word Application before quitting.</summary>
    static void RestoreUserOnApp()
    {
        var saved = _savedUser ?? LoadSavedUserFile();
        if (saved == null || _app == null) return;
        _savedUser = saved;
        string userName = Json.Str(saved, "userName");
        string userInitials = Json.Str(saved, "userInitials");
        if (!string.IsNullOrEmpty(userName)) { try { _app.UserName = userName; } catch { } }
        if (userInitials != null) { try { _app.UserInitials = userInitials; } catch { } }
        if (Json.Bool(saved, "hasUseLocalUserInfo")) { try { _app.Options.UseLocalUserInfo = Json.Bool(saved, "useLocalUserInfo"); } catch { } }
    }

    /// <summary>
    /// After Word exits (or on process exit), verify HKCU\Software\Microsoft\Office\Common\UserInfo matches the saved
    /// original values and write them back if Word overwrote them on exit, then delete harness-user.json.
    /// </summary>
    static void VerifyAndRestoreUserRegistry(bool deleteFile)
    {
        var saved = _savedUser ?? LoadSavedUserFile();
        if (saved == null) return;
        string wantName = Json.Str(saved, "userName");
        string wantInit = Json.Str(saved, "userInitials");
        bool ok = true;
        try
        {
            using (var key = Registry.CurrentUser.OpenSubKey(OfficeUserInfoKey, writable: true))
            {
                if (key != null)
                {
                    if (!string.IsNullOrEmpty(wantName) && !string.Equals(key.GetValue("UserName") as string, wantName, StringComparison.Ordinal))
                        key.SetValue("UserName", wantName, RegistryValueKind.String);
                    if (wantInit != null && !string.Equals(key.GetValue("UserInitials") as string, wantInit, StringComparison.Ordinal))
                        key.SetValue("UserInitials", wantInit, RegistryValueKind.String);
                }
            }
        }
        catch { ok = false; }
        if (ok && deleteFile)
        {
            _savedUser = null;
            try { if (File.Exists(HarnessUserFile)) File.Delete(HarnessUserFile); } catch { }
        }
    }

    /// <summary>A borderless window parked far off-screen, no taskbar button, never activated.</summary>
    sealed class OffscreenForm : System.Windows.Forms.Form
    {
        public OffscreenForm()
        {
            FormBorderStyle = System.Windows.Forms.FormBorderStyle.None;
            ShowInTaskbar = false;
            StartPosition = System.Windows.Forms.FormStartPosition.Manual;
            Location = new System.Drawing.Point(-32000, -32000);
            Size = new System.Drawing.Size(420, 800);
        }
        protected override bool ShowWithoutActivation { get { return true; } }
    }

    [STAThread]
    static int Main(string[] args)
    {
        for (int i = 0; i + 1 < args.Length; i++)
        {
            if (args[i] == "--db") Environment.SetEnvironmentVariable("ZN_DB", args[i + 1]);
            if (args[i] == "--settings") Settings.OverrideFile = args[i + 1];
            if (args[i] == "--cache") Settings.CacheDir = args[i + 1];
        }
        bool hasPort = false;
        int port = 0;
        string portFile = null;
        for (int i = 0; i + 1 < args.Length; i++)
        {
            if (args[i] == "--port") { hasPort = true; port = int.Parse(args[i + 1]); }
            if (args[i] == "--port-file") portFile = args[i + 1];
        }
        if (!hasPort || port < 0 || (port == 0 && string.IsNullOrEmpty(portFile)))
            throw new ArgumentException("--port N (or --port 0 --port-file PATH) is required (loopback TCP, one client, newline-delimited JSON)");
        AppDomain.CurrentDomain.ProcessExit += (s, e) => { KillWordByPid(0); VerifyAndRestoreUserRegistry(deleteFile: true); };
        Console.CancelKeyPress += (s, e) => { KillWordByPid(0); VerifyAndRestoreUserRegistry(deleteFile: true); };
        // Like Word's own UI thread, the STA thread that owns the Word object pumps messages (a blocking read
        // here deadlocks COM callbacks from Word). Requests are read on a worker thread and run on this one.
        var inv = new System.Windows.Forms.Control();
        var handle = inv.Handle;
        _inv = inv;
        var listener = new System.Net.Sockets.TcpListener(System.Net.IPAddress.Loopback, port);
        listener.Start();
        if (!string.IsNullOrEmpty(portFile))
        {
            int actualPort = ((System.Net.IPEndPoint)listener.LocalEndpoint).Port;
            string tmpPort = portFile + ".tmp";
            File.WriteAllText(tmpPort, actualPort.ToString());
            if (File.Exists(portFile)) File.Delete(portFile);
            File.Move(tmpPort, portFile);
        }
        var reader = new Thread(() =>
        {
            try
            {
                using (var client = listener.AcceptTcpClient())
                {
                    try { listener.Stop(); } catch { }
                    var ns = client.GetStream();
                    var stdin = new StreamReader(ns, new UTF8Encoding(false));
                    var stdout = new StreamWriter(ns, new UTF8Encoding(false)) { AutoFlush = true, NewLine = "\n" };
                    string line;
                    while ((line = stdin.ReadLine()) != null)
                    {
                        if (line.Trim().Length == 0) continue;
                        string l = line; bool stop = false;
                        inv.Invoke((Action)(() => { stop = HandleLine(l, stdout); }));
                        if (stop) break;
                    }
                }
            }
            catch { }
            finally
            {
                try { listener.Stop(); } catch { }
                try { inv.Invoke((Action)(() => { Cleanup(); System.Windows.Forms.Application.ExitThread(); })); }
                catch { KillWordByPid(0); }
            }
        }) { IsBackground = true };
        reader.Start();
        try { System.Windows.Forms.Application.Run(); }
        finally { Cleanup(); }
        return 0;
    }

    static bool HandleLine(string line, StreamWriter stdout)
    {
        if (Environment.GetEnvironmentVariable("ZN_HARNESS_TRACE") == "1") Console.Error.WriteLine("> " + (line.Length > 140 ? line.Substring(0, 140) : line));
        string resp;
        object id = null;
        try
        {
            var req = Json.Obj(Json.Parse(line));
            id = Json.Get(req, "id");
            string method = Json.Str(req, "method");
            var p = Json.Obj(Json.Get(req, "params")) ?? new Dictionary<string, object>();
            object result = method.StartsWith("h.") ? Harness(method, p) : Bridge_(line);
            if (method.StartsWith("h.")) resp = Json.Dump(Json.Map("id", id, "result", result));
            else resp = (string)result;
        }
        catch (Exception e)
        {
            var inner = e; while (inner.InnerException != null) inner = inner.InnerException;
            resp = Json.Dump(Json.Map("id", id, "error", Json.Map("message", inner.Message)));
        }
        stdout.WriteLine(resp);
        if (Environment.GetEnvironmentVariable("ZN_HARNESS_TRACE") == "1") Console.Error.WriteLine("< " + (resp.Length > 100 ? resp.Substring(0, 100) : resp));
        return _quit;
    }

    static bool _quit;

    static string Bridge_(string line)
    {
        if (_bridge == null) throw new InvalidOperationException("call h.start first");
        return _bridge.HandleJson(line);
    }

    static object Harness(string method, Dictionary<string, object> p)
    {
        switch (method)
        {
            case "h.start":
                {
                    bool allowOther = Json.Bool(p, "allowOtherWord") || Environment.GetEnvironmentVariable("ZN_HARNESS_ALLOW_OTHER_WORD") == "1";
                    // Serialize Word creation + PID discovery across concurrent harnesses so each instance observes
                    // exactly the one WINWORD.EXE it started and never collides with a sibling harness.
                    using (var startLock = new Mutex(false, @"Local\ZoteroNextWordHarnessStart"))
                    {
                        bool locked = false;
                        try
                        {
                            try { locked = startLock.WaitOne(TimeSpan.FromSeconds(60)); }
                            catch (AbandonedMutexException) { locked = true; }
                            if (!locked) throw new TimeoutException("timed out waiting for another harness to start Word");
                            if (Process.GetProcessesByName("WINWORD").Length > 0 && !allowOther)
                                throw new InvalidOperationException("Word is already running (the user's?). Refusing to start: this harness never attaches to or touches an existing Word.");
                            var before = new HashSet<int>(Process.GetProcessesByName("WINWORD").Select(x => x.Id));
                            var t = Type.GetTypeFromProgID("Word.Application");
                            _app = Activator.CreateInstance(t);
                            List<int> mine = null;
                            for (int i = 0; i < 40; i++)
                            {
                                Thread.Sleep(i == 0 ? 300 : 100);
                                mine = Process.GetProcessesByName("WINWORD").Select(x => x.Id).Where(x => !before.Contains(x)).ToList();
                                if (mine.Count > 0) break;
                            }
                            // Not provably our own Word (no new process, or a fresh one that already has documents: COM attached to
                            // someone else's): let go of it WITHOUT Quit, which would close that Word and its unsaved work.
                            bool fresh = false;
                            if (mine != null && mine.Count == 1) { try { fresh = (int)_app.Documents.Count == 0; } catch { } }
                            if (!fresh) { try { Marshal.ReleaseComObject((object)_app); } catch { } _app = null; throw new InvalidOperationException("could not identify the Word process this harness started"); }
                            _pid = mine[0];
                            AttachKillOnCloseJob(_pid);
                            _app.Visible = false;
                            _app.DisplayAlerts = 0;
                            // If a previous run was killed after changing UserName, restore the original values first
                            // (keep the file until Word quits cleanly and the registry is verified).
                            if (File.Exists(HarnessUserFile))
                            {
                                RestoreUserOnApp();
                                VerifyAndRestoreUserRegistry(deleteFile: false);
                            }
                            _bridge = new Bridge(new WordDoc((object)_app));
                            return Json.Map("pid", _pid, "version", (string)_app.Version);
                        }
                        finally
                        {
                            if (locked) try { startLock.ReleaseMutex(); } catch { }
                        }
                    }
                }
            case "h.answer":
                {
                    // answer Zinc's yes/no questions (instead of a message box) and remember them
                    bool keep = Json.Bool(p, "keep", true);
                    WordDoc.Ask = message => { _questions.Add(message); return keep; };
                    return Json.Map("ok", true);
                }
            case "h.questions": return Json.Map("seen", _questions);
            case "h.meanwhile":
                {
                    // {actions: [{method, params}, ...]}: h.* or bridge calls run once, between the next doc.addCitation's read
                    // of the fields and its writes (inside its undo step, so a command that gives up takes them back too)
                    var actions = Json.Arr(Json.Get(p, "actions")).Select(Json.Obj).ToList();
                    WordDoc.Meanwhile = () =>
                    {
                        foreach (var a in actions)
                        {
                            string name = Json.Str(a, "method");
                            var args = Json.Obj(Json.Get(a, "params")) ?? new Dictionary<string, object>();
                            if (name.StartsWith("h.")) Harness(name, args);
                            else _bridge.Call(name, args);
                        }
                    };
                    return Json.Map("ok", true);
                }
            case "h.newDoc": _app.Documents.Add(); return Json.Map("ok", true);
            case "h.open": _app.Documents.Open(Json.Str(p, "path")); return Json.Map("ok", true);
            case "h.saveAs":
                {
                    // Drop personal info before saving so committed fixtures never carry user names.
                    dynamic doc = _app.ActiveDocument;
                    try { doc.RemovePersonalInformation = true; } catch { }
                    try { doc.BuiltInDocumentProperties.Item("Author").Value = ""; } catch { }
                    try { doc.BuiltInDocumentProperties.Item("Last Author").Value = ""; } catch { }
                    doc.SaveAs2(Json.Str(p, "path"), 16);
                    return Json.Map("ok", true);
                }
            case "h.close": _app.ActiveDocument.Close(0); return Json.Map("ok", true);
            case "h.text": { dynamic r = _app.ActiveDocument.Content; r.TextRetrievalMode.IncludeFieldCodes = false; return Json.Map("text", (string)r.Text); }
            case "h.type": _app.Selection.TypeText(Json.Str(p, "text")); return Json.Map("ok", true);
            case "h.para": _app.Selection.TypeParagraph(); return Json.Map("ok", true);
            case "h.cursorEnd": _app.Selection.EndKey(6); return Json.Map("ok", true);
            case "h.cursor": { int s = Json.Int(p, "start"); int e = p.ContainsKey("end") ? Json.Int(p, "end") : s; _app.Selection.SetRange(s, e); return Json.Map("ok", true); }
            case "h.mainCursor": _app.ActiveDocument.Range(Json.Int(p, "start"), Json.Int(p, "start")).Select(); return Json.Map("ok", true);   // also from inside a note
            case "h.plainField": _app.ActiveDocument.Fields.Add(_app.Selection.Range, -1, Json.Str(p, "code", "PAGE"), false); return Json.Map("ok", true);
            case "h.table":
                {
                    dynamic doc = _app.ActiveDocument;
                    dynamic r = doc.Content;
                    r.Collapse(0);
                    r.InsertParagraphAfter();
                    r.Collapse(0);
                    doc.Tables.Add(r, Json.Int(p, "rows", 2), Json.Int(p, "cols", 2));
                    return Json.Map("ok", true);
                }
            case "h.cell":
                {
                    dynamic r = _app.ActiveDocument.Tables.Item(Json.Int(p, "table", 1)).Cell(Json.Int(p, "row", 1), Json.Int(p, "col", 1)).Range;
                    r.MoveEnd(1, -1);   // drop the cell's trailing \r\x07 end-of-cell marker
                    r.Collapse(0);
                    r.Select();
                    return Json.Map("ok", true);
                }
            case "h.find":
                {
                    // position of text in the main story (for placing the cursor in tests)
                    string text = (string)_app.ActiveDocument.Content.Text;
                    return Json.Map("pos", text.IndexOf(Json.Str(p, "text"), StringComparison.Ordinal));
                }
            case "h.footnotes": return Json.Map("count", (int)_app.ActiveDocument.Footnotes.Count);
            case "h.fnText": return Json.Map("text", (string)_app.ActiveDocument.Footnotes.Item(Json.Int(p, "n")).Range.Text);
            case "h.endnotes": return Json.Map("count", (int)_app.ActiveDocument.Endnotes.Count);
            case "h.noteAdd":
                {
                    // an empty note (story fn | en) at the cursor, which must be in the main text
                    dynamic r = _app.Selection.Range; r.Collapse(0);
                    if (Json.Str(p, "story", "fn") == "en") _app.ActiveDocument.Endnotes.Add(r); else _app.ActiveDocument.Footnotes.Add(r);
                    return Json.Map("ok", true);
                }
            case "h.noteSelect":
                {
                    // put the cursor in note n (1-based) of the story (fn | en): at = start | end of its text. h.cursor then works in that story.
                    dynamic coll = Json.Str(p, "story", "fn") == "en" ? _app.ActiveDocument.Endnotes : _app.ActiveDocument.Footnotes;
                    dynamic nr = coll.Item(Json.Int(p, "n", 1)).Range;
                    nr.Collapse(Json.Str(p, "at", "end") == "start" ? 1 : 0);
                    nr.Select();
                    return Json.Map("story", (int)_app.Selection.StoryType, "start", (int)_app.Selection.Start);
                }
            case "h.unsupportedInsertStory":
                {
                    dynamic doc = _app.ActiveDocument;
                    dynamic r;
                    switch (Json.Str(p, "story"))
                    {
                        case "header":
                        case "footer":
                            bool header = Json.Str(p, "story") == "header";
                            dynamic view = _app.ActiveWindow.View;
                            view.Type = 3; // wdPrintView
                            view.SeekView = header ? 1 : 4; // wdSeekPrimaryHeader / wdSeekPrimaryFooter
                            r = _app.Selection.Range;
                            r.Text = "Header or footer";
                            break;
                        case "frame":
                            dynamic frame = doc.Shapes.AddTextbox(1, 10f, 10f, 120f, 30f, doc.Range(0, 0));
                            r = frame.TextFrame.TextRange;
                            r.Text = "Text box";
                            break;
                        case "comment":
                            dynamic comment = doc.Comments.Add(doc.Range(0, 1), "Comment");
                            r = comment.Range;
                            break;
                        default: throw new ArgumentException("expected header, footer, frame, or comment");
                    }
                    r.Collapse(1);
                    r.Select();
                    doc.Saved = true; // baseline only: never save this scratch document
                    return Json.Map("ok", true);
                }
            case "h.insertStoryState":
                {
                    dynamic doc = _app.ActiveDocument;
                    dynamic sel = _app.Selection;
                    dynamic story = sel.Range.Duplicate;
                    story.WholeStory();
                    return Json.Map("story", (int)sel.StoryType, "start", (int)sel.Start, "end", (int)sel.End,
                        "text", (string)story.Text, "fields", (int)story.Fields.Count, "saved", (bool)doc.Saved);
                }
            case "h.fontOf":
                {
                    // formatting probe: italic/superscript/bold/color/highlight/style of a range
                    dynamic r = _app.ActiveDocument.Range(Json.Int(p, "start"), Json.Int(p, "end"));
                    string styleName = ""; try { styleName = (string)r.Style.NameLocal; } catch { }
                    return Json.Map("italic", (int)r.Font.Italic, "sup", (int)r.Font.Superscript, "bold", (int)r.Font.Bold,
                        "color", (int)r.Font.Color, "highlight", (int)r.HighlightColorIndex, "style", styleName, "text", (string)r.Text);
                }
            case "h.setFont":
                {
                    dynamic r = _app.ActiveDocument.Range(Json.Int(p, "start"), Json.Int(p, "end"));
                    if (p.ContainsKey("newAllCapsStyle"))
                    {
                        string name = Json.Str(p, "newAllCapsStyle");
                        dynamic st;
                        try { st = _app.ActiveDocument.Styles.Item(name); }
                        catch { st = _app.ActiveDocument.Styles.Add(name, 1); } // wdStyleTypeParagraph
                        st.Font.AllCaps = -1;
                        r.Style = st;
                    }
                    if (p.ContainsKey("style")) r.Style = _app.ActiveDocument.Styles.Item(Json.Str(p, "style"));
                    if (p.ContainsKey("bold")) r.Font.Bold = Json.Int(p, "bold");
                    if (p.ContainsKey("italic")) r.Font.Italic = Json.Int(p, "italic");
                    if (p.ContainsKey("color")) r.Font.Color = Json.Int(p, "color");
                    if (p.ContainsKey("highlight")) r.HighlightColorIndex = Json.Int(p, "highlight");
                    if (p.ContainsKey("allCaps")) r.Font.AllCaps = Json.Int(p, "allCaps");
                    if (p.ContainsKey("smallCaps")) r.Font.SmallCaps = Json.Int(p, "smallCaps");
                    return Json.Map("ok", true);
                }
            case "h.undo": return Json.Map("ok", (bool)_app.ActiveDocument.Undo(Json.Int(p, "times", 1)));
            case "h.redo": return Json.Map("ok", (bool)_app.ActiveDocument.Redo(Json.Int(p, "times", 1)));
            case "h.saved": return Json.Map("saved", (bool)_app.ActiveDocument.Saved);
            case "h.fieldCount": return Json.Map("count", (int)_app.ActiveDocument.Fields.Count);
            // ---- Track Changes probes
            case "h.track":
                {
                    if (p.ContainsKey("on")) _app.ActiveDocument.TrackRevisions = Json.Bool(p, "on");
                    if (p.ContainsKey("author"))
                    {
                        SaveOriginalUserOnce();
                        _app.UserName = Json.Str(p, "author");
                    }
                    return Json.Map("on", (bool)_app.ActiveDocument.TrackRevisions);
                }
            case "h.wordOptions":
                {
                    dynamic opts = _app.Options;
                    return Json.Map("pagination", (bool)opts.Pagination, "spell", (bool)opts.CheckSpellingAsYouType, "grammar", (bool)opts.CheckGrammarAsYouType);
                }
            case "h.revView":
                {
                    dynamic doc = _app.ActiveDocument;
                    dynamic filter = _app.ActiveWindow.View.RevisionsFilter;
                    if (p.ContainsKey("markup")) filter.Markup = Json.Int(p, "markup");
                    if (p.ContainsKey("view")) filter.View = Json.Int(p, "view");
                    if (p.ContainsKey("show")) doc.ShowRevisions = Json.Bool(p, "show");
                    return Json.Map("show", (bool)doc.ShowRevisions, "view", (int)filter.View, "markup", (int)filter.Markup);
                }
            case "h.lockTracking":
                {
                    // Review > Track Changes > Lock Tracking: protection wdAllowOnlyRevisions (0) with a password; on:false unlocks
                    dynamic doc = _app.ActiveDocument;
                    string pw = Json.Str(p, "password", "test");
                    if (Json.Bool(p, "on")) doc.Protect(0, false, pw); else doc.Unprotect(pw);
                    return Json.Map("protection", (int)doc.ProtectionType, "track", (bool)doc.TrackRevisions);
                }
            case "h.revisions":
                {
                    // every revision in the main story: type 1 = insert, 2 = delete; text cut to 120 chars
                    var list = new List<object>();
                    dynamic revs = _app.ActiveDocument.Range().Revisions;
                    int n = (int)revs.Count;
                    for (int i = 1; i <= n; i++)
                    {
                        // Word can count a change it then cannot return ("Object has been deleted"): a tracked formatting
                        // change in a bibliography does that. Listed as type -1.
                        try
                        {
                            dynamic r = revs.Item(i);
                            string t = ""; try { t = (string)r.Range.Text ?? ""; } catch { }
                            list.Add(Json.Map("type", (int)r.Type, "text", t.Length > 120 ? t.Substring(0, 120) : t, "start", (int)r.Range.Start, "end", (int)r.Range.End));
                        }
                        catch { list.Add(Json.Map("type", -1, "text", "", "start", -1, "end", -1)); }
                    }
                    return list;
                }
            case "h.rawSetCode":
                {
                    // write a field code the way the add-in did before the fix (no Track Changes handling), to make a damaged document
                    dynamic f = _app.ActiveDocument.Fields.Item(Json.Int(p, "idx"));
                    f.Code.Text = " " + Json.Str(p, "code").Trim() + " ";
                    return Json.Map("ok", true);
                }
            case "h.biblStyle":
                {
                    // the document's Bibliography style (indents, spacing, tab stops, in points) and each bibliography paragraph's own
                    // left indent; p.leftIndent changes the style first (the user's own customisation)
                    dynamic doc = _app.ActiveDocument;
                    dynamic st; try { st = doc.Styles.Item(-266); } catch { st = doc.Styles.Item("Bibliography"); }
                    dynamic pf = st.ParagraphFormat;
                    if (p.ContainsKey("leftIndent")) pf.LeftIndent = (float)Json.Int(p, "leftIndent");
                    var tabs = new List<object>();
                    for (int i = 1; i <= (int)pf.TabStops.Count; i++) tabs.Add((double)pf.TabStops.Item(i).Position);
                    var paras = new List<object>();
                    foreach (dynamic f in doc.Fields)
                    {
                        if (!((string)f.Code.Text).Contains("ZOTERO_BIBL")) continue;
                        foreach (dynamic para in f.Result.Paragraphs) paras.Add(Json.Map("left", (double)para.LeftIndent, "first", (double)para.FirstLineIndent, "style", (string)para.Style.NameLocal));
                    }
                    return Json.Map("firstLineIndent", (double)pf.FirstLineIndent, "leftIndent", (double)pf.LeftIndent, "lineSpacing", (double)pf.LineSpacing,
                        "spaceAfter", (double)pf.SpaceAfter, "tabs", tabs, "paragraphs", paras);
                }
            case "h.biblIndentLast":
                {
                    // indent the bibliography's last paragraph (the one its field ends in) with Track Changes as it is set: what
                    // add-in versions before 2026-11-20 did when they formatted a bibliography under review
                    dynamic bf = null;
                    foreach (dynamic f in _app.ActiveDocument.Fields) { if (((string)f.Code.Text).Contains("ZOTERO_BIBL")) bf = f; }
                    if (bf == null) throw new InvalidOperationException("no bibliography in the document");
                    int e = (int)bf.Result.End + 1;
                    dynamic r = bf.Result.Duplicate; r.SetRange(e, e);
                    r.Paragraphs.Item(1).LeftIndent = Json.Int(p, "left", 30);
                    return Json.Map("ok", true);
                }
            case "h.docVar":
                try { return Json.Map("value", (string)_app.ActiveDocument.Variables.Item(Json.Str(p, "name")).Value); }
                catch { return Json.Map("value", null); }
            case "h.acceptAll": _app.ActiveDocument.Revisions.AcceptAll(); return Json.Map("ok", true);
            case "h.rejectAll": _app.ActiveDocument.Revisions.RejectAll(); return Json.Map("ok", true);
            case "h.fieldInfo":
                {
                    // what Word itself thinks of each field: code shown instead of the result?, revisions inside code / result
                    var list = new List<object>();
                    dynamic fs = _app.ActiveDocument.Fields;
                    int n = (int)fs.Count;
                    for (int i = 1; i <= n; i++)
                    {
                        dynamic f = fs.Item(i);
                        int rc = 0, rr = 0; string res = "";
                        try { rc = (int)f.Code.Revisions.Count; } catch { }
                        try { rr = (int)f.Result.Revisions.Count; res = (string)f.Result.Text ?? ""; } catch { }
                        string code = (string)f.Code.Text ?? "";
                        int ty = -1, codeAC = 0, resAC = 0, resSC = 0;
                        try { ty = (int)f.Type; } catch { }
                        try { codeAC = (int)f.Code.Font.AllCaps; } catch { }
                        try { resAC = (int)f.Result.Font.AllCaps; resSC = (int)f.Result.Font.SmallCaps; } catch { }
                        list.Add(Json.Map("idx", i, "type", ty, "showCodes", (bool)f.ShowCodes, "codeRevisions", rc, "resultRevisions", rr,
                            "codeAllCaps", codeAC, "resAllCaps", resAC, "resSmallCaps", resSC,
                            "code", code.Length > 200 ? code.Substring(0, 200) : code, "codeLength", code.Length, "result", res));
                    }
                    return list;
                }
            case "h.docXml": return Json.Map("xml", (string)_app.ActiveDocument.Content.WordOpenXML);
            case "h.pdf":
                {
                    // what a reader sees: PDF of the document, with markup (balloons, strike-through) when p.markup
                    // ExportAsFixedFormat(path, wdExportFormatPDF=17, OpenAfterExport, OptimizeFor, Range=wdExportAllDocument 0, From, To, Item: 0 content / 7 with markup)
                    if (Json.Bool(p, "balloons"))
                    {
                        // All Markup with revisions in balloons (deletions in the margin), as in Word's Review > Show Markup > Balloons
                        dynamic v = _app.ActiveDocument.ActiveWindow.View;
                        v.Type = 3;   // wdPrintView
                        try { v.RevisionsFilter.Markup = 2; v.RevisionsFilter.View = 0; } catch { }
                        v.MarkupMode = 0;   // wdBalloonRevisions
                    }
                    _app.ActiveDocument.ExportAsFixedFormat(Json.Str(p, "path"), 17, false, 0, 0, 1, 1, Json.Bool(p, "markup") ? 7 : 0);
                    return Json.Map("ok", true);
                }
            case "h.probe":
                {
                    // ms for each Word call the cursor watcher makes, at the current selection
                    var t = new Dictionary<string, object>();
                    var sw = new Stopwatch();
                    Func<string, Func<object>, object> time = (name, f) => { sw.Restart(); object v = null; for (int i = 0; i < 5; i++) v = f(); sw.Stop(); t[name] = Math.Round(sw.Elapsed.TotalMilliseconds / 5, 2); return v; };
                    dynamic d = _app.ActiveDocument; dynamic sel = _app.Selection;
                    int s = (int)sel.Start;
                    time("selection start/end/story", () => (int)sel.Start + (int)sel.End + (int)sel.StoryType);
                    time("doc FullName", () => (string)d.FullName);
                    dynamic story = d.Content;
                    time("story.Fields.Count", () => (int)story.Fields.Count);
                    dynamic sr = story.Duplicate; sr.SetRange(s, s);
                    time("Information(inFieldResult)", () => (bool)sr.Information(45));
                    time("Information(inFieldCode)", () => (bool)sr.Information(44));
                    dynamic before = story.Duplicate; before.SetRange((int)story.Start, s);
                    time("before.Fields.Count", () => (int)before.Fields.Count);
                    dynamic f1 = story.Fields.Item(Math.Max(1, (int)before.Fields.Count));
                    time("Fields.Item(i)", () => story.Fields.Item(Math.Max(1, (int)before.Fields.Count)));
                    time("field Code.Text", () => (string)f1.Code.Text);
                    time("field Result.Text", () => (string)f1.Result.Text);
                    time("field Code.Revisions.Count", () => (int)f1.Code.Revisions.Count);
                    time("story Revisions.Count", () => (int)story.Revisions.Count);
                    time("GetPoint(result)", () => { int l = 0, tp = 0, w = 0, hh = 0; _app.ActiveWindow.GetPoint(ref l, ref tp, ref w, ref hh, f1.Result); return l; });
                    time("full Cursor()", () => _bridge.Doc.Cursor());
                    return t;
                }
            case "h.watch":
                {
                    // the add-in's cursor watcher against this Word, as if a sidebar were shown: {on} starts it with zeroed counters
                    if (Json.Bool(p, "on"))
                    {
                        Connect.Shared = _bridge;
                        CursorWatch.RequireForeground = false;
                        CursorWatch.ForceWanted = true;
                        CursorWatch.WordTicks = 0; CursorWatch.FullReads = 0; CursorWatch.WordMs = 0;
                        CursorWatch.Start();
                    }
                    return Json.Map("wordTicks", CursorWatch.WordTicks, "fullReads", CursorWatch.FullReads, "wordMs", Math.Round(CursorWatch.WordMs, 1),
                        "inField", CursorWatch.Current != null && Json.Bool(CursorWatch.Current, "inField"));
                }
            case "h.legacyWatch":
                {
                    // the add-in's cursor polling BEFORE the CursorWatch rewrite, for a before/after measurement: the popup timer
                    // (250 ms: Cursor(), plus FieldRect when the cursor sits in a citation) and the sidebar timer (300 ms: Cursor()),
                    // run for `ms` while optionally typing a character every `typeEvery` ms. Returns the time spent in Word calls.
                    double wordMs = 0; int calls = 0;
                    var doc = _bridge.Doc;
                    var sw = new Stopwatch();
                    var popupT = new System.Windows.Forms.Timer { Interval = 250 };
                    var paneT = new System.Windows.Forms.Timer { Interval = 300 };
                    popupT.Tick += (s, e) =>
                    {
                        sw.Restart();
                        try
                        {
                            var c = LegacyCursor(); calls++;
                            if (Json.Bool(c, "inField") && Json.Int(c, "start") == Json.Int(c, "end")) doc.FieldRect(Json.Obj(Json.Get(c, "ref")));
                        }
                        catch { }
                        wordMs += sw.Elapsed.TotalMilliseconds;
                    };
                    paneT.Tick += (s, e) => { sw.Restart(); try { LegacyCursor(); calls++; } catch { } wordMs += sw.Elapsed.TotalMilliseconds; };
                    popupT.Start(); paneT.Start();
                    var until = DateTime.UtcNow.AddMilliseconds(Json.Int(p, "ms", 5000));
                    int every = Json.Int(p, "typeEvery", 0);
                    var next = DateTime.UtcNow;
                    while (DateTime.UtcNow < until)
                    {
                        if (every > 0 && DateTime.UtcNow >= next) { _app.Selection.TypeText("x"); next = DateTime.UtcNow.AddMilliseconds(every); }
                        System.Windows.Forms.Application.DoEvents(); Thread.Sleep(5);
                    }
                    popupT.Stop(); paneT.Stop(); popupT.Dispose(); paneT.Dispose();
                    return Json.Map("wordMs", Math.Round(wordMs, 1), "cursorCalls", calls);
                }
            case "h.benchCursorAB":
                {
                    // the old and the new cursor read, interleaved at the same selection: ms per call each
                    int n = Math.Max(1, Json.Int(p, "n", 10));
                    var sw = new Stopwatch(); double oldMs = 0, newMs = 0;
                    LegacyCursor(); _bridge.Doc.Cursor();
                    for (int i = 0; i < n; i++)
                    {
                        sw.Restart(); LegacyCursor(); oldMs += sw.Elapsed.TotalMilliseconds;
                        sw.Restart(); _bridge.Doc.Cursor(); newMs += sw.Elapsed.TotalMilliseconds;
                    }
                    return Json.Map("oldMs", Math.Round(oldMs / n, 1), "newMs", Math.Round(newMs / n, 1));
                }
            case "h.typeFor":
                {
                    // type one character every `every` ms for `ms` ms, letting timers run in between (a user typing)
                    var until = DateTime.UtcNow.AddMilliseconds(Json.Int(p, "ms", 3000));
                    int every = Json.Int(p, "every", 120);
                    var next = DateTime.UtcNow;
                    while (DateTime.UtcNow < until)
                    {
                        if (DateTime.UtcNow >= next) { _app.Selection.TypeText("x"); next = DateTime.UtcNow.AddMilliseconds(every); }
                        System.Windows.Forms.Application.DoEvents(); Thread.Sleep(5);
                    }
                    return Json.Map("ok", true);
                }
            case "h.bench":
                {
                    // time n calls of a bridge method in this process (no socket round trip): {method, params, n} -> ms per call
                    string m = Json.Str(p, "method");
                    var prm = Json.Obj(Json.Get(p, "params")) ?? new Dictionary<string, object>();
                    int n = Math.Max(1, Json.Int(p, "n", 20));
                    _bridge.Call(m, prm);   // warm-up
                    var sw = Stopwatch.StartNew();
                    for (int i = 0; i < n; i++) _bridge.Call(m, prm);
                    sw.Stop();
                    return Json.Map("ms", sw.Elapsed.TotalMilliseconds / n, "n", n);
                }
            case "h.comSelfTest": return ComSelfTest();
            case "h.fieldOrder":
                {
                    // the add-in's field ordering on plain numbers: needs no Word (h.start is not called)
                    var notes = Json.Arr(Json.Get(p, "notes")).Select(n => Json.Arr(n).Select(Convert.ToInt32).ToArray()).ToList();
                    var slots = Json.Arr(Json.Get(p, "fields")).Select((f, i) =>
                    {
                        var m = Json.Obj(f);
                        var s = FieldOrder.Place(Json.Bool(m, "main"), Json.Int(m, "start"), notes);
                        return new { i, s };
                    }).ToList();
                    var sorted = FieldOrder.Sort(slots, x => x.s.Pos, x => x.s.Rank).ToList();
                    return Json.Map("order", sorted.Select(x => x.i).ToList(), "notes", slots.Select(x => x.s.Note).ToList());
                }
            case "h.watchdogSince":
                {
                    // the watchdog's clock arithmetic on plain tick counts (Environment.TickCount values): needs no Word
                    var pairs = Json.Arr(Json.Get(p, "pairs")).Select(x => Json.Arr(x).Select(Convert.ToInt32).ToArray()).ToList();
                    return Json.Map("ms", pairs.Select(x => UiWatchdog.Since(UiWatchdog.Widen(x[0]), UiWatchdog.Widen(x[1]))).ToList());
                }
            case "h.webGuard":
                {
                    // what the popup's WebView2 accepts and whether DevTools are on: pure, no Word, no WebView2 page
                    var popup = Json.Arr(Json.Get(p, "uris")).Select(u => WebGuard.IsPopupUri((string)u)).ToList();
                    var env = Json.Arr(Json.Get(p, "envs")).Select(v => WebGuard.DevTools((string)v)).ToList();
                    return Json.Map("popup", popup, "devtools", env, "url", WebGuard.PopupUrl);
                }
            case "h.paneRoute":
                {
                    // the ribbon's command routing on real (never shown) PaneControls: needs no Word, no WebView2 page.
                    // panes: window each pane was announced for (0: none); the command goes to window "target".
                    var made = new List<PaneControl>();
                    var got = new List<int>();
                    var old = PaneControl.Deliver;
                    try
                    {
                        foreach (var o in Json.Arr(Json.Get(p, "panes")))
                        {
                            long owner = Convert.ToInt64(o);
                            if (owner != 0) PaneRoute.Expect(owner);
                            made.Add(new PaneControl());
                        }
                        PaneControl.Deliver = (c, m) => got.Add(made.IndexOf(c));
                        int n = PaneControl.SendTo(Convert.ToInt64(Json.Get(p, "target")), "refresh");
                        return Json.Map("count", n, "got", got);
                    }
                    finally { PaneControl.Deliver = old; foreach (var c in made) c.Dispose(); }
                }
            case "h.paneDoc":
                {
                    // the document a sidebar's WordDoc acts on, over a stand-in Word with one window per document: needs no Word.
                    // windows: [[hwnd, name]]; active: index of the window in front; window: the sidebar's own.
                    var windows = Json.Arr(Json.Get(p, "windows")).Select(x => Json.Arr(x))
                        .Select(x => new FakeWindow { Hwnd = Convert.ToInt32(x[0]), Document = new FakeDocument { Name = (string)x[1] } }).ToArray();
                    var app = new FakeWordApp { Windows = windows, ActiveDocument = windows[Json.Int(p, "active")].Document };
                    return new WordDoc(app).Clone(Convert.ToInt64(Json.Get(p, "window"))).State();
                }
            case "h.pane":
                {
                    // The real sidebar control (WebView2 + bundled page + bridge) in an off-screen, never-activated window.
                    if (_form == null)
                    {
                        Connect.Shared = _bridge;
                        CursorWatch.RequireForeground = false;   // this private Word is never the foreground app
                        _form = new OffscreenForm();
                        _paneCtl = new PaneControl();
                        _form.Controls.Add(_paneCtl);
                        _form.Show();
                    }
                    var until = DateTime.UtcNow.AddSeconds(40);
                    while (!_paneCtl.Ready && DateTime.UtcNow < until) { System.Windows.Forms.Application.DoEvents(); Thread.Sleep(20); }
                    return Json.Map("ready", _paneCtl.Ready);
                }
            case "h.paneRecreate":
                {
                    // What a dock change does to a WinForms control: its window is destroyed and made again (HandleCreated fires again).
                    // Reports how often the pane's init ran and how many handlers a message now meets. The first pane must be up (h.pane).
                    var rh = typeof(System.Windows.Forms.Control).GetMethod("RecreateHandle", System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Instance);
                    rh.Invoke(_paneCtl, null);
                    var until = DateTime.UtcNow.AddMilliseconds(Json.Int(p, "ms", 6000));
                    while (DateTime.UtcNow < until) { System.Windows.Forms.Application.DoEvents(); Thread.Sleep(20); }
                    return Json.Map("initRuns", _paneCtl.InitRuns, "ready", _paneCtl.Ready, "hasCore", _paneCtl.Web.CoreWebView2 != null);
                }
            case "h.paneMessages": return Json.Map("seen", _paneCtl.MessagesSeen, "initRuns", _paneCtl.InitRuns);
            case "h.paneEval":
                {
                    var task = _paneCtl.Web.CoreWebView2.ExecuteScriptAsync(Json.Str(p, "js"));
                    var until = DateTime.UtcNow.AddSeconds(20);
                    while (!task.IsCompleted && DateTime.UtcNow < until) { System.Windows.Forms.Application.DoEvents(); Thread.Sleep(10); }
                    if (!task.IsCompleted) throw new TimeoutException("script did not finish");
                    return Json.Map("json", task.Result);
                }
            case "h.pump":
                {
                    // let timers (the cursor watcher) and WebView2 callbacks run
                    var until = DateTime.UtcNow.AddMilliseconds(Json.Int(p, "ms", 500));
                    while (DateTime.UtcNow < until) { System.Windows.Forms.Application.DoEvents(); Thread.Sleep(10); }
                    return Json.Map("ok", true);
                }
            case "h.mcp":
                {
                    // The MCP server on 127.0.0.1:port against this Word. Without h.start first (noWord) only the tools that do not need a
                    // document work: search_library, search_styles. tokenFile: where the bearer token is kept (a test file, never the user's).
                    if (_mcp != null) { _mcp.Dispose(); _mcp = null; }
                    var bridge = _bridge ?? new Bridge(new WordDoc(null));
                    _mcp = McpServer.Start(_inv, bridge, Json.Int(p, "port", McpServer.DefaultPort), Json.Str(p, "tokenFile"));
                    return Json.Map("port", _mcp.Port);
                }
            case "h.mcpStop": if (_mcp != null) { _mcp.Dispose(); _mcp = null; } return Json.Map("ok", true);
            case "h.quit": Cleanup(); _quit = true; return Json.Map("ok", true);
            default: throw new ArgumentException("unknown harness method " + method);
        }
    }

    static void Cleanup()
    {
        try { if (_mcp != null) { _mcp.Dispose(); _mcp = null; } } catch { }
        try { if (_form != null) { _form.Close(); _form.Dispose(); _form = null; } } catch { }
        try
        {
            if (_app != null)
            {
                RestoreUserOnApp();
                try { while ((int)_app.Documents.Count > 0) _app.Documents.Item(1).Close(0); } catch { }
                try { _app.NormalTemplate.Saved = true; } catch { }
                try { _app.Quit(0); } catch { }
                try { Marshal.ReleaseComObject((object)_app); } catch { }
                _app = null;
            }
        }
        catch { }
        KillWordByPid(3000);
        VerifyAndRestoreUserRegistry(deleteFile: true);
    }

    static void KillWordByPid(int waitMs)
    {
        int pid = Interlocked.Exchange(ref _pid, 0);
        if (pid != 0)
        {
            // only the process this harness started, and only if Quit left it behind
            try
            {
                using (var pr = Process.GetProcessById(pid))
                {
                    if (waitMs > 0) pr.WaitForExit(waitMs);
                    if (!pr.HasExited && pr.ProcessName.Equals("WINWORD", StringComparison.OrdinalIgnoreCase)) pr.Kill();
                }
            }
            catch { }
        }
        IntPtr job = Interlocked.Exchange(ref _job, IntPtr.Zero);
        if (job != IntPtr.Zero) try { CloseHandle(job); } catch { }
    }

    const uint PROCESS_SET_QUOTA = 0x0100;
    const uint PROCESS_TERMINATE = 0x0001;
    const uint JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000;
    const int JobObjectExtendedLimitInformation = 9;

    [StructLayout(LayoutKind.Sequential)]
    struct IO_COUNTERS
    {
        public ulong ReadOperationCount, WriteOperationCount, OtherOperationCount;
        public ulong ReadTransferCount, WriteTransferCount, OtherTransferCount;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct JOBOBJECT_BASIC_LIMIT_INFORMATION
    {
        public long PerProcessUserTimeLimit;
        public long PerJobUserTimeLimit;
        public uint LimitFlags;
        public UIntPtr MinimumWorkingSetSize;
        public UIntPtr MaximumWorkingSetSize;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass;
        public uint SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
    {
        public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
        public IO_COUNTERS IoInfo;
        public UIntPtr ProcessMemoryLimit;
        public UIntPtr JobMemoryLimit;
        public UIntPtr PeakProcessMemoryUsed;
        public UIntPtr PeakJobMemoryUsed;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateJobObject(IntPtr lpJobAttributes, string lpName);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetInformationJobObject(IntPtr hJob, int infoType, IntPtr lpJobObjectInfo, uint cbJobObjectInfoLength);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint dwDesiredAccess, bool bInheritHandle, int dwProcessId);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CloseHandle(IntPtr hObject);

    /// <summary>Attach the started WINWORD.EXE to a per-harness Job Object so even a hard kill terminates only our Word.</summary>
    static void AttachKillOnCloseJob(int pid)
    {
        IntPtr job = IntPtr.Zero;
        IntPtr hProc = IntPtr.Zero;
        IntPtr infoPtr = IntPtr.Zero;
        try
        {
            job = CreateJobObject(IntPtr.Zero, null);
            if (job == IntPtr.Zero) return;
            var info = new JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            int size = Marshal.SizeOf(typeof(JOBOBJECT_EXTENDED_LIMIT_INFORMATION));
            infoPtr = Marshal.AllocHGlobal(size);
            Marshal.StructureToPtr(info, infoPtr, false);
            if (!SetInformationJobObject(job, JobObjectExtendedLimitInformation, infoPtr, (uint)size))
            {
                CloseHandle(job);
                return;
            }
            hProc = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid);
            if (hProc == IntPtr.Zero || !AssignProcessToJobObject(job, hProc))
            {
                CloseHandle(job);
                return;
            }
            _job = job;
            job = IntPtr.Zero;
        }
        catch { if (job != IntPtr.Zero) try { CloseHandle(job); } catch { } }
        finally
        {
            if (infoPtr != IntPtr.Zero) Marshal.FreeHGlobal(infoPtr);
            if (hProc != IntPtr.Zero) CloseHandle(hProc);
        }
    }

    // ---- the cursor read as it was before the CursorWatch rewrite (copied verbatim from WordDoc.Cursor at 14addb3), for h.legacyWatch
    const int wdMainTextStory = 1, wdFootnotesStory = 2, wdInFieldCode = 44, wdInFieldResult = 45;
    static string LegacyKindOf(string code)
    {
        if (System.Text.RegularExpressions.Regex.IsMatch(code, @"^\s*ADDIN\s+ZOTERO_ITEM")) return "item";
        if (System.Text.RegularExpressions.Regex.IsMatch(code, @"^\s*ADDIN\s+ZOTERO_BIBL")) return "bibl";
        return null;
    }
    static Dictionary<string, object> LegacyCursor()
    {
        if ((int)_app.Documents.Count == 0) return Json.Map("hasDoc", false);
        dynamic d = _app.ActiveDocument;
        dynamic sel = _app.Selection;
        int st = (int)sel.StoryType, s = (int)sel.Start, e = (int)sel.End;
        var res = Json.Map("hasDoc", true, "doc", (string)d.FullName, "start", s, "end", e, "story", st, "inField", false);
        try
        {
            dynamic story = st == wdMainTextStory ? d.Content : sel.StoryRange;
            if ((int)story.Fields.Count == 0) return res;
            dynamic startRange = story.Duplicate; startRange.SetRange(s, s);
            bool inside = (bool)startRange.Information(wdInFieldResult) || (bool)startRange.Information(wdInFieldCode);
            int idx = -1;
            if (inside)
            {
                dynamic before = story.Duplicate; before.SetRange(story.Start, s);
                int guess = (int)before.Fields.Count + 1;
                int total = (int)story.Fields.Count;
                for (int i = Math.Max(1, guess - 1); i <= Math.Min(total, guess + 1); i++)
                {
                    dynamic f = story.Fields.Item(i);
                    int fs = (int)f.Code.Start - 1, fe = (int)f.Result.End + 1;
                    if (s >= fs && s <= fe && LegacyKindOf((string)f.Code.Text) != null) { idx = i; break; }
                }
            }
            else if (e > s)
            {
                // a selection covering whole fields (e.g. a double-clicked citation)
                dynamic r = story.Duplicate; r.SetRange(s, e);
                if ((int)r.Fields.Count > 0)
                {
                    dynamic before = story.Duplicate; before.SetRange(story.Start, s);
                    int guess = (int)before.Fields.Count + 1;
                    int total = (int)story.Fields.Count;
                    for (int i = guess; i <= Math.Min(total, guess + 3); i++)
                    {
                        dynamic f = story.Fields.Item(i);
                        if (LegacyKindOf((string)f.Code.Text) != null && (int)f.Code.Start - 1 >= s - 1 && (int)f.Result.End + 1 <= e + 1) { idx = i; break; }
                    }
                }
            }
            if (idx > 0)
            {
                dynamic f = story.Fields.Item(idx);
                string code = ((string)f.Code.Text).Trim();
                res["inField"] = true;
                res["ref"] = Json.Map("story", st == wdMainTextStory ? "main" : (st == wdFootnotesStory ? "fn" : "en"), "idx", idx);
                res["kind"] = LegacyKindOf(code);
                res["code"] = code;
                res["text"] = (string)f.Result.Text;
            }
        }
        catch (Exception ex) { res["error"] = ex.Message; }
        return res;
    }

    // ---- checks of the COM surface that do not need Word to load the add-in ----------------------------------------
    [DllImport("ole32.dll")] static extern int CoCreateInstance(ref Guid clsid, IntPtr outer, int ctx, ref Guid iid, out IntPtr obj);

    static object ComSelfTest()
    {
        var res = new Dictionary<string, object>();
        var asm = typeof(Connect).Assembly;
        var connect = new Connect();
        IntPtr unk = Marshal.GetIUnknownForObject(connect);
        try
        {
            foreach (var iid in new[] { "B65AD801-ABAF-11D0-BB8B-00A0C90F2744", "000C0396-0000-0000-C000-000000000046", "000C033E-0000-0000-C000-000000000046" })
            {
                var g = new Guid(iid); IntPtr p;
                int hr = Marshal.QueryInterface(unk, ref g, out p);
                res["qi " + iid] = hr == 0;
                if (p != IntPtr.Zero) Marshal.Release(p);
            }
        }
        finally { Marshal.Release(unk); }
        res["connect.guid"] = typeof(Connect).GUID.ToString().ToUpper();
        res["connect.progid"] = ((ProgIdAttribute)Attribute.GetCustomAttribute(typeof(Connect), typeof(ProgIdAttribute))).Value;
        res["pane.guid"] = typeof(PaneControl).GUID.ToString().ToUpper();
        res["pane.progid"] = ((ProgIdAttribute)Attribute.GetCustomAttribute(typeof(PaneControl), typeof(ProgIdAttribute))).Value;
        res["pane.isControl"] = typeof(System.Windows.Forms.UserControl).IsAssignableFrom(typeof(PaneControl));
        res["pane.ctor"] = typeof(PaneControl).GetConstructor(Type.EmptyTypes) != null;
        // ribbon xml is well formed and every callback exists on Connect
        var doc = new XmlDocument(); doc.LoadXml(Connect.RibbonXml);
        var missing = new List<string>();
        foreach (XmlNode n in doc.SelectNodes("//*[@onAction]"))
        {
            var name = n.Attributes["onAction"].Value;
            if (typeof(Connect).GetMethod(name) == null) missing.Add(name);
        }
        res["ribbon.ok"] = true; res["ribbon.missingCallbacks"] = missing;
        // every public COM-visible type has a GUID; assembly default is not visible
        res["public.types"] = asm.GetExportedTypes().Select(t => t.Name).Where(n => n == "Connect" || n == "PaneControl").OrderBy(x => x).ToList();
        return res;
    }
}

// What h.paneDoc stands in for Word with. Public: the add-in binds to them late, from its own assembly.
public sealed class FakeDocument
{
    public string Name { get; set; }
    public string FullName { get { return Name; } }
    public bool ReadOnly { get { return false; } }
    public int ProtectionType { get { return -1; } }
}

public sealed class FakeWindow
{
    public int Hwnd { get; set; }
    public FakeDocument Document { get; set; }
}

public sealed class FakeDocuments
{
    public int Count { get; set; }
}

public sealed class FakeWordApp
{
    public FakeWindow[] Windows { get; set; }
    public FakeDocument ActiveDocument { get; set; }
    public FakeDocuments Documents { get { return new FakeDocuments { Count = Windows.Length }; } }
}

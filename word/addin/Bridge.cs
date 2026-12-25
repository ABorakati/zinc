using System;
using System.Collections.Generic;

namespace ZoteroNext.Word
{
    /// <summary>
    /// The sidebar's RPC surface: {id, method, params} -> {id, result | error}. Used by the WebView2 pane and by the
    /// test harness, so the same code paths are exercised in both. doc.* methods touch Word and must run on the
    /// thread that owns it; everything else is free to run on a worker thread.
    /// </summary>
    internal sealed class Bridge
    {
        readonly WordDoc _doc;
        public Bridge(WordDoc doc) { _doc = doc; }
        public WordDoc Doc { get { return _doc; } }

        public static bool NeedsWordThread(string method) { return method != null && method.StartsWith("doc."); }

        /// <summary>Handle one request given as JSON text; always returns a JSON response text.</summary>
        public string HandleJson(string request)
        {
            object id = null;
            try
            {
                var req = Json.Obj(Json.Parse(request));
                id = Json.Get(req, "id");
                var result = Call(Json.Str(req, "method"), Json.Obj(Json.Get(req, "params")) ?? new Dictionary<string, object>());
                return Json.Dump(Json.Map("id", id, "result", result));
            }
            catch (Exception e)
            {
                var inner = e;
                while (inner.InnerException != null) inner = inner.InnerException;
                return Json.Dump(Json.Map("id", id, "error", Json.Map("message", inner.Message, "type", inner.GetType().Name)));
            }
        }

        /// <summary>doc.* methods that change the document: the cursor watcher reads the cursor again after them.</summary>
        static readonly HashSet<string> Writes = new HashSet<string> { "doc.addCitation", "doc.insert", "doc.set", "doc.setMany", "doc.delete", "doc.unlink", "doc.convert", "doc.setPrefs", "doc.end" };

        public object Call(string method, Dictionary<string, object> p)
        {
            // doc.* calls run on Word's UI thread: name them for the watchdog, and log any that takes a second or more
            string prev = null;
            bool word = NeedsWordThread(method);
            var sw = word ? System.Diagnostics.Stopwatch.StartNew() : null;
            if (word) prev = UiWatchdog.Enter(method);
            try { return Dispatch(method, p); }
            finally
            {
                if (word)
                {
                    UiWatchdog.Exit(prev);
                    if (sw.ElapsedMilliseconds >= 1000) Log.Write("slow: " + method + " took " + sw.ElapsedMilliseconds + " ms");
                }
                if (method != null && Writes.Contains(method)) { CursorWatch.Invalidate(); System.Threading.Interlocked.Increment(ref WriteCount); }
            }
        }

        /// <summary>Writes to a document through any bridge in this Word (sidebar, popup, MCP): part of doc.signature.</summary>
        public static int WriteCount;

        object Dispatch(string method, Dictionary<string, object> p)
        {
            switch (method)
            {
                case "host.info":
                    // light (the sidebar opening, the agent): no item count and no probe of Zinc, which can wait up to a
                    // second for a busy Zinc; the sidebar asks zn.status afterwards and the settings panel asks for all
                    return Json.Map("version", "0.1.0", "library", Library.Info(!Json.Bool(p, "light")), "uri", Library.UriBase(), "settings", Settings.Load(),
                        "zn", Json.Bool(p, "light") ? Json.Map("up", false, "api", Settings.ApiBase(), "launcher", "", "launcherExists", false) : ZnClient.Status());
                case "settings.get": return Settings.Load();
                case "settings.set": return Settings.PatchFromPage(p);

                case "lib.search": return Library.Search(p);
                case "lib.items": return Library.Items(p);
                case "lib.byUri": return Library.ByUri(p);
                case "lib.uriBase": return Library.UriBase();

                case "style.search": return Styles.Search(Json.Str(p, "q", ""), Json.Int(p, "limit", 40));
                case "style.xml": return Json.Map("id", Json.Str(p, "id"), "xml", Styles.StyleXml(Json.Str(p, "id")));
                case "locale.xml": return Json.Map("lang", Json.Str(p, "lang"), "xml", Styles.LocaleXml(Json.Str(p, "lang")));

                case "zn.status": return ZnClient.Status();
                case "zn.lookup": return ZnClient.Lookup(Json.Str(p, "doi"));
                case "zn.reveal": return ZnClient.Reveal(Json.Str(p, "key"));
                case "cite.document": return ZnClient.CiteDocument(Json.Str(p, "action", ""), Json.Get(p, "body"));
                case "app.openUrl":
                    {
                        var u = Json.Str(p, "url", "");
                        if (!WebGuard.IsSafeExternalUrl(u)) throw new ArgumentException("only valid http(s) links can be opened");
                        System.Diagnostics.Process.Start(u);
                        return Json.Map("ok", true);
                    }

                case "doc.state": return _doc.State();
                case "doc.list": return _doc.List();
                case "doc.target": return _doc.SetTarget(p);
                case "doc.locate": return _doc.Locate(p);
                case "doc.fields": return _doc.Fields(Json.Bool(p, "checkTracked"));
                case "doc.signature": return _doc.Signature();
                case "doc.cursor": return _doc.Cursor();
                case "doc.addCitation": return _doc.AddCitation(p);
                case "doc.ask": return Json.Map("yes", WordDoc.Ask(Json.Str(p, "message", "")));
                case "doc.prepare": return _doc.Prepare();
                case "doc.cancelPrepare": return _doc.CancelPrepare();
                case "doc.prepareStatus": return _doc.PrepareStatus();
                case "doc.insert": return _doc.InsertField(p);
                case "doc.set": return _doc.SetField(p);
                case "doc.setMany": return _doc.SetFields(p);
                case "doc.delete": return _doc.DeleteField(p);
                case "doc.unlink": return _doc.RemoveFieldCode(p);
                case "doc.convert": return _doc.ConvertField(p);
                case "doc.select": return _doc.SelectField(p);
                case "doc.getPrefs": return _doc.GetPrefs();
                case "doc.setPrefs": return _doc.SetPrefs(p);
                case "doc.begin": return _doc.Begin(p);
                case "doc.end": return _doc.End();
                case "doc.save": return _doc.Save();
                default: throw new ArgumentException("unknown method: " + method);
            }
        }
    }
}

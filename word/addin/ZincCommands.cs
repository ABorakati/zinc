using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;

namespace ZoteroNext.Word
{
    /// <summary>
    /// Adding a citation the way LibreOffice, WordCraft and Google Docs do it: Zinc decides everything (its Zotero
    /// word-processor server, /connector/document) and sends commands, which are only carried out here. No citation rule
    /// lives in this file. Speed comes from three abilities it announces: the fields are read as two bulk texts instead of
    /// call by call, the visible text is read only for the fields Zinc asks about, and the writes arrive as one batch.
    ///
    /// Anything this client cannot do or cannot be sure of ends the command: nothing of it stays in the document (one
    /// undo step, taken back), and the caller uses the sidebar's own route.
    /// See docs/design/word-formatting-through-zinc.md.
    /// </summary>
    internal sealed partial class WordDoc
    {
        const int wdNoProtection = -1;
        const int FieldBegin = 19, FieldEnd = 21;
        const char NoteMark = '\u0002';
        const string AddinZotero = "ADDIN ZOTERO_";
        const int ButtonsYesNo = 2;

        static readonly string[] Abilities = { "codesOnly", "batchWrite", "pickedItem" };

        /// <summary>Zinc's yes/no question (keep a citation the user typed into?). The test harness answers it itself.</summary>
        public static Func<string, bool> Ask = message =>
            MessageBox.Show(message, "Zinc", MessageBoxButtons.YesNo, MessageBoxIcon.Warning) == DialogResult.Yes;

        /// <summary>The command cannot go on; the message says why.</summary>
        sealed class Stop : Exception { public Stop(string message) : base(message) { } }

        sealed class Command
        {
            public dynamic Doc;
            /// <summary>The Word field behind each id given to Zinc ("m"/"f"/"e" and its place among the story's fields).</summary>
            public readonly Dictionary<string, object> Fields = new Dictionary<string, object>();
            /// <summary>Cached Code and Result ranges from Find/getFieldTexts so WriteBatch avoids re-fetching them.</summary>
            public readonly Dictionary<string, object> CodeRanges = new Dictionary<string, object>();
            public readonly Dictionary<string, object> ResultRanges = new Dictionary<string, object>();
            /// <summary>The code Zinc was told each id holds: a field found by its place must still hold it.</summary>
            public readonly Dictionary<string, string> Codes = new Dictionary<string, string>();
            public object Inserted;
            public string InsertedStory;
            public bool Changed;
            public int Citations, Bibliographies, Written;
            public long ZincMs;
            public System.Text.StringBuilder Steps = new System.Text.StringBuilder();
            public System.Diagnostics.Stopwatch Clock = System.Diagnostics.Stopwatch.StartNew();
            public void Step(string name) { Steps.Append(name).Append(' ').Append(Clock.ElapsedMilliseconds).Append("; "); Clock.Restart(); }
        }

        const string InsertedId = "new";

        // ---- chunked early start (Prepare): small UI-thread steps with pauses, stops if the document regains focus ----
        const int PreparePauseMs = 35;

        System.Windows.Forms.Timer _prepareTimer;
        int _prepareStep;
        bool _prepareWatchFocus;
        dynamic _prepareDoc;
        string _prepareDocId;
        string _preparePrefs;
        string _prepareCodesText;
        long _prepareMaxBlockMs;
        long _prepareTotalWordMs;
        bool _prepareDone;
        bool _prepareCancelled;
        readonly List<long> _prepareBlocks = new List<long>();

        [DllImport("user32.dll")] static extern IntPtr GetFocus();
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder sb, int n);

        /// <summary>True when keyboard focus is in Word's document canvas (_WwG), not the sidebar WebView2.</summary>
        static bool IsDocumentFocused()
        {
            try
            {
                IntPtr h = GetFocus();
                if (h == IntPtr.Zero) return false;
                var sb = new StringBuilder(32);
                GetClassName(h, sb, sb.Capacity);
                return sb.ToString() == "_WwG";
            }
            catch { return false; }
        }

        void StopPrepare(bool cancelled)
        {
            if (_prepareTimer != null)
            {
                try { _prepareTimer.Stop(); _prepareTimer.Dispose(); } catch { }
                _prepareTimer = null;
            }
            _prepareDoc = null;
            _prepareCodesText = null;
            if (cancelled && !_prepareDone) _prepareCancelled = true;
        }

        public object CancelPrepare()
        {
            StopPrepare(cancelled: true);
            return Json.Map("ok", true);
        }

        public object PrepareStatus()
        {
            return Json.Map(
                "running", _prepareTimer != null,
                "done", _prepareDone,
                "cancelled", _prepareCancelled,
                "step", _prepareStep,
                "maxBlockMs", _prepareMaxBlockMs,
                "totalWordMs", _prepareTotalWordMs,
                "blocks", _prepareBlocks.ToArray());
        }

        /// <summary>
        /// Called when the user turns to the search box, before there is anything to insert. Runs in small steps on a
        /// WinForms timer with pauses so Word's UI thread is never held for long, stops immediately if the document
        /// regains focus or an insert begins, and hands the fields to Zinc in the background to warm its citation session.
        /// Reads only: the document and the cursor are not touched, and the insert reads everything again.
        /// </summary>
        public object Prepare()
        {
            NeedWord();
            StopPrepare(cancelled: false);
            _prepareStep = 0;
            _prepareMaxBlockMs = 0;
            _prepareTotalWordMs = 0;
            _prepareDone = false;
            _prepareCancelled = false;
            _prepareBlocks.Clear();
            _prepareDoc = null;
            _prepareDocId = null;
            _preparePrefs = null;
            _prepareCodesText = null;
            // Only watch for focus returning to _WwG if focus was outside _WwG when Prepare started (real sidebar;
            // headless harness tests have no WebView2 focus).
            _prepareWatchFocus = !IsDocumentFocused();

            _prepareTimer = new System.Windows.Forms.Timer { Interval = 1 };
            _prepareTimer.Tick += (s, e) => RunPrepareStep();
            _prepareTimer.Start();
            return Json.Map("ok", true);
        }

        void RunPrepareStep()
        {
            if (_prepareTimer == null) return;
            if (AnyBatchOpen || (_prepareWatchFocus && IsDocumentFocused()))
            {
                StopPrepare(cancelled: true);
                return;
            }
            // Yield back to Word's message loop between steps.
            _prepareTimer.Stop();
            var sw = System.Diagnostics.Stopwatch.StartNew();
            bool keepGoing = false;
            try
            {
                switch (_prepareStep)
                {
                    case 0:
                        if ((int)_app.Documents.Count == 0) break;
                        dynamic d = Doc;
                        if ((bool)d.ReadOnly || (int)d.ProtectionType != wdNoProtection) break;
                        _prepareDoc = d;
                        _prepareDocId = (string)d.FullName;
                        keepGoing = true;
                        break;
                    case 1:
                        if ((bool)_prepareDoc.TrackRevisions) break;
                        _preparePrefs = ReadPrefsXml(_prepareDoc);
                        if (_preparePrefs == null) break;
                        keepGoing = true;
                        break;
                    case 2:
                        if ((int)_prepareDoc.Content.Revisions.Count > 0) break;
                        if ((int)_prepareDoc.Footnotes.Count > 0 && (int)_prepareDoc.StoryRanges.Item(wdFootnotesStory).Revisions.Count > 0) break;
                        if ((int)_prepareDoc.Endnotes.Count > 0 && (int)_prepareDoc.StoryRanges.Item(wdEndnotesStory).Revisions.Count > 0) break;
                        keepGoing = true;
                        break;
                    case 3:
                        {
                            int st = (int)Sel.StoryType;
                            if (st != wdMainTextStory && st != wdFootnotesStory && st != wdEndnotesStory) break;
                            keepGoing = true;
                            break;
                        }
                    case 4:
                        Sel.Range.Information(wdInFieldResult);
                        keepGoing = true;
                        break;
                    case 5:
                        _prepareCodesText = CodesText(_prepareDoc.Content);
                        keepGoing = true;
                        break;
                    case 6:
                        var c = new Command { Doc = _prepareDoc };
                        var fields = ReadAllStoryCodes(c, _prepareCodesText);
                        var body = Json.Map("docId", _prepareDocId, "prefs", _preparePrefs, "fields", fields);
                        _prepareDone = true;
                        System.Threading.ThreadPool.QueueUserWorkItem(_ =>
                        {
                            try
                            {
                                if (!ZnClient.Listening()) ZincProcess.StartEngine();
                                // only a head start: a Zinc without the route, or without this document, does the work at the insert
                                ZnClient.WordProcessor("/zotero-next/integration/prepare", body);
                            }
                            catch (Exception ex) { Log.Write("could not have Zinc format ahead: " + ex.Message); }
                        });
                        break;
                }
            }
            catch (Exception ex)
            {
                Log.Error("could not prepare for a citation", ex);
                keepGoing = false;
            }
            finally
            {
                sw.Stop();
                long ms = sw.ElapsedMilliseconds;
                _prepareBlocks.Add(ms);
                _prepareTotalWordMs += ms;
                if (ms > _prepareMaxBlockMs) _prepareMaxBlockMs = ms;
            }

            if (keepGoing && _prepareTimer != null)
            {
                _prepareStep++;
                _prepareTimer.Interval = PreparePauseMs;
                _prepareTimer.Start();
            }
            else
            {
                if (_prepareDone) Log.Write("prepare: done in " + _prepareTotalWordMs + " ms (max block " + _prepareMaxBlockMs + " ms)");
                StopPrepare(cancelled: false);
            }
        }

        /// <summary>For tests: run once between the read of the fields and the writes, where a change of the document would
        /// do harm.</summary>
        public static Action Meanwhile;

        /// <summary>
        /// p = {name, citation: {items:[{key, locator?, label?, prefix?, suffix?, suppressAuthor?}]}}: add it at the cursor.
        /// {ok: true, citations, updated, zincMs, totalMs}, or {ok: false, reason} with the document as it was.
        /// </summary>
        public object AddCitation(Dictionary<string, object> p)
        {
            // Stop any unfinished chunked Prepare immediately: the pick works with or without it.
            StopPrepare(cancelled: true);
            var total = System.Diagnostics.Stopwatch.StartNew();
            var c = new Command();
            try
            {
                NeedWord();
                EnsureTrackingUnlocked();
                c.Doc = Doc;
                string why = CannotUseZinc(c.Doc);
                if (why != null) return Json.Map("ok", false, "reason", why);
                if (!ZnClient.Listening())
                {
                    var err = ZincProcess.StartEngine();
                    if (err != null) return Json.Map("ok", false, "reason", err);
                }

                var command = Send(c, "execCommand", Json.Map("command", "addCitation", "zincAbilities", Abilities, "citation", Json.Get(p, "citation")));
                var honoured = Json.Arr(Json.Get(Json.Obj(Json.Arr(Json.Get(command, "arguments")).FirstOrDefault()), "zincAbilities"));
                if (!Abilities.All(a => honoured.Contains(a)))
                {
                    Abandon(c, "this Zinc is older than the add-in");
                    return Json.Map("ok", false, "reason", "older Zinc");
                }

                c.Step("checks+exec");
                Begin(Json.Map("name", Json.Str(p, "name", "Zinc: Insert citation"), "keepView", true));
                c.Step("begin");
                bool undoable = _undo != null;
                string failure = null;
                try
                {
                    if (!undoable) throw new Stop("Word could not start an undo step");
                    while (Json.Str(command, "command") != "Document.complete")
                    {
                        object answer = Carry(c, Json.Str(command, "command"), Json.Arr(Json.Get(command, "arguments")));
                        c.Step(Json.Str(command, "command"));
                        command = Send(c, "respond", answer);
                        c.Step("zinc");
                    }
                }
                catch (Exception e)
                {
                    var inner = e; while (inner.InnerException != null) inner = inner.InnerException;
                    failure = inner.Message;
                    Abandon(c, failure);
                }
                finally { End(); c.Step("end"); }
                if (failure != null)
                {
                    if (c.Changed) c.Doc.Undo(1);
                    Log.Write("addCitation through Zinc stopped: " + failure);
                    return Json.Map("ok", false, "reason", failure);
                }
                return Json.Map("ok", true, "citations", c.Citations, "bibliographies", c.Bibliographies, "updated", c.Written, "zincMs", c.ZincMs, "totalMs", total.ElapsedMilliseconds, "steps", c.Steps.ToString());
            }
            catch (Exception e) when (!c.Changed)
            {
                Log.Error("addCitation through Zinc", e);
                return Json.Map("ok", false, "reason", e.Message);
            }
        }

        /// <summary>
        /// Why the fast route cannot vouch for this document, or null: tracked changes (in body or notes), protection,
        /// no document data yet (Zinc would open a dialog), or a cursor outside body/footnotes/endnotes.
        /// </summary>
        string CannotUseZinc(dynamic d)
        {
            if ((bool)d.ReadOnly || (int)d.ProtectionType != wdNoProtection) return "the document is protected or read-only";
            if ((bool)d.TrackRevisions || (int)d.Content.Revisions.Count > 0) return "tracked changes";
            if ((int)d.Footnotes.Count > 0 && (int)d.StoryRanges.Item(wdFootnotesStory).Revisions.Count > 0) return "tracked changes";
            if ((int)d.Endnotes.Count > 0 && (int)d.StoryRanges.Item(wdEndnotesStory).Revisions.Count > 0) return "tracked changes";
            if (ReadPrefsXml(d) == null) return "no document preferences yet";
            int st = (int)Sel.StoryType;
            if (st != wdMainTextStory && st != wdFootnotesStory && st != wdEndnotesStory) return "the cursor is not in the body text or a note";
            return null;
        }

        /// <summary>A story's whole text with each field as \x13 code \x15 (no result): one call for every code in it.</summary>
        static string CodesText(dynamic story)
        {
            dynamic r = story.Duplicate;
            dynamic mode = r.TextRetrievalMode;
            mode.IncludeHiddenText = true;
            mode.IncludeFieldCodes = true;
            return (string)r.Text ?? "";
        }

        static string WireCode(string code)
        {
            code = (code ?? "").Trim();
            return code.StartsWith(AddinZotero, StringComparison.Ordinal) ? code.Substring(AddinZotero.Length) : null;
        }

        struct RawBulkField
        {
            public string Id;
            public string Story;
            public string Wire;
            public int Offset;
            public int NoteIndex;
            public long Pos;
            public int Rank;
        }

        /// <summary>
        /// Parse one story's CodesText into its Zotero fields and \u0002 note reference mark positions.
        /// Verifies fieldCount (and noteCount when expectNotes >= 0) so hidden/nested fields or unexpected marks
        /// fall back cleanly to the old route.
        /// </summary>
        static List<RawBulkField> ParseStoryCodes(string text, int fieldCount, string prefix, string storyName, int expectNotes, out List<int> markOffsets)
        {
            markOffsets = new List<int>();
            var zotero = new List<RawBulkField>();
            int totalFields = 0;
            int len = text.Length;
            for (int i = 0; i < len; i++)
            {
                char ch = text[i];
                if (ch == NoteMark)
                {
                    markOffsets.Add(i);
                    continue;
                }
                if (ch != (char)FieldBegin) continue;
                int end = text.IndexOf((char)FieldEnd, i + 1);
                int inner = text.IndexOf((char)FieldBegin, i + 1);
                if (end < 0 || (inner >= 0 && inner < end)) throw new Stop("a field holds another field");
                totalFields++;
                string wire = WireCode(text.Substring(i + 1, end - i - 1));
                if (wire != null)
                {
                    int noteIdx = expectNotes >= 0 ? markOffsets.Count : 0;
                    if (expectNotes >= 0 && noteIdx < 1) throw new Stop("a note field has no reference mark");
                    zotero.Add(new RawBulkField { Id = prefix + totalFields, Story = storyName, Wire = wire, Offset = i, NoteIndex = noteIdx });
                }
                i = end;
            }
            // a field inside another field's result does not show in the text: then ordinals mean nothing
            if (totalFields != fieldCount) throw new Stop("not every field shows in the text");
            if (expectNotes >= 0 && markOffsets.Count != expectNotes) throw new Stop("note marks do not match note count");
            return zotero;
        }

        /// <summary>Document.getFields from the bulk text of each non-empty story: every Zotero field's code, no visible text.</summary>
        object ReadCodes(Command c)
        {
            return ReadAllStoryCodes(c, CodesText(c.Doc.Content));
        }

        static List<object> ReadAllStoryCodes(Command c, string mainText)
        {
            dynamic d = c.Doc;
            List<int> mainMarks;
            var mainFields = ParseStoryCodes(mainText, (int)d.Fields.Count, "m", "main", expectNotes: -1, out mainMarks);

            int fnCount = (int)d.Footnotes.Count;
            int enCount = (int)d.Endnotes.Count;
            List<RawBulkField> fnFields = null, enFields = null;
            if (fnCount > 0)
            {
                dynamic sr = d.StoryRanges.Item(wdFootnotesStory);
                int fc = (int)sr.Fields.Count;
                if (fc > 0)
                {
                    List<int> _;
                    string fnText = CodesText(sr);
                    fnFields = ParseStoryCodes(fnText, fc, "f", "fn", fnCount, out _);
                }
            }
            if (enCount > 0)
            {
                dynamic sr = d.StoryRanges.Item(wdEndnotesStory);
                int fc = (int)sr.Fields.Count;
                if (fc > 0)
                {
                    List<int> _;
                    string enText = CodesText(sr);
                    enFields = ParseStoryCodes(enText, fc, "e", "en", enCount, out _);
                }
            }

            List<RawBulkField> ordered;
            bool hasNoteZotero = (fnFields != null && fnFields.Count > 0) || (enFields != null && enFields.Count > 0);
            if (!hasNoteZotero)
            {
                ordered = mainFields;
            }
            else
            {
                if (mainMarks.Count != fnCount + enCount) throw new Stop("note reference marks do not match note count");
                var markPos = new Dictionary<string, int>(fnCount + enCount);
                if (fnCount > 0 && enCount == 0)
                {
                    for (int k = 1; k <= fnCount; k++) markPos["fn|" + k] = mainMarks[k - 1];
                }
                else if (enCount > 0 && fnCount == 0)
                {
                    for (int k = 1; k <= enCount; k++) markPos["en|" + k] = mainMarks[k - 1];
                }
                else
                {
                    // Both footnotes and endnotes exist: resolve which \u0002 in main belongs to which note via Reference.Start.
                    var refs = new List<Tuple<int, string, int>>(fnCount + enCount);
                    int idx = 0;
                    foreach (dynamic nt in d.Footnotes) { idx++; refs.Add(Tuple.Create((int)nt.Reference.Start, "fn", idx)); }
                    idx = 0;
                    foreach (dynamic nt in d.Endnotes) { idx++; refs.Add(Tuple.Create((int)nt.Reference.Start, "en", idx)); }
                    if (refs.Count != mainMarks.Count) throw new Stop("note reference marks do not match note count");
                    var sortedRefs = refs.OrderBy(r => r.Item1).ToList();
                    for (int j = 0; j < sortedRefs.Count; j++)
                        markPos[sortedRefs[j].Item2 + "|" + sortedRefs[j].Item3] = mainMarks[j];
                }

                var combined = new List<RawBulkField>(mainFields.Count + (fnFields?.Count ?? 0) + (enFields?.Count ?? 0));
                foreach (var f in mainFields)
                {
                    var x = f; x.Pos = x.Offset; x.Rank = 0;
                    combined.Add(x);
                }
                if (fnFields != null)
                {
                    foreach (var f in fnFields)
                    {
                        int pos;
                        if (!markPos.TryGetValue("fn|" + f.NoteIndex, out pos)) throw new Stop("footnote reference mark not found");
                        var x = f; x.Pos = pos; x.Rank = 1;
                        combined.Add(x);
                    }
                }
                if (enFields != null)
                {
                    foreach (var f in enFields)
                    {
                        int pos;
                        if (!markPos.TryGetValue("en|" + f.NoteIndex, out pos)) throw new Stop("endnote reference mark not found");
                        var x = f; x.Pos = pos; x.Rank = 1;
                        combined.Add(x);
                    }
                }
                ordered = FieldOrder.Sort(combined, f => f.Pos, f => f.Rank).ToList();
            }

            var fields = new List<object>(ordered.Count);
            c.Citations = 0;
            c.Bibliographies = 0;
            c.Fields.Clear();
            c.CodeRanges.Clear();
            c.ResultRanges.Clear();
            c.Codes.Clear();
            foreach (var f in ordered)
            {
                if (f.Wire.StartsWith("ITEM", StringComparison.Ordinal)) c.Citations++;
                else if (f.Wire.StartsWith("BIBL", StringComparison.Ordinal)) c.Bibliographies++;
                c.Codes[f.Id] = f.Wire;
                fields.Add(Json.Map("id", f.Id, "code", f.Wire, "text", "", "noteIndex", f.NoteIndex, "adjacent", false));
            }
            return fields;
        }

        static string StoryOfId(Command c, string id)
        {
            if (id == InsertedId) return c.InsertedStory ?? "main";
            if (!string.IsNullOrEmpty(id))
            {
                if (id[0] == 'f') return "fn";
                if (id[0] == 'e') return "en";
            }
            return "main";
        }

        /// <summary>
        /// Look up the Word fields behind ids, by their story prefix ('m'/'f'/'e') and place among that story's fields.
        /// One Fields.Item(i) call costs about as much as walking past a dozen fields (measured: 50 ms against 3.6 ms a
        /// field), so a few are asked for one by one and many in one walk. Each field found must still hold the code Zinc was told.
        /// </summary>
        void Find(Command c, IEnumerable<string> ids, bool verifyCodes = true)
        {
            var byStory = new Dictionary<char, HashSet<int>>();
            foreach (var id in ids)
            {
                if (string.IsNullOrEmpty(id) || c.Fields.ContainsKey(id) || !c.Codes.ContainsKey(id)) continue;
                char pfx = id[0];
                if (pfx != 'm' && pfx != 'f' && pfx != 'e') continue;
                HashSet<int> set;
                if (!byStory.TryGetValue(pfx, out set)) { set = new HashSet<int>(); byStory[pfx] = set; }
                set.Add(int.Parse(id.Substring(1)));
            }
            foreach (var kv in byStory)
            {
                char pfx = kv.Key;
                var wanted = kv.Value;
                string story = pfx == 'm' ? "main" : (pfx == 'f' ? "fn" : "en");
                dynamic fields = StoryFields(story);
                int last = wanted.Max();
                if (wanted.Count * 12 < last)
                {
                    foreach (int n in wanted) c.Fields[pfx.ToString() + n] = (object)fields.Item(n);
                }
                else
                {
                    int i = 0;
                    foreach (dynamic f in fields)
                    {
                        i++;
                        if (wanted.Contains(i)) c.Fields[pfx.ToString() + i] = (object)f;
                        if (i >= last) break;
                    }
                }
                if (verifyCodes)
                {
                    foreach (int n in wanted)
                    {
                        string id = pfx.ToString() + n;
                        dynamic cr = FieldOf(c, id).Code;
                        if (WireCode((string)cr.Text) != c.Codes[id]) throw new Stop("the fields are not where they were read");
                        c.CodeRanges[id] = (object)cr;
                    }
                }
            }
        }

        static dynamic FieldOf(Command c, string id)
        {
            object f;
            if (id == InsertedId && c.Inserted != null) return c.Inserted;
            if (!c.Fields.TryGetValue(id ?? "", out f)) throw new Stop("the document changed: a field is gone");
            return f;
        }

        static bool SameText(string a, string b)
        {
            Func<string, string> lines = s => (s ?? "").Replace("\r\n", "\n").Replace('\r', '\n');
            return lines(a) == lines(b);
        }

        /// <summary>Carry out one of Zinc's commands and give its answer. Arguments after the document id, as Zotero sends them.</summary>
        object Carry(Command c, string command, object[] args)
        {
            dynamic d = c.Doc;
            switch (command)
            {
                case "Application.getActiveDocument":
                    return Json.Map("documentID", (string)d.FullName, "outputFormat", "rtf", "supportedNotes", new[] { "footnotes", "endnotes" },
                        "supportsTextInsertion", false, "supportsCitationMerging", true, "processorName", "Zinc for Word");
                case "Document.getDocumentData": return ReadPrefsXml(d) ?? "";
                case "Document.setDocumentData":
                    SetPrefs(Json.Map("xml", Convert.ToString(args[1])));
                    return null;
                case "Document.canInsertField": return true;
                case "Document.cursorInField": return null;   // checked before the command started
                case "Document.insertField":
                    {
                        int noteType = Convert.ToInt32(args[2]);
                        dynamic sel = Sel;
                        int storyType = (int)sel.StoryType;
                        if (storyType != wdMainTextStory && storyType != wdFootnotesStory && storyType != wdEndnotesStory)
                            throw new Stop("the cursor is not in the body text or a note");
                        dynamic range = sel.Range;
                        range.Collapse(0);
                        // (a cursor can sit in a field's code even while codes are hidden)
                        if ((bool)range.Information(wdInFieldResult) || (bool)range.Information(wdInFieldCode))
                        {
                            // never nest: continue after the field the cursor is in (as InsertField does)
                            int after = FieldEndAround(d, storyType, (int)range.Start);
                            if (after >= 0) { range = range.Duplicate; range.SetRange(after, after); }
                        }
                        int noteIndex = 0;
                        bool createdNote = false;
                        if ((noteType == 1 || noteType == 2) && storyType == wdMainTextStory)
                        {
                            dynamic nt = noteType == 1 ? d.Footnotes.Add(range) : d.Endnotes.Add(range);
                            noteIndex = (int)nt.Index;
                            range = nt.Range;
                            range.Collapse(1);
                            createdNote = true;
                        }
                        else if (storyType == wdFootnotesStory || storyType == wdEndnotesStory)
                        {
                            try { noteIndex = (int)(storyType == wdFootnotesStory ? range.Footnotes : range.Endnotes).Item(1).Index; } catch { }
                        }
                        string insertedStory = storyType == wdMainTextStory
                            ? (noteType == 1 ? "fn" : (noteType == 2 ? "en" : "main"))
                            : (storyType == wdFootnotesStory ? "fn" : "en");
                        c.Changed = true;
                        c.InsertedStory = insertedStory;
                        if (_depth > 0 && _batchStory == null) _batchStory = insertedStory;
                        c.Step("insert:where");
                        dynamic f = NewField((object)range, " " + AddinZotero + "TEMP ", new object[] { Json.Map("t", "{Citation}") });
                        c.Inserted = (object)f;
                        c.Step("insert:field");
                        int end = (int)f.Result.End + 1;
                        if (storyType == wdMainTextStory && !createdNote) { try { sel.SetRange(end, end); } catch { } }
                        c.Step("insert:cursor");
                        return Json.Map("id", InsertedId, "code", "TEMP", "text", "{Citation}", "noteIndex", noteIndex, "adjacent", false);
                    }
                case "Field.setCode":
                    {
                        string id = Convert.ToString(args[1]);
                        string code = Convert.ToString(args[2]);
                        // only the field this command made is rewritten one at a time; all others come in the batch
                        if (id != InsertedId) throw new Stop("unexpected " + command);
                        FieldOf(c, id).Code.Text = Wrap(AddinZotero + code);
                        return null;
                    }
                case "Document.getFields":
                    if (args.Length < 3 || Convert.ToString(args[2]) != "codesOnly") throw new Stop("unexpected full read");
                    return ReadCodes(c);   // from here on the new field goes by its place, like every other
                case "Document.getFieldTexts":
                    {
                        var ids = Json.Arr(args[1]).Select(x => Convert.ToString(x)).ToList();
                        if (ids.Count > ManyWrites) PauseLayout();
                        Find(c, ids);
                        var texts = new Dictionary<string, object>();
                        foreach (var id in ids)
                        {
                            object rrObj;
                            if (!c.ResultRanges.TryGetValue(id, out rrObj))
                            {
                                rrObj = (object)FieldOf(c, id).Result;
                                c.ResultRanges[id] = rrObj;
                            }
                            texts[id] = (string)((dynamic)rrObj).Text ?? "";
                        }
                        return texts;
                    }
                case "Field.select":
                    {
                        string id = Convert.ToString(args[1]);
                        Find(c, new[] { id });
                        FieldOf(c, id).Result.Select();
                        return null;
                    }
                case "Document.writeFields": WriteBatch(c, Json.Arr(args[1]).Select(Json.Obj).ToList()); return null;
                case "Document.setBibliographyStyle":
                    {
                        dynamic style = BibliographyStyle(d);
                        if (style != null)
                            SetBibliographyStyleFormat(style, Json.Map("firstLineIndent", args[1], "indent", args[2], "lineSpacing", args[3], "entrySpacing", args[4], "tabStops", args[5]));
                        return null;
                    }
                case "Document.displayAlert":
                    {
                        // a question for the user; any other alert means Zinc could not do it, and the sidebar's route may
                        if (Convert.ToInt32(args[3]) != ButtonsYesNo) throw new Stop(Convert.ToString(args[1]));
                        try { _app.ScreenUpdating = true; _app.ScreenRefresh(); } catch { }
                        bool yes = Ask(Convert.ToString(args[1]));
                        try { _app.ScreenUpdating = false; } catch { }
                        return yes ? 1 : 0;
                    }
                case "Document.activate":
                case "Document.cleanup": return null;
                default: throw new Stop("this add-in does not know " + command);
            }
        }

        sealed class BatchWrite
        {
            public string Id;
            public string Story;
            public object Field;
            public object CodeRange;
            public string WrappedCode;
            public Dictionary<string, object> Spec;
            /// <summary>Pre-verified Result range and plain text when only res.Text needs to change (same bulk path as SetFields).</summary>
            public object FastResult;
            public string FastText;
        }

        /// <summary>
        /// Every field's code, and its text where one is expected, is compared with what Zinc worked from before the first
        /// write. Like SetFields, all Code/Result range lookups and uniform-font checks run BEFORE the first write so
        /// renumbering many citations uses 2 COM calls per field (CodeRange.Text + Result.Text) instead of re-resolving
        /// field ranges after writes dirty layout.
        /// </summary>
        void WriteBatch(Command c, List<Dictionary<string, object>> writes)
        {
            dynamic d = c.Doc;
            var meanwhile = Meanwhile;
            Meanwhile = null;
            meanwhile?.Invoke();
            if (writes.Count > ManyWrites) PauseLayout();
            // WriteBatch checks every field's expectCode right below, so Find need not read Code.Text first.
            Find(c, writes.Select(w => Json.Str(w, "id")), verifyCodes: false);
            c.Step("wb:find");
            var todo = new List<BatchWrite>(writes.Count);
            foreach (var w in writes)
            {
                string id = Json.Str(w, "id");
                dynamic f = FieldOf(c, id);
                object crObj;
                if (!c.CodeRanges.TryGetValue(id, out crObj))
                {
                    crObj = (object)f.Code;
                    c.CodeRanges[id] = crObj;
                }
                string existingCode = (string)((dynamic)crObj).Text;
                if (WireCode(existingCode) != Json.Str(w, "expectCode").Trim()) throw new Stop("a citation changed while Zinc was working");

                string expected = Json.Str(w, "expectText");
                bool bibliography = Json.Bool(w, "bibliography");
                bool hasText = Json.Str(w, "text") != null;
                object rrObj = null;
                if (expected != null || (hasText && !bibliography))
                {
                    if (!c.ResultRanges.TryGetValue(id, out rrObj))
                    {
                        rrObj = (object)f.Result;
                        c.ResultRanges[id] = rrObj;
                    }
                    if (expected != null && !SameText((string)((dynamic)rrObj).Text, expected))
                        throw new Stop("a citation's text changed while Zinc was working");
                }

                string code = Json.Str(w, "code");
                string wrapped = code != null ? Wrap(AddinZotero + code) : null;
                if (wrapped != null && string.Equals(existingCode, wrapped, StringComparison.Ordinal)) wrapped = null;

                object fastResult = null;
                string fastText = null;
                if (hasText && !bibliography && rrObj != null)
                {
                    var runs = Json.Arr(Json.Get(w, "runs"));
                    if (runs.Length > 0)
                    {
                        List<RunSpan> spans; int styled; bool oneStyle; byte flags;
                        string text = ParseRuns(runs, out spans, out styled, out oneStyle, out flags);
                        if (oneStyle)
                        {
                            try
                            {
                                if (FontIs((object)((dynamic)rrObj).Font, flags)) { fastResult = rrObj; fastText = text; }
                            }
                            catch { }
                        }
                    }
                }
                todo.Add(new BatchWrite
                {
                    Id = id,
                    Story = StoryOfId(c, id),
                    Field = (object)f,
                    CodeRange = crObj,
                    WrappedCode = wrapped,
                    Spec = w,
                    FastResult = fastResult,
                    FastText = fastText,
                });
            }
            c.Step("wb:prep");
            // Keep each story contiguous within the UndoRecord so Word's single Undo restores footnote/endnote edits too.
            var ordered = todo.OrderBy(t => StoryWriteRank(t.Story, _batchStory)).ToList();
            c.Changed = true;
            Untracked((object)d, () =>
            {
                foreach (var t in ordered)
                {
                    var w = t.Spec;
                    if (t.FastResult != null)
                    {
                        if (t.WrappedCode != null) ((dynamic)t.CodeRange).Text = t.WrappedCode;
                        ((dynamic)t.FastResult).Text = t.FastText;
                        c.Written++;
                        continue;
                    }
                    if (t.WrappedCode != null) ((dynamic)t.CodeRange).Text = t.WrappedCode;
                    var runs = Json.Arr(Json.Get(w, "runs"));
                    bool bibliography = Json.Bool(w, "bibliography");
                    if (Json.Str(w, "text") != null)
                    {
                        var bibEdit = bibliography ? Json.Obj(Json.Get(w, "bibEdit")) : null;
                        bool ranged = false;
                        if (bibEdit != null)
                        {
                            try { ranged = EditBibliographyRange((object)d, t.Field, bibEdit); }
                            catch (Exception ex) { Log.Error("single-range bibliography edit failed; rewriting whole list", ex); ranged = false; }
                        }
                        if (bibliography) c.Step(ranged ? "bib:range" : "bib:full");
                        if (!ranged)
                        {
                            if (runs.Length == 0) runs = new object[] { Json.Map("t", "") };
                            SetResult(t.Field, runs, isBibl: bibliography);
                            if (bibliography) ApplyBibliographyFormat((object)d, t.Field, null);
                        }
                    }
                    c.Written++;
                }
            });
            c.Step("wb:write");
        }

        // ---------------------------------------------------------------- the wire

        /// <summary>One request to Zinc's word-processor server: the next command {command, arguments}.</summary>
        static Dictionary<string, object> Send(Command c, string what, object body)
        {
            var sw = System.Diagnostics.Stopwatch.StartNew();
            var reply = ZnClient.WordProcessor("/connector/document/" + what, body);
            c.ZincMs += sw.ElapsedMilliseconds;
            var next = Json.Obj(Json.Get(reply, "body"));
            // 202: a dialog waits in Zinc's window; 503: another word processor's command is running
            if (Json.Int(reply, "status") != 200 || next == null) throw new Stop("Zinc answered " + Json.Int(reply, "status"));
            return next;
        }

        /// <summary>Tell Zinc to drop the command, and answer what it still asks (its own alert) with nothing done.</summary>
        static void Abandon(Command c, string why)
        {
            try
            {
                var next = Send(c, "respond", Json.Map("error", "ClientError", "message", why));
                for (int i = 0; i < 8 && Json.Str(next, "command") != "Document.complete"; i++) next = Send(c, "respond", null);
            }
            catch (Exception e) { Log.Write("could not end Zinc's command: " + e.Message); }
        }
    }
}

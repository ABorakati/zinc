using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;

namespace ZoteroNext.Word
{
    /// <summary>
    /// Zotero-compatible fields and document preferences in the active Word document. Everything is late bound
    /// (dynamic) so no Office interop assembly is needed; the add-in and the test harness share this class.
    /// All calls must come from the thread that owns the Word object (Word's UI thread, or the harness thread).
    ///
    /// Field layout, as Zotero's Word plugin writes it:   { ADDIN ZOTERO_ITEM CSL_CITATION {json} } result
    ///                                                    { ADDIN ZOTERO_BIBL {json} CSL_BIBLIOGRAPHY } result
    /// Fields.Add(.., "ADDIN ..") creates a field WITHOUT a result part (text cannot be put inside it), so a field with
    /// a result is created as QUOTE "x" and its code is then replaced.
    /// </summary>
    internal sealed partial class WordDoc
    {
        const int wdFieldEmpty = -1, wdFieldQuote = 35, wdFieldAddin = 81, wdMainTextStory = 1, wdFootnotesStory = 2, wdEndnotesStory = 3;
        const int wdInFieldCode = 44, wdInFieldResult = 45;
        const int wdNormalView = 1, wdPrintView = 3;
        const int wdUnderlineNone = 0, wdUnderlineDash = 7;
        const float wdUndefined = 9999999f;
        const byte FlagItalic = 1, FlagBold = 2, FlagSup = 4, FlagSub = 8, FlagSmallCaps = 16, FlagUnderlineDash = 32;
        // Minimum number of styled runs before SetResult uses a single-shot RTF Range.InsertFile instead of per-run Font calls.
        const int RtfRunThreshold = 8;
        const string PrefName = "ZOTERO_PREF_";
        static readonly Regex ItemCode = new Regex(@"^\s*ADDIN\s+ZOTERO_ITEM\b");
        static readonly Regex BiblCode = new Regex(@"^\s*ADDIN\s+ZOTERO_BIBL\b");

        readonly dynamic _app;
        /// <summary>The Word window (its handle) whose sidebar this WordDoc serves, or 0 for none. Its calls then act on the
        /// document that window shows, whichever window is in front: a sidebar waits on Zinc and on the user between reading
        /// the fields and writing them, and the user may switch windows meanwhile.</summary>
        readonly long _window;
        public WordDoc(object app, long window = 0) { _app = app; _window = window; }

        /// <summary>
        /// The document the calls act on: its full path (set by SetTarget), or null for the document of this WordDoc's window
        /// (Word's active one without a window). The agent API (MCP) has its own WordDoc, so a target never leaks into a sidebar.
        /// </summary>
        public string Target;

        /// <summary>A second WordDoc over the same Word, with its own window, target and batch/undo state.</summary>
        public WordDoc Clone(long window = 0) { return new WordDoc((object)_app, window); }

        void NeedWord() { if (_app == null) throw new InvalidOperationException("Word is not available (no Word instance behind this bridge)."); }

        dynamic Doc
        {
            get
            {
                NeedWord();
                if ((int)_app.Documents.Count == 0) throw new InvalidOperationException("No document is open in Word.");
                if (!string.IsNullOrEmpty(Target)) return FindDocument(Target);
                return _window == 0 ? _app.ActiveDocument : Window.Document;
            }
        }

        /// <summary>The window the calls act in: the target document's, else this WordDoc's own, else Word's active one.</summary>
        dynamic Window
        {
            get
            {
                if (!string.IsNullOrEmpty(Target)) return Doc.ActiveWindow;
                if (_window == 0) return _app.ActiveWindow;
                foreach (dynamic w in _app.Windows) if ((long)(int)w.Hwnd == _window) return w;
                throw new InvalidOperationException("The document this sidebar belongs to was closed.");
            }
        }

        /// <summary>The selection (cursor) of the target document's window.</summary>
        dynamic Sel
        {
            get
            {
                if (string.IsNullOrEmpty(Target)) return _window == 0 ? _app.Selection : Window.Selection;
                try { return Window.Selection; }
                catch { throw new InvalidOperationException("The document has no window, so it has no cursor. Insert at the end or after some text instead."); }
            }
        }

        dynamic FindDocument(string which)
        {
            dynamic docs = _app.Documents;
            int n = (int)docs.Count;
            if (n == 0) throw new InvalidOperationException("No document is open in Word.");
            var byName = new List<object>();
            var names = new List<string>();
            for (int i = 1; i <= n; i++)
            {
                dynamic d = docs.Item(i);
                string full = (string)d.FullName, name = (string)d.Name;
                names.Add(name);
                if (string.Equals(full, which, StringComparison.OrdinalIgnoreCase)) return d;
                if (string.Equals(name, which, StringComparison.OrdinalIgnoreCase)) byName.Add((object)d);
            }
            if (byName.Count == 1) return byName[0];
            if (byName.Count > 1) throw new InvalidOperationException("Several open documents are named '" + which + "'; use the full path from list_documents.");
            throw new InvalidOperationException("No open document matches '" + which + "'. Open documents: " + string.Join(", ", names) + ".");
        }

        /// <summary>p.document = name or path of an open document, or null/empty for the active one. Applies to every later call of this WordDoc.</summary>
        public object SetTarget(Dictionary<string, object> p)
        {
            string which = Json.Str(p, "document");
            if (string.IsNullOrEmpty(which)) { Target = null; return Json.Map("ok", true); }
            dynamic d = FindDocument(which);
            Target = (string)d.FullName;
            return Json.Map("ok", true, "name", (string)d.Name, "path", Target);
        }

        /// <summary>The open documents, for the agent API.</summary>
        public object List()
        {
            NeedWord();
            var list = new List<object>();
            dynamic docs = _app.Documents;
            int n = (int)docs.Count;
            string active = null;
            if (n > 0) { try { active = (string)_app.ActiveDocument.FullName; } catch { } }
            for (int i = 1; i <= n; i++)
            {
                dynamic d = docs.Item(i);
                string full = (string)d.FullName;
                list.Add(Json.Map("name", (string)d.Name, "path", full, "active", active != null && string.Equals(active, full, StringComparison.OrdinalIgnoreCase), "saved", (bool)d.Saved, "readOnly", (bool)d.ReadOnly));
            }
            return list;
        }

        /// <summary>
        /// A document position for an insert: p.end = just before the last paragraph mark of the body; p.afterText (+ occurrence, 1-based) =
        /// the end of the n-th case-sensitive match of that text in the body. Returns {pos}. Throws with the match count when there is no such match.
        /// </summary>
        public object Locate(Dictionary<string, object> p)
        {
            dynamic d = Doc;
            if (Json.Bool(p, "end")) return Json.Map("pos", Math.Max(0, (int)d.Content.End - 1));
            string text = Json.Str(p, "afterText");
            if (string.IsNullOrEmpty(text)) throw new ArgumentException("afterText is required");
            if (text.Length > 250) throw new ArgumentException("afterText is limited to 250 characters (Word's search limit)");
            if (text.IndexOf('\r') >= 0 || text.IndexOf('\n') >= 0) throw new ArgumentException("afterText must be within one paragraph");
            int occurrence = Math.Max(1, Json.Int(p, "occurrence", 1));
            int found = 0, hit = -1;
            int docEnd = (int)d.Content.End;
            dynamic rng = d.Content;
            for (int guard = 0; guard < 20000; guard++)
            {
                dynamic f = rng.Find;
                f.ClearFormatting();
                // FindText, MatchCase, MatchWholeWord, MatchWildcards, MatchSoundsLike, MatchAllWordForms, Forward, Wrap (wdFindStop)
                bool ok = (bool)f.Execute(text.Replace("^", "^^"), true, false, false, false, false, true, 0);
                if (!ok) break;
                found++;
                int end = (int)rng.End;
                if (found == occurrence) { hit = end; break; }
                if (end >= docEnd) break;
                rng = d.Range(end, docEnd);
            }
            if (hit < 0)
            {
                throw new InvalidOperationException("The text '" + (text.Length > 60 ? text.Substring(0, 60) + "..." : text) + "' was not found" +
                    (found > 0 ? " as occurrence " + occurrence + " (only " + found + " occurrence(s) in the document body)" : " in the document body") + ". Matching is case-sensitive and covers one paragraph.");
            }
            return Json.Map("pos", hit);
        }

        /// <summary>Abandon a half-finished batch (a timed-out agent call): close the undo record, switch screen updating back on, clear the target.</summary>
        public void ResetBatch()
        {
            Target = null;
            if (_depth > 0) { _depth = 1; End(); }
        }

        // ---------------------------------------------------------------- state

        public Dictionary<string, object> State()
        {
            NeedWord();
            if ((int)_app.Documents.Count == 0) return Json.Map("hasDoc", false);
            dynamic d = Doc;
            var prefs = ReadPrefsXml(d);
            return Json.Map("hasDoc", true, "name", (string)d.Name, "fullName", (string)d.FullName, "readOnly", (bool)d.ReadOnly,
                "prefsXml", prefs, "protection", (int)d.ProtectionType, "trackingLocked", TrackingLocked(d));
        }

        // ---------------------------------------------------------------- fields

        sealed class Entry
        {
            public int Note; public string Story; public int Idx; public string Kind; public string Code; public string Text; public long Pos; public int Rank; public int Start, End;
            public bool Tracked;
            public bool ResultTracked;
        }

        static string KindOf(string code)
        {
            // a field deleted with Track Changes on reads back a null code: not a field of ours any more (a null used to
            // throw here and break every later field scan, so the sidebar could not refresh after a tracked delete)
            if (string.IsNullOrEmpty(code)) return null;
            if (ItemCode.IsMatch(code)) return "item";
            if (BiblCode.IsMatch(code)) return "bibl";
            return null;
        }

        // ---------------------------------------------------------------- Track Changes
        //
        // Field codes are metadata. With Track Changes on, rewriting one makes Word keep the old code as a tracked
        // deletion next to the new one as a tracked insertion: the Reviewing Pane and the change balloons then show raw
        // "ADDIN ZOTERO_ITEM CSL_CITATION {json}" text, and Code.Text reads back as old + new JSON glued together (which no
        // longer parses, so the next refresh loses those citations). Zotero's own Word plugin switches tracking off for its
        // whole session; here it is off only inside one synchronous call that rewrites an existing field and is switched
        // back on before the call returns, so nothing the user types is ever untracked. New and deleted citations stay
        // tracked: those are the user's edits.

        const int wdRevisionInsert = 1;
        const int wdRevisionDelete = 2;
        const int wdRevisionMovedFrom = 14;
        const int wdRevisionMovedTo = 15;

        /// <summary>Revisions that alter text (insert, delete, move); formatting/language revisions do not damage field codes or results.</summary>
        static bool IsTextRevision(int type)
        {
            return type == wdRevisionInsert || type == wdRevisionDelete || type == wdRevisionMovedFrom || type == wdRevisionMovedTo;
        }

        // ---------------------------------------------------------------- locked tracking
        //
        // Review > Track Changes > Lock Tracking (a password; journal production files often have it) protects a document
        // with wdAllowOnlyRevisions: Track Changes cannot be switched off. Every rewrite of an existing field would then be
        // recorded, field codes included: the old JSON stays as a tracked deletion beside the new, so the code reads as two
        // glued together and stops parsing, and a tracked formatting change in the bibliography makes Word's tracked-change
        // list loop. So while tracking is locked the add-in changes no citation at all: every write says why and does
        // nothing, and the sidebar shows the lock. The user's own edits are untouched; unlocking (with the password) or
        // working on a copy without the lock lets Zinc update the citations again.

        const int wdAllowOnlyRevisions = 0;

        public const string TrackingLockedMessage =
            "Track Changes is locked in this document (Review > Track Changes > Lock Tracking), so Zinc cannot switch it off " +
            "while it updates citations, and updating them with tracking on would record every field code as a tracked change " +
            "and damage the citations. Zinc has changed nothing. Unlock tracking (it needs the password), or work on a copy " +
            "without the lock.";

        static bool TrackingLocked(dynamic d)
        {
            try { return (int)d.ProtectionType == wdAllowOnlyRevisions; } catch { return false; }
        }

        /// <summary>Refuse a change to the citations, before anything is written, while Track Changes is locked.</summary>
        void EnsureTrackingUnlocked()
        {
            if (TrackingLocked(Doc)) throw new InvalidOperationException(TrackingLockedMessage);
        }

        /// <summary>
        /// Run act with the document's Track Changes off, restoring the user's setting afterwards (also on error). When Word
        /// will not switch it off (locked tracking, however that came about), act is not run at all: a write made with
        /// tracking on damages field codes (see above).
        /// </summary>
        static void Untracked(object doc, Action act)
        {
            dynamic d = doc;
            bool was = false;
            try { was = (bool)d.TrackRevisions; } catch { }
            if (was)
            {
                try { d.TrackRevisions = false; } catch { }
                bool still = true;
                try { still = (bool)d.TrackRevisions; } catch { }
                if (still) throw new InvalidOperationException(TrackingLockedMessage);
            }
            try { act(); }
            finally { if (was) { try { d.TrackRevisions = true; } catch (Exception e) { Log.Error("could not switch Track Changes back on", e); } } }
        }

        struct TrackedInsert
        {
            public string Author;
            public string DateUtc;
            public bool WholeField;
        }

        /// <summary>
        /// If a citation's entire result sits inside one tracked insertion (e.g. a reviewer inserted the citation with
        /// Track Changes on), returns its original author, UTC date, and whether the insertion wraps the whole field.
        /// Accepts any number of formatting revisions alongside that single insertion; any deletion, move, or second
        /// insertion returns null. Read by index with RevisionBudgetMs cap, never foreach. Never touches Application.UserName.
        /// </summary>
        static TrackedInsert? FindTrackedInsertion(object resObj, object codeRangeObj)
        {
            try
            {
                dynamic res = resObj;
                dynamic revs = res.Revisions;
                int n = (int)revs.Count;
                if (n == 0) return null;
                int rs = (int)res.Start, re = (int)res.End;
                var sw = System.Diagnostics.Stopwatch.StartNew();
                TrackedInsert? found = null;
                int foundStart = -1, foundEnd = -1;
                for (int i = 1; i <= n; i++)
                {
                    if (sw.ElapsedMilliseconds > RevisionBudgetMs) return null;
                    dynamic rev = revs.Item(i);
                    int type = (int)rev.Type;
                    if (type == wdRevisionInsert)
                    {
                        dynamic rg = rev.Range;
                        int vs = (int)rg.Start, ve = (int)rg.End;
                        if (vs > rs || ve < re) return null;
                        string author = (string)rev.Author;
                        if (string.IsNullOrEmpty(author)) return null;
                        string dateUtc = ((DateTime)rev.Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ");
                        if (found.HasValue)
                        {
                            // Word repeats the same field-spanning insertion entry once per run when a formatting revision sits on the field.
                            if (found.Value.Author == author && found.Value.DateUtc == dateUtc && vs == foundStart && ve == foundEnd) continue;
                            return null;
                        }
                        bool whole = false;
                        if (codeRangeObj != null)
                        {
                            dynamic cr = codeRangeObj;
                            whole = vs <= (int)cr.Start - 1 && ve >= re + 1;
                        }
                        found = new TrackedInsert { Author = author, DateUtc = dateUtc, WholeField = whole };
                        foundStart = vs; foundEnd = ve;
                    }
                    else if (IsTextRevision(type))
                    {
                        return null;
                    }
                }
                return found;
            }
            catch { return null; }
        }

        static string XmlEsc(string s)
        {
            return (s ?? "").Replace("&", "&amp;").Replace("<", "&lt;").Replace(">", "&gt;").Replace("\"", "&quot;").Replace("'", "&apos;");
        }

        const int wdStyleTypeCharacter = 2;
        const int wdColorAutomatic = -16777216;
        static readonly string[] HighlightNames = {
            null, "black", "blue", "cyan", "green", "magenta", "red", "yellow", "white",
            "darkBlue", "darkCyan", "darkGreen", "darkMagenta", "darkRed", "darkYellow", "darkGray", "lightGray"
        };

        struct RunFormatBase
        {
            public string CharStyleName;
            public string FontName;
            public float FontSize;
            public string ColorHex;
            public string HighlightName;
            public bool AllCaps;
        }

        static RunFormatBase ReadRunFormatBase(object resObj)
        {
            var fmt = new RunFormatBase
            {
                FontName = GetRangeFontName(resObj),
                FontSize = GetRangeFontSize(resObj),
            };
            try
            {
                dynamic first = ((dynamic)resObj).Duplicate;
                first.Collapse(1);
                first.MoveEnd(1, 1);
                try
                {
                    dynamic st = first.Style;
                    if (st != null && (int)st.Type == wdStyleTypeCharacter)
                    {
                        string name = (string)st.NameLocal;
                        if (!string.IsNullOrEmpty(name)) fmt.CharStyleName = name;
                    }
                }
                catch { }
                try
                {
                    int col = (int)first.Font.Color;
                    if (col != wdColorAutomatic && col != (int)wdUndefined)
                        fmt.ColorHex = string.Format("{0:X2}{1:X2}{2:X2}", col & 0xFF, (col >> 8) & 0xFF, (col >> 16) & 0xFF);
                }
                catch { }
                try
                {
                    int hl = (int)first.HighlightColorIndex;
                    if (hl >= 1 && hl < HighlightNames.Length) fmt.HighlightName = HighlightNames[hl];
                }
                catch { }
                try { fmt.AllCaps = (int)first.Font.AllCaps == -1; } catch { }
            }
            catch { }
            return fmt;
        }

        static string BuildTrackedRunsXml(List<RunSpan> spans, RunFormatBase fmt, string rStyleId)
        {
            var sb = new StringBuilder();
            string rStyleXml = !string.IsNullOrEmpty(rStyleId)
                ? "<w:rStyle w:val=\"" + XmlEsc(rStyleId) + "\"/>"
                : "";
            string rFontsXml = !string.IsNullOrEmpty(fmt.FontName)
                ? "<w:rFonts w:ascii=\"" + XmlEsc(fmt.FontName) + "\" w:hAnsi=\"" + XmlEsc(fmt.FontName) + "\"/>"
                : "";
            string colorXml = !string.IsNullOrEmpty(fmt.ColorHex)
                ? "<w:color w:val=\"" + fmt.ColorHex + "\"/>"
                : "";
            string szXml = fmt.FontSize > 0 && fmt.FontSize != wdUndefined
                ? "<w:sz w:val=\"" + ((int)Math.Round(fmt.FontSize * 2)) + "\"/>"
                : "";
            string hlXml = !string.IsNullOrEmpty(fmt.HighlightName)
                ? "<w:highlight w:val=\"" + fmt.HighlightName + "\"/>"
                : "";
            for (int k = 0; k < spans.Count; k++)
            {
                var sp = spans[k];
                if (sp.Text.Length == 0) continue;
                // OOXML CT_RPr schema order: rStyle, rFonts, b, i, smallCaps, color, sz, highlight, u, vertAlign.
                var rpr = new StringBuilder();
                if (rStyleXml.Length > 0) rpr.Append(rStyleXml);
                if (rFontsXml.Length > 0) rpr.Append(rFontsXml);
                if ((sp.Flags & FlagBold) != 0) rpr.Append("<w:b/>");
                if ((sp.Flags & FlagItalic) != 0) rpr.Append("<w:i/>");
                if (fmt.AllCaps) rpr.Append("<w:caps/>");
                if ((sp.Flags & FlagSmallCaps) != 0) rpr.Append("<w:smallCaps/>");
                if (colorXml.Length > 0) rpr.Append(colorXml);
                if (szXml.Length > 0) rpr.Append(szXml);
                if (hlXml.Length > 0) rpr.Append(hlXml);
                if ((sp.Flags & FlagUnderlineDash) != 0) rpr.Append("<w:u w:val=\"dash\"/>");
                if ((sp.Flags & FlagSup) != 0) rpr.Append("<w:vertAlign w:val=\"superscript\"/>");
                else if ((sp.Flags & FlagSub) != 0) rpr.Append("<w:vertAlign w:val=\"subscript\"/>");
                sb.Append("<w:r>");
                if (rpr.Length > 0) sb.Append("<w:rPr>").Append(rpr).Append("</w:rPr>");
                sb.Append("<w:t xml:space=\"preserve\">").Append(XmlEsc(sp.Text)).Append("</w:t></w:r>");
            }
            return sb.ToString();
        }

        static string WrapFlatOpcIns(TrackedInsert ins, string innerRunsXml, string charStyleId, string charStyleName)
        {
            string stylesParts = "";
            if (!string.IsNullOrEmpty(charStyleId) && !string.IsNullOrEmpty(charStyleName))
            {
                stylesParts =
                    "<pkg:part pkg:name=\"/word/_rels/document.xml.rels\" pkg:contentType=\"application/vnd.openxmlformats-package.relationships+xml\"><pkg:xmlData>"
                    + "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">"
                    + "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>"
                    + "</Relationships></pkg:xmlData></pkg:part>"
                    + "<pkg:part pkg:name=\"/word/styles.xml\" pkg:contentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"><pkg:xmlData>"
                    + "<w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">"
                    + "<w:style w:type=\"character\" w:styleId=\"" + XmlEsc(charStyleId) + "\"><w:name w:val=\"" + XmlEsc(charStyleName) + "\"/></w:style>"
                    + "</w:styles></pkg:xmlData></pkg:part>";
            }
            return "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>"
                + "<?mso-application progid=\"Word.Document\"?>"
                + "<pkg:package xmlns:pkg=\"http://schemas.microsoft.com/office/2006/xmlPackage\">"
                + "<pkg:part pkg:name=\"/_rels/.rels\" pkg:contentType=\"application/vnd.openxmlformats-package.relationships+xml\"><pkg:xmlData>"
                + "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">"
                + "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>"
                + "</Relationships></pkg:xmlData></pkg:part>"
                + stylesParts
                + "<pkg:part pkg:name=\"/word/document.xml\" pkg:contentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"><pkg:xmlData>"
                + "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p>"
                + "<w:ins w:id=\"1\" w:author=\"" + XmlEsc(ins.Author) + "\" w:date=\"" + XmlEsc(ins.DateUtc) + "\">"
                + innerRunsXml
                + "</w:ins></w:p></w:body></w:document></pkg:xmlData></pkg:part></pkg:package>";
        }

        /// <summary>
        /// Replace a tracked-inserted citation via Range.InsertXML carrying the original author, date, direct run
        /// formatting (font, size, colour, highlight) and character style so the suggestion stays intact without ever
        /// touching Word's user-name settings. Called inside Untracked. Returns false if InsertXML cannot handle the
        /// citation (caller falls back to ordinary rewrite).
        /// </summary>
        static bool TryWriteTrackedInsertXml(object fObj, object codeRangeObj, object resObj, TrackedInsert ins, string wrappedCode, string existingCode, List<RunSpan> spans)
        {
            // Multi-paragraph citations are rare; keep InsertXML strictly single-paragraph so no extra paragraph is introduced.
            if (spans.Any(s => s.Text.IndexOf('\r') >= 0 || s.Text.IndexOf('\n') >= 0)) return false;
            try
            {
                dynamic res = resObj;
                var fmt = ReadRunFormatBase(resObj);
                string rStyleId = !string.IsNullOrEmpty(fmt.CharStyleName) ? Regex.Replace(fmt.CharStyleName, @"\s+", "") : null;
                string runsXml = BuildTrackedRunsXml(spans, fmt, rStyleId);
                if (ins.WholeField && codeRangeObj != null)
                {
                    dynamic cr = codeRangeObj;
                    string codeText = wrappedCode ?? existingCode;
                    string fieldXml =
                        "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>"
                        + "<w:r><w:rPr><w:caps w:val=\"0\"/></w:rPr><w:instrText xml:space=\"preserve\">" + XmlEsc(codeText) + "</w:instrText></w:r>"
                        + "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>"
                        + runsXml
                        + "<w:r><w:fldChar w:fldCharType=\"end\"/></w:r>";
                    dynamic whole = res.Duplicate;
                    whole.SetRange((int)cr.Start - 1, (int)res.End + 1);
                    whole.InsertXML(WrapFlatOpcIns(ins, fieldXml, rStyleId, fmt.CharStyleName));
                    return true;
                }
                if (wrappedCode != null && codeRangeObj != null) WriteCode((object)res.Document, codeRangeObj, wrappedCode, clearAllCaps: true);
                res.InsertXML(WrapFlatOpcIns(ins, runsXml, rStyleId, fmt.CharStyleName));
                return true;
            }
            catch (Exception e)
            {
                Log.Error("InsertXML for tracked citation failed; falling back to ordinary rewrite", e);
                return false;
            }
        }

        /// <summary>
        /// Group story writes so no story is revisited after another within one UndoRecord (revisiting main after editing
        /// footnotes/endnotes causes Word to drop the footnote/endnote undo entries on Undo(1)).
        /// </summary>
        static int StoryWriteRank(string story, string firstStory)
        {
            string first = firstStory ?? "main";
            if (story == first) return 0;
            if (story == "main") return 1;
            if (story == "fn") return 2;
            return 3;
        }

        /// <summary>
        /// The tracked changes of one field's range as [start, end, type], or null when there are none. Never asked of a
        /// whole story: each change costs Word real work (a manuscript under review held 352: 33 s from another process).
        ///
        /// Read by index up to Count, never with foreach: Word's enumerator over Revisions can cycle without end. A
        /// manuscript's bibliography held two formatting changes (Count 3) that the enumerator returned again and again,
        /// for the field's range and for the whole story alike, so a refresh froze Word for good. Item(i) walks from the
        /// start each time, which is cheap for the handful of changes in one field, and a time limit caps the rest.
        /// </summary>
        static List<int[]> RangeRevisions(object range)
        {
            try
            {
                dynamic revs = ((dynamic)range).Revisions;
                int n = (int)revs.Count;
                if (n == 0) return null;
                var list = new List<int[]>();
                var sw = System.Diagnostics.Stopwatch.StartNew();
                for (int i = 1; i <= n; i++)
                {
                    if (sw.ElapsedMilliseconds > RevisionBudgetMs)
                    {
                        RevisionReadsCut++;
                        Log.Write("tracked changes: read " + (i - 1) + " of " + n + " in one field before the time limit; using those");
                        break;
                    }
                    // Word can count a change it then cannot return (Item(3) of that bibliography's 3 came back empty)
                    try { dynamic r = revs.Item(i); dynamic rg = r.Range; list.Add(new[] { (int)rg.Start, (int)rg.End, (int)r.Type }); } catch { }
                }
                return list.Count == 0 ? null : list;
            }
            catch (Exception ex)
            {
                RevisionReadsCut++;
                Log.Write("tracked changes: failed reading revisions in one field: " + ex.Message);
                return null;
            }
        }

        /// <summary>Counts reads of a field's tracked changes that stopped early or failed: a scan that saw one cannot vouch for the document.</summary>
        static int RevisionReadsCut;

        /// <summary>Time limit for reading one field's tracked changes (each Item(i) cost Word about 130 ms in that manuscript).</summary>
        const int RevisionBudgetMs = 3000;

        /// <summary>
        /// The text of the range [rs, re) as it reads with every tracked change accepted: tracked deletions inside it are
        /// left out. contained = some tracked change lies wholly inside the range (for a field code: a tracked rewrite,
        /// never the user's insertion or deletion of the whole citation, which reaches past the code). wholeDeleted = the
        /// range is inside one deletion (a citation the user deleted with Track Changes on).
        /// </summary>
        static string FinalText(string text, int rs, int re, List<int[]> revs, out bool contained, out bool wholeDeleted)
        {
            contained = false; wholeDeleted = false;
            if (revs == null) return text;
            var cut = new List<int[]>();
            foreach (var r in revs)
            {
                int s = r[0], e = r[1], type = r[2];
                if (e <= rs || s >= re) continue;
                if (s >= rs && e <= re && IsTextRevision(type)) contained = true;
                if (type != wdRevisionDelete) continue;
                if (s <= rs && e >= re) { wholeDeleted = true; continue; }
                cut.Add(new[] { Math.Max(s, rs) - rs, Math.Min(e, re) - rs });
            }
            // offsets are cut by position, which needs one character per position (always so in a field code)
            if (cut.Count == 0 || text.Length != re - rs) return text;
            var sb = new StringBuilder();
            int at = 0;
            foreach (var c in cut.OrderBy(c => c[0]))
            {
                if (c[0] > at) sb.Append(text, at, c[0] - at);
                at = Math.Max(at, c[1]);
            }
            if (at < text.Length) sb.Append(text, at, text.Length - at);
            return sb.ToString();
        }

        // ---------------------------------------------------------------- tracked formatting in the bibliography
        //
        // Add-in versions before 2026-11-20 applied the bibliography's style and indents with Track Changes on (when
        // inserting it; before 2026-11-18 also when refreshing it). Word records that as a tracked formatting change on the
        // bibliography's paragraphs, and one such change makes Word's list of tracked changes loop without end: Revisions
        // enumerated forever (the refresh freeze worked around in RangeRevisions) and Office.js getTrackedChanges never
        // answers. Rewriting the formatting with tracking off does not remove the record, nor does deleting the field: the
        // change sits on a paragraph mark, often the last one, just after the field's end. Deleting that mark (and those
        // inside the result, which a rewrite of the result replaces) with tracking off does.

        // tracked formatting change on the bibliography's paragraphs (see BibliographyNeedsRebuild below).

        /// <summary>
        /// The whole paragraphs a field occupies, as [start, end]: from the start of the paragraph its code begins in to the
        /// end of the paragraph its result ends in, that paragraph's mark included. Null when other text shares them.
        /// </summary>
        static int[] FieldParagraphs(dynamic f)
        {
            int fs = (int)f.Code.Start - 1, fe = (int)f.Result.End + 1;
            dynamic r = f.Result.Duplicate;
            r.SetRange(fs, fs);
            int ps = (int)r.Paragraphs.Item(1).Range.Start;
            r.SetRange(fe, fe);
            int pe = (int)r.Paragraphs.Item(1).Range.End;
            if (pe <= fe) return null;
            r.SetRange(ps, fs);
            if (ps < fs && ((string)r.Text ?? "").Trim().Length > 0) return null;
            r.SetRange(fe, pe - 1);
            if (pe - 1 > fe && ((string)r.Text ?? "").Trim().Length > 0) return null;
            return new[] { ps, pe };
        }

        /// <summary>
        /// True when the bibliography's paragraphs hold tracked changes other than insertions and deletions (formatting:
        /// what the old add-in left), or tracked changes Word counts but cannot list (the looping list). A bibliography the
        /// user inserted with Track Changes on is one tracked insertion: left as it is.
        /// </summary>
        static bool BibliographyNeedsRebuild(dynamic f)
        {
            var span = FieldParagraphs(f);
            if (span == null) return false;
            dynamic r = f.Result.Duplicate;
            r.SetRange(span[0], span[1]);
            int n = (int)r.Revisions.Count;
            if (n == 0) return false;
            var revs = RangeRevisions((object)r);
            if (revs == null || revs.Count < n) return true;
            return revs.Any(x => x[2] != wdRevisionInsert && x[2] != wdRevisionDelete);
        }

        /// <summary>
        /// Rewrite bibliography field f so that no tracked formatting change on its paragraphs survives. Run inside
        /// Untracked. Setting the result replaces every paragraph mark inside it; the one mark left, just after the field's
        /// end, is deleted and inserted again. The field itself is kept (a field made anew can report the type it was made
        /// with, QUOTE, until the document is reopened, and a scan then passes over it).
        /// </summary>
        void RebuildBibliography(dynamic f, string code, object[] runs)
        {
            if (code != null) WriteCode((object)Doc, (object)f.Code, Wrap(code), clearAllCaps: true);
            SetResult((object)f, runs, isBibl: true);
            var span = FieldParagraphs(f);
            if (span == null) return;
            dynamic res = f.Result;
            dynamic r = res.Document.StoryRanges.Item((int)res.StoryType).Duplicate;
            int mark = span[1] - 1;
            // a story's final mark cannot be deleted: give the story a new last paragraph first
            if (span[1] >= (int)r.StoryLength) { r.SetRange(mark, span[1]); r.InsertParagraphAfter(); }
            r.SetRange(mark, mark + 1);
            r.Delete();               // the mark goes, and its tracked formatting with it (the text joins the next paragraph)
            r.SetRange(mark, mark);
            r.InsertParagraphAfter(); // and a new mark ends the bibliography again
            Log.Write("bibliography rewritten without the tracked formatting changes on its paragraphs");
        }

        /// <summary>A code an earlier tracked rewrite left as old + new: two field instructions in one code.</summary>
        static bool LooksDoubled(string code)
        {
            int i = code.IndexOf("ZOTERO_", StringComparison.Ordinal);
            return i >= 0 && code.IndexOf("ZOTERO_", i + 7, StringComparison.Ordinal) >= 0;
        }

        /// <summary>True when Word returned a Zotero JSON field code in all capitals (Font.AllCaps on the code range).</summary>
        static bool IsAllCapsCode(string code)
        {
            return !string.IsNullOrEmpty(code) && code.IndexOf('{') >= 0 && code.IndexOf('"') >= 0 && code == code.ToUpperInvariant();
        }

        /// <summary>
        /// Extract a field code's true mixed-case text from its WordOpenXML without modifying the document.
        /// Joins &lt;w:t&gt; and &lt;w:instrText&gt; inside &lt;w:body&gt; (skipping &lt;w:del&gt;). Returns null if unusable.
        /// </summary>
        static string ReadCodeFromXml(object codeRangeObj)
        {
            try
            {
                string xml = (string)((dynamic)codeRangeObj).WordOpenXML;
                if (string.IsNullOrEmpty(xml)) return null;
                var sb = new StringBuilder();
                int delDepth = 0;
                bool inBody = false, inText = false;
                using (var r = System.Xml.XmlReader.Create(new StringReader(xml)))
                {
                    while (r.Read())
                    {
                        if (r.NodeType == System.Xml.XmlNodeType.Element)
                        {
                            if (r.LocalName == "body") inBody = true;
                            else if (inBody && r.LocalName == "del" && !r.IsEmptyElement) delDepth++;
                            else if (inBody && delDepth == 0 && (r.LocalName == "t" || r.LocalName == "instrText") && !r.IsEmptyElement) inText = true;
                        }
                        else if (r.NodeType == System.Xml.XmlNodeType.EndElement)
                        {
                            if (r.LocalName == "body") break;
                            if (r.LocalName == "del" && delDepth > 0) delDepth--;
                            if (r.LocalName == "t" || r.LocalName == "instrText") inText = false;
                        }
                        else if (inText && (r.NodeType == System.Xml.XmlNodeType.Text || r.NodeType == System.Xml.XmlNodeType.SignificantWhitespace || r.NodeType == System.Xml.XmlNodeType.Whitespace))
                        {
                            sb.Append(r.Value);
                        }
                    }
                }
                string text = sb.ToString();
                return KindOf(text) != null ? text : null;
            }
            catch { return null; }
        }

        /// <summary>
        /// Read a field's code. When Word returns Zotero JSON in all capitals: inside a command's undo record (allowRepair),
        /// clear AllCaps on the code range untracked and re-read; outside one, read the true text from WordOpenXML without
        /// modifying the document (keeps doc.Saved and Undo/Redo untouched).
        /// </summary>
        static string ReadCode(object codeRangeObj, bool allowRepair)
        {
            dynamic cr = codeRangeObj;
            string code = (string)cr.Text;
            if (IsAllCapsCode(code) && KindOf(code) != null)
            {
                if (allowRepair)
                {
                    try
                    {
                        Untracked((object)cr.Document, () => { cr.Font.AllCaps = 0; });
                        code = (string)cr.Text;
                    }
                    catch { }
                }
                else
                {
                    string raw = ReadCodeFromXml(codeRangeObj);
                    if (raw != null) code = raw;
                }
            }
            return code;
        }

        /// <summary>Write a field's code; when clearAllCaps is set, turn Font.AllCaps off on the code range only (untracked) so JSON never reads in capitals.</summary>
        static void WriteCode(object docObj, object codeRangeObj, string wrapped, bool clearAllCaps = false)
        {
            dynamic cr = codeRangeObj;
            cr.Text = wrapped;
            if (clearAllCaps)
            {
                try { if ((int)cr.Font.AllCaps != 0) Untracked(docObj, () => { cr.Font.AllCaps = 0; }); } catch { }
            }
        }

        /// <summary>
        /// The Zotero fields of one story. Asking Word about tracked changes costs seconds in a document under review, and
        /// a plain scan runs on every popup click (citation labels), so a plain scan looks at them only for a code that an
        /// older tracked rewrite left reading as old + new (LooksDoubled). checkTracked (a refresh) asks every field for its
        /// own, to find damage that reads clean (Word does not always include the deleted half in Code.Text) and clean it.
        /// A citation the user deleted with Track Changes on needs neither: Word gives no code text for it (skipped).
        /// </summary>
        List<Entry> ScanStory(object storyRange, object fieldsObj, string story, Func<int, int> posOf, bool checkTracked)
        {
            bool checkBibl = _checkBibliography;
            if (checkTracked || checkBibl)
            {
                try { bool any = (int)((dynamic)storyRange).Revisions.Count > 0; checkTracked = checkTracked && any; checkBibl = checkBibl && any; } catch { }
            }
            if (checkTracked) _scanCheckedTracked = true;
            var list = new List<Entry>();
            int i = 0;
            // the enumerator walks the collection once; fields.Item(i) per field made a scan quadratic in the field count
            foreach (dynamic f in (dynamic)fieldsObj)
            {
                i++;
                // one call to pass over every other field (cross-references, captions, page numbers, a TOC: a thesis has
                // hundreds): a Zotero code starts with ADDIN, which Word types as wdFieldAddin. A field this add-in has just
                // made (NewField: a QUOTE field whose code is then replaced) keeps reporting wdFieldQuote until Word parses
                // its code again, so a read in the same edit (the refresh after an insert) must not skip it.
                try { int type = (int)f.Type; if (type != wdFieldAddin && type != wdFieldQuote) continue; } catch { }
                string code;
                dynamic cr;
                try { cr = f.Code; code = ReadCode((object)cr, allowRepair: _depth > 0); } catch { continue; }
                var kind = KindOf(code);
                if (kind == null) continue;
                bool tracked = false;
                bool resultTracked = false;
                string text = ""; int s = 0, e = 0;
                try
                {
                    int cs = (int)cr.Start;
                    dynamic res = f.Result;
                    int re = (int)res.End;
                    List<int[]> revs = null;
                    if (checkTracked || LooksDoubled(code))
                    {
                        // the whole field, field characters included, so a deletion of the whole citation is seen too
                        dynamic whole = ((dynamic)storyRange).Duplicate;
                        whole.SetRange(cs - 1, re + 1);
                        revs = RangeRevisions((object)whole);
                    }
                    if (revs != null)
                    {
                        // a citation the user deleted with Track Changes on is gone from the document as it will read: skip it
                        bool deleted;
                        code = FinalText(code, cs, (int)cr.End, revs, out tracked, out deleted);
                        if (deleted) continue;
                    }
                    text = (string)res.Text ?? ""; s = cs - 1;
                    e = re + 1;
                    // a renumbering an older tracked refresh left in the result ("16" deleted, "15" inserted) is flagged
                    // separately from code damage so frozen/kept fields do not rewrite their code on every refresh
                    if (revs != null) { bool c, w; text = FinalText(text, (int)res.Start, re, revs, out c, out w); resultTracked = c; }
                }
                catch { }
                // tracked formatting changes on the bibliography's paragraphs: flagged, so the refresh rewrites it, and the
                // rewrite rebuilds it without them (see BibliographyNeedsRebuild)
                if (kind == "bibl" && checkBibl && !resultTracked) { try { resultTracked = BibliographyNeedsRebuild(f); } catch { } }
                list.Add(new Entry { Story = story, Idx = i, Kind = kind, Code = code.Trim(), Text = text, Start = s, End = e, Pos = posOf(s), Tracked = tracked, ResultTracked = resultTracked });
            }
            return list;
        }

        /// <summary>
        /// A cheap change check for a cached field read (the popup's citation labels): the document and its field count per
        /// story (Word counts without the per-field calls of a full read). Same signature and no write by the add-in since
        /// (<see cref="Bridge.WriteCount"/>): the citations are as they were. "length" (where each story ends) also tells
        /// typing apart, for an insert that reuses the read made just before it (see <see cref="InsertField"/>).
        /// </summary>
        public Dictionary<string, object> Signature()
        {
            dynamic d = Doc;
            int fn = 0, en = 0, fnEnd = 0, enEnd = 0;
            try { if ((int)d.Footnotes.Count > 0) { dynamic s = d.StoryRanges.Item(wdFootnotesStory); fn = (int)s.Fields.Count; fnEnd = (int)s.End; } } catch { }
            try { if ((int)d.Endnotes.Count > 0) { dynamic s = d.StoryRanges.Item(wdEndnotesStory); en = (int)s.Fields.Count; enEnd = (int)s.End; } } catch { }
            return Json.Map("doc", (string)d.FullName, "fields", (int)d.Fields.Count + "|" + fn + "|" + en,
                "length", (int)d.Content.End + "|" + fnEnd + "|" + enEnd, "writes", Bridge.WriteCount);
        }

        /// <summary>The document is as it was when p.expect (a doc.signature) was taken. Never so while Track Changes is on: a
        /// tracked deletion changes neither a count nor a length.</summary>
        bool Unchanged(dynamic d, Dictionary<string, object> expect)
        {
            if (expect == null || (bool)d.TrackRevisions) return false;
            var now = Signature();
            return new[] { "doc", "fields", "length" }.All(k => (string)now[k] == Json.Str(expect, k)) && (int)now["writes"] == Json.Int(expect, "writes", -1);
        }

        /// <summary>The index of field f in its story, as doc.fields numbers them, or 0 when Word does not confirm it.</summary>
        int IndexOf(object fObj, string story)
        {
            try
            {
                dynamic d = Doc, code = ((dynamic)fObj).Code;
                int start = (int)code.Start;
                dynamic before = story == "main" ? d.Content : d.StoryRanges.Item(story == "fn" ? wdFootnotesStory : wdEndnotesStory);
                before.SetRange((int)before.Start, start - 1);
                dynamic fields = StoryFields(story);
                // a range that ends inside a table takes in the rest of its row, so the count can be past f: step back to it
                for (int i = Math.Min((int)before.Fields.Count + 1, (int)fields.Count); i > 0; i--)
                {
                    int at = (int)fields.Item(i).Code.Start;
                    if (at <= start) return at == start ? i : 0;
                }
            }
            catch { }
            return 0;
        }

        // ---------------------------------------------------------------- "fields checked for tracked damage" marker
        //
        // Asking Word about each field's tracked changes is most of a refresh in a document under review (each field's
        // Range.Revisions makes Word work out the changes in it). It only finds damage that add-in versions before
        // 2026-11-18 left when they rewrote a field with Track Changes on; this add-in rewrites fields untracked, so it
        // makes none. Once a refresh's scan finds every field clean, a document variable records it and later refreshes
        // skip the per-field lookups. A code that reads doubled (the common damage) is still looked at on every scan.

        const string TrackCheckedVar = "ZincFieldsTrackChecked";
        bool _scanCheckedTracked;
        bool _checkBibliography;

        static bool IsTrackChecked(dynamic d)
        {
            try { return (string)d.Variables.Item(TrackCheckedVar).Value == "1"; } catch { return false; }
        }

        static void MarkTrackChecked(dynamic d)
        {
            try { d.Variables.Add(TrackCheckedVar, "1"); }
            catch (Exception e) { Log.Error("could not record the tracked-changes check", e); }
        }

        /// <summary>
        /// All Zotero fields in document order (main text, footnotes, endnotes). checkTracked: see <see cref="ScanStory"/>;
        /// skipped in a document already found clean (<see cref="TrackCheckedVar"/>).
        /// </summary>
        public object Fields(bool checkTracked = false)
        {
            dynamic d = Doc;
            // the bibliography is looked at on every refresh, even in a document already found clean: the marker covers
            // damage in field codes, and a document marked before this check existed can still hold the formatting changes
            _checkBibliography = checkTracked;
            // In Draft view (_layoutPaused), Word exposes deleted fields' Code.Text instead of returning empty, so keep
            // checkTracked on to filter out whole-deleted citations even when the document was previously marked clean.
            if (checkTracked && !_layoutPaused && IsTrackChecked(d)) checkTracked = false;
            _scanCheckedTracked = false;
            int cut = RevisionReadsCut;
            var all = ScanStory((object)d.Content, (object)d.Fields, "main", p => p, checkTracked);
            foreach (var pair in new[] { Tuple.Create("fn", wdFootnotesStory), Tuple.Create("en", wdEndnotesStory) })
            {
                dynamic sr;
                try { sr = d.StoryRanges.Item(pair.Item2); } catch { continue; }
                int cnt;
                try { cnt = (int)sr.Fields.Count; } catch { continue; }
                if (cnt == 0) continue;
                var found = ScanStory((object)sr, (object)sr.Fields, pair.Item1, p => p, checkTracked);
                if (found.Count == 0) continue;
                // map each note field to the position of its reference mark in the main text
                var notes = new List<int[]>(); // start, end, refStart
                dynamic coll = pair.Item1 == "fn" ? d.Footnotes : d.Endnotes;
                // the enumerator walks the notes once; coll.Item(i) walks from the first note every time (quadratic in the notes)
                foreach (dynamic nt in coll) { dynamic nr = nt.Range; notes.Add(new[] { (int)nr.Start, (int)nr.End, (int)nt.Reference.Start }); }
                foreach (var e in found)
                {
                    var slot = FieldOrder.Place(false, e.Start, notes);
                    e.Note = slot.Note; e.Pos = slot.Pos; e.Rank = slot.Rank;
                }
                all.AddRange(found);
            }
            foreach (var e in all) if (e.Story == "main") { var slot = FieldOrder.Place(true, e.Start, null); e.Pos = slot.Pos; e.Rank = slot.Rank; }
            // every field looked at and none damaged: later refreshes need not ask again (a document with no tracked
            // changes at all was not looked at, needs no lookups anyway, and is left unmarked)
            if (checkTracked && _scanCheckedTracked && RevisionReadsCut == cut && !all.Any(e => e.Tracked || e.ResultTracked)) MarkTrackChecked(d);
            return FieldOrder.Sort(all, e => e.Pos, e => e.Rank).Select(e => Json.Map("story", e.Story, "idx", e.Idx, "kind", e.Kind, "code", e.Code, "text", e.Text, "start", e.Start, "end", e.End, "note", e.Note, "tracked", e.Tracked, "resultTracked", e.ResultTracked)).ToList();
        }

        dynamic StoryFields(string story)
        {
            dynamic d = Doc;
            if (story == "main") return d.Fields;
            return d.StoryRanges.Item(story == "fn" ? wdFootnotesStory : wdEndnotesStory).Fields;
        }

        dynamic FieldByRef(Dictionary<string, object> r)
        {
            string kind, existingCode;
            object codeRange;
            return FieldByRef(r, out kind, out codeRange, out existingCode);
        }

        dynamic FieldByRef(Dictionary<string, object> r, out string kind, out object codeRange, out string existingCode)
        {
            dynamic fields = StoryFields(Json.Str(r, "story", "main"));
            int idx = Json.Int(r, "idx");
            // no Fields.Count first (Word walks the story to count): Item throws for an index past the end just as well
            object f = null;
            if (idx >= 1) { try { f = (object)fields.Item(idx); } catch { } }
            return CheckField(f, r, out kind, out codeRange, out existingCode, allowRepair: _depth > 0);
        }

        /// <summary>f is the field r names (same kind, same citationID), or the document changed under the sidebar: throw.</summary>
        static dynamic CheckField(object fObj, Dictionary<string, object> r)
        {
            string kind, existingCode;
            object codeRange;
            return CheckField(fObj, r, out kind, out codeRange, out existingCode, allowRepair: false);
        }

        static dynamic CheckField(object fObj, Dictionary<string, object> r, out string kind, out object codeRange, out string existingCode, bool allowRepair = false)
        {
            if (fObj == null) throw new InvalidOperationException("The document changed: field " + Json.Int(r, "idx") + " no longer exists. Refresh and try again.");
            dynamic f = fObj;
            dynamic cr = f.Code;
            codeRange = (object)cr;
            existingCode = ReadCode(codeRange, allowRepair);
            kind = KindOf(existingCode);
            string expectKind = Json.Str(r, "kind");
            string cid = Json.Str(r, "cid");
            if (kind == null || (expectKind != null && kind != expectKind) || (cid != null && existingCode.IndexOf("\"" + cid + "\"", StringComparison.Ordinal) < 0))
                throw new InvalidOperationException("The document changed under the sidebar. Refresh and try again.");
            return f;
        }

        struct RunSpan
        {
            public string Text;
            public int Offset;
            public byte Flags;
        }

        /// <summary>The text of runs = [{t, i, b, sup, sub, sc, uld}], with one span per run; it may contain \r for paragraphs.
        /// styled: the runs with any effect. oneStyle: every character has the same effects, flags.</summary>
        static string ParseRuns(object[] runs, out List<RunSpan> spans, out int styled, out bool oneStyle, out byte flags0)
        {
            var sb = new StringBuilder();
            spans = new List<RunSpan>(runs.Length);
            int styledCount = 0;
            int nonEmptyCount = 0;
            byte uniformFlags = 0;
            bool uniform = true;
            int off = 0;
            foreach (var o in runs)
            {
                var run = Json.Obj(o);
                string t = Json.Str(run, "t", "").Replace("\r\n", "\r").Replace('\n', '\r');
                byte flags = 0;
                if (Json.Int(run, "i") == 1) flags |= FlagItalic;
                if (Json.Int(run, "b") == 1) flags |= FlagBold;
                if (Json.Int(run, "sup") == 1) flags |= FlagSup;
                if (Json.Int(run, "sub") == 1) flags |= FlagSub;
                if (Json.Int(run, "sc") == 1) flags |= FlagSmallCaps;
                if (Json.Int(run, "uld") == 1) flags |= FlagUnderlineDash;
                if (t.Length > 0)
                {
                    if (nonEmptyCount == 0) uniformFlags = flags;
                    else if (flags != uniformFlags) uniform = false;
                    nonEmptyCount++;
                    if (flags != 0) styledCount++;
                }
                spans.Add(new RunSpan { Text = t, Offset = off, Flags = flags });
                sb.Append(t);
                off += t.Length;
            }
            styled = styledCount; oneStyle = styledCount == 0 || uniform; flags0 = uniformFlags;
            return sb.ToString();
        }

        /// <summary>Set the visible result of a field (runs: see <see cref="ParseRuns"/>).</summary>
        void SetResult(object fObj, object[] runs, bool isBibl = false)
        {
            List<RunSpan> spans; int styledCount; bool oneStyle; byte uniformFlags;
            string text = ParseRuns(runs, out spans, out styledCount, out oneStyle, out uniformFlags);

            // Fetch f.Result once: setting res.Text resizes res in place to the new text.
            dynamic f = fObj;
            dynamic res = f.Result;

            // Plain text or one uniform style covering the whole result (e.g. Nature/AMA superscript, or delayed dashed underline):
            // apply directly to res.Font with no res.Start, res.Duplicate or SetRange calls.
            if (oneStyle)
            {
                res.Text = text;
                ApplyUniformFont((object)res.Font, uniformFlags);
                return;
            }

            // Many styled runs (bibliographies, long rich citations): write once via RTF + Range.InsertFile, as Zotero does,
            // collapsing hundreds of SetRange/Font COM writes into one Word import. Only used when Track Changes is off
            // (the Word 2013+ two-space dance deletes a helper space and trailing \r, which must not become tracked deletions),
            // and only for bibliographies (whose paragraph formatting ApplyBibliographyFormat resets) or single-paragraph fields.
            if (styledCount >= RtfRunThreshold && (isBibl || text.IndexOf('\r') < 0))
            {
                bool tracked = false;
                try { tracked = (bool)res.Document.TrackRevisions; } catch { tracked = true; }
                if (!tracked)
                {
                    try
                    {
                        SetResultRtf(fObj, (object)res, text, spans);
                        return;
                    }
                    catch (Exception e)
                    {
                        Log.Error("RTF SetResult failed; falling back to per-run formatting", e);
                        res = f.Result;
                    }
                }
            }

            SetResultRuns((object)res, text, spans);
        }

        /// <summary>The whole range already has exactly the effects in flags (Word answers wdUndefined for a mixed one).</summary>
        static bool FontIs(object fontObj, byte flags)
        {
            dynamic font = fontObj;
            Func<int, byte, bool> same = (v, flag) => (flags & flag) != 0 ? v == -1 || v == 1 : v == 0;
            return same((int)font.Italic, FlagItalic) && same((int)font.Bold, FlagBold) && same((int)font.Superscript, FlagSup)
                && same((int)font.Subscript, FlagSub) && same((int)font.SmallCaps, FlagSmallCaps)
                && (int)font.Underline == ((flags & FlagUnderlineDash) != 0 ? wdUnderlineDash : wdUnderlineNone);
        }

        /// <summary>
        /// Match the six character effects on font to flags, reading each property first and writing only when it differs.
        /// In Word a Font property write dirties layout and appends to the undo record, while a read does neither (returns 0
        /// for off, -1 or 1 for on, wdUnderlineDash = 7 for dashed underline, or 9999999 / wdUndefined for mixed).
        /// </summary>
        static void ApplyUniformFont(object fontObj, byte flags)
        {
            dynamic font = fontObj;
            bool wantI = (flags & FlagItalic) != 0;
            bool wantB = (flags & FlagBold) != 0;
            bool wantSup = (flags & FlagSup) != 0;
            bool wantSub = (flags & FlagSub) != 0;
            bool wantSc = (flags & FlagSmallCaps) != 0;
            bool wantUld = (flags & FlagUnderlineDash) != 0;

            if (!wantI && (int)font.Italic != 0) font.Italic = 0;
            if (!wantB && (int)font.Bold != 0) font.Bold = 0;
            if (!wantSup && (int)font.Superscript != 0) font.Superscript = 0;
            if (!wantSub && (int)font.Subscript != 0) font.Subscript = 0;
            if (!wantSc && (int)font.SmallCaps != 0) font.SmallCaps = 0;
            if (!wantUld && (int)font.Underline != wdUnderlineNone) font.Underline = wdUnderlineNone;

            if (wantI) { int v = (int)font.Italic; if (v != -1 && v != 1) font.Italic = 1; }
            if (wantB) { int v = (int)font.Bold; if (v != -1 && v != 1) font.Bold = 1; }
            if (wantSup) { int v = (int)font.Superscript; if (v != -1 && v != 1) font.Superscript = 1; }
            if (wantSub) { int v = (int)font.Subscript; if (v != -1 && v != 1) font.Subscript = 1; }
            if (wantSc) { int v = (int)font.SmallCaps; if (v != -1 && v != 1) font.SmallCaps = 1; }
            if (wantUld && (int)font.Underline != wdUnderlineDash) font.Underline = wdUnderlineDash;
        }

        /// <summary>Per-run character formatting path (used for small rich citations and as fallback if RTF import fails).</summary>
        static void SetResultRuns(object resObj, string text, List<RunSpan> spans)
        {
            dynamic res = resObj;
            res.Text = text;
            ApplyUniformFont((object)res.Font, 0);
            int start = (int)res.Start;
            dynamic r = null;
            for (int k = 0; k < spans.Count; k++)
            {
                var sp = spans[k];
                if (sp.Text.Length == 0 || sp.Flags == 0) continue;
                if (r == null) r = res.Duplicate;
                r.SetRange(start + sp.Offset, start + sp.Offset + sp.Text.Length);
                // Range exposes Italic and Bold directly, avoiding an extra r.Font COM call for italic/bold-only runs.
                if ((sp.Flags & (FlagSup | FlagSub | FlagSmallCaps | FlagUnderlineDash)) == 0)
                {
                    if ((sp.Flags & FlagItalic) != 0) r.Italic = 1;
                    if ((sp.Flags & FlagBold) != 0) r.Bold = 1;
                }
                else
                {
                    dynamic rf = r.Font;
                    if ((sp.Flags & FlagItalic) != 0) rf.Italic = 1;
                    if ((sp.Flags & FlagBold) != 0) rf.Bold = 1;
                    if ((sp.Flags & FlagSup) != 0) rf.Superscript = 1;
                    if ((sp.Flags & FlagSub) != 0) rf.Subscript = 1;
                    if ((sp.Flags & FlagSmallCaps) != 0) rf.SmallCaps = 1;
                    if ((sp.Flags & FlagUnderlineDash) != 0) rf.Underline = wdUnderlineDash;
                }
            }
        }

        // ---------------------------------------------------------------- single-shot RTF insert (Zotero field.cpp / utilities.cpp)

        string _rtfTempPath;
        int _wordVersion;

        int WordVersion()
        {
            if (_wordVersion > 0) return _wordVersion;
            try
            {
                string v = (string)_app.Version;
                int dot = v.IndexOf('.');
                int maj;
                if (int.TryParse(dot > 0 ? v.Substring(0, dot) : v, out maj) && maj > 0) { _wordVersion = maj; return maj; }
            }
            catch { }
            return 16;
        }

        static float GetRangeFontSize(object rangeObj)
        {
            // Word returns wdUndefined (9999999) for mixed sizes AND for uniform ranges over ~50 paragraphs;
            // fall back to the first character and then its style (see Zotero's field.cpp:getRangeFontSize).
            try
            {
                dynamic range = rangeObj;
                float sz = Convert.ToSingle(range.Font.Size);
                if (sz != wdUndefined) return sz;
                dynamic first = range.Duplicate;
                first.Collapse(1);  // wdCollapseStart
                first.MoveEnd(1, 1); // wdCharacter, 1
                sz = Convert.ToSingle(first.Font.Size);
                if (sz != wdUndefined) return sz;
                dynamic st = first.Style;
                if (st != null) sz = Convert.ToSingle(st.Font.Size);
                return sz;
            }
            catch { return wdUndefined; }
        }

        static string GetRangeFontName(object rangeObj)
        {
            try
            {
                dynamic range = rangeObj;
                string name = (string)range.Font.Name;
                if (!string.IsNullOrEmpty(name)) return name;
                dynamic first = range.Duplicate;
                first.Collapse(1);
                first.MoveEnd(1, 1);
                name = (string)first.Font.Name;
                if (!string.IsNullOrEmpty(name)) return name;
                dynamic st = range.Style;
                if (st != null) name = (string)st.Font.Name;
                return name;
            }
            catch { return null; }
        }

        static string BuildRtf(List<RunSpan> spans)
        {
            var sb = new StringBuilder();
            sb.Append("{\\rtf1\\ansi\\uc1\\plain\\ulnone ");
            for (int k = 0; k < spans.Count; k++)
            {
                var sp = spans[k];
                if (sp.Text.Length == 0) continue;
                if (sp.Flags != 0)
                {
                    sb.Append('{');
                    if ((sp.Flags & FlagItalic) != 0) sb.Append("\\i");
                    if ((sp.Flags & FlagBold) != 0) sb.Append("\\b");
                    if ((sp.Flags & FlagSup) != 0) sb.Append("\\super");
                    if ((sp.Flags & FlagSub) != 0) sb.Append("\\sub");
                    if ((sp.Flags & FlagSmallCaps) != 0) sb.Append("\\scaps");
                    if ((sp.Flags & FlagUnderlineDash) != 0) sb.Append("\\uldash");
                    sb.Append(' ');
                    AppendRtfText(sb, sp.Text);
                    sb.Append('}');
                }
                else
                {
                    AppendRtfText(sb, sp.Text);
                }
            }
            sb.Append('}');
            return sb.ToString();
        }

        static void AppendRtfText(StringBuilder sb, string s)
        {
            for (int i = 0; i < s.Length; i++)
            {
                char c = s[i];
                if (c == '\\') sb.Append("\\\\");
                else if (c == '{') sb.Append("\\{");
                else if (c == '}') sb.Append("\\}");
                else if (c == '\r') sb.Append("\\par ");
                else if (c == '\t') sb.Append("\\tab ");
                else if (c == '\v') sb.Append("\\line ");
                else if (c > 127)
                {
                    // RTF \u takes a signed 16-bit UTF-16 code unit; '?' is the single ANSI fallback skipped under \uc1.
                    sb.Append("\\u");
                    sb.Append(unchecked((short)c));
                    sb.Append('?');
                }
                else if (c >= 32 && c < 127) sb.Append(c);
            }
        }

        string WriteTempRtf(string rtf)
        {
            if (string.IsNullOrEmpty(_rtfTempPath))
                _rtfTempPath = Path.Combine(Path.GetTempPath(), "zinc-rtf-" + Guid.NewGuid().ToString("N") + ".rtf");
            byte[] bytes = Encoding.ASCII.GetBytes(rtf);
            using (var fs = new FileStream(_rtfTempPath, FileMode.Create, FileAccess.Write, FileShare.Read))
                fs.Write(bytes, 0, bytes.Length);
            try { File.SetAttributes(_rtfTempPath, FileAttributes.Temporary); } catch { }
            return _rtfTempPath;
        }

        void DeleteTempRtf()
        {
            if (string.IsNullOrEmpty(_rtfTempPath)) return;
            string p = _rtfTempPath;
            _rtfTempPath = null;
            try { if (File.Exists(p)) File.Delete(p); } catch { }
        }

        static void InsertRtfFile(object range, string path)
        {
            // InvokeMember without ParameterModifier passes by-value VARIANTs (VT_BSTR, DISP_E_PARAMNOTFOUND, 3x VARIANT_FALSE),
            // avoiding VT_BYREF on ConfirmConversions which triggers Word's Convert File dialog after the June 2026 update
            // (see Zotero's utilities.cpp:115-148).
            range.GetType().InvokeMember(
                "InsertFile",
                BindingFlags.InvokeMethod,
                null,
                range,
                new object[] { path, Missing.Value, false, false, false });
        }

        void SetResultRtf(object fObj, object resObj, string text, List<RunSpan> spans)
        {
            dynamic f = fObj;
            dynamic res = resObj;
            string fontName = GetRangeFontName(resObj);
            float fontSize = GetRangeFontSize(resObj);
            string path = WriteTempRtf(BuildRtf(spans));
            try
            {
                if (WordVersion() >= 15)
                {
                    // Word 2013+: InsertFile on an empty field result places text outside the field. Writing two spaces,
                    // importing over the first, and removing the second keeps everything inside the field result.
                    res.Text = "  ";
                    dynamic toDelete = res.Duplicate;
                    toDelete.Collapse(0); // wdCollapseEnd
                    dynamic ins = res.Duplicate;
                    ins.MoveEnd(1, -1);   // wdCharacter, -1
                    InsertRtfFile((object)ins, path);
                    toDelete.MoveStart(1, -1);
                    toDelete.Text = "";
                }
                else
                {
                    res.Text = "";
                    InsertRtfFile((object)res, path);
                }

                res = f.Result;
                int curLen = (int)res.End - (int)res.Start;
                // Trim the trailing paragraph mark Word's InsertFile appends, when it adds one character beyond text.
                if (curLen == text.Length + 1)
                {
                    dynamic tail = res.Duplicate;
                    tail.Collapse(0);
                    tail.MoveStart(1, -1);
                    if ((string)tail.Text == "\r")
                    {
                        tail.Text = "";
                        res = f.Result;
                        curLen = (int)res.End - (int)res.Start;
                    }
                }
                if (curLen != text.Length)
                    throw new InvalidOperationException("RTF insert length mismatch (" + curLen + " != " + text.Length + ")");

                // Restore font name/size so Word does not leave RTF's default Times New Roman 12pt on the field,
                // and ensure any previous delayed dashed underline is cleared when none of the written runs asks for it.
                dynamic rf = res.Font;
                if (!string.IsNullOrEmpty(fontName)) rf.Name = fontName;
                if (fontSize > 0 && fontSize != wdUndefined) rf.Size = fontSize;
                if (!spans.Any(s => (s.Flags & FlagUnderlineDash) != 0) && (int)rf.Underline != wdUnderlineNone)
                    rf.Underline = wdUnderlineNone;
            }
            finally
            {
                // Inside a batch, reuse the temp file until End(); outside a batch, remove it right away.
                if (_depth == 0) DeleteTempRtf();
            }
        }

        static string Wrap(string code) { return " " + code.Trim() + " "; }

        /// <summary>
        /// Insert a citation (kind item) or bibliography (kind bibl). Default: at the cursor. p.placement = inline | footnote |
        /// endnote puts a citation into a new note. p.after = {story, idx} inserts the citation directly after that field
        /// instead (same story, nothing in between), which is how a citation is split into several.
        /// p.expect = the doc.signature from before the caller read the fields: when the document still matches it, the answer
        /// names the new field's place (idx, and note for a new note), so the caller need not read every field again.
        /// </summary>
        public object InsertField(Dictionary<string, object> p)
        {
            EnsureTrackingUnlocked();
            dynamic d = Doc;
            string kind = Json.Str(p, "kind", "item");
            string code = Json.Str(p, "code");
            if (KindOf(code ?? "") != kind) throw new ArgumentException("code does not match kind " + kind);
            string placement = Json.Str(p, "placement", "inline");
            var after = Json.Obj(Json.Get(p, "after"));
            var runs = Json.Arr(Json.Get(p, "runs"));
            if (runs.Length == 0) runs = new object[] { Json.Map("t", Json.Str(p, "text", "")) };
            if (after != null)
            {
                if (kind != "item") throw new ArgumentException("only citations can be inserted after another field");
                string afterStory = Json.Str(after, "story", "main");
                bool asRead = Unchanged(d, Json.Obj(Json.Get(p, "expect")));
                dynamic prev = FieldByRef(after);
                int pos = (int)prev.Result.End + 1;   // just past the closing field mark
                // from the field's own range, so the position is in its story (a story range is only the first of linked stories)
                dynamic at = prev.Result.Duplicate;
                at.SetRange(pos, pos);
                dynamic added = NewField((object)at, code, runs);
                if (_depth > 0 && _batchStory == null) _batchStory = afterStory;
                int place = asRead ? IndexOf((object)added, afterStory) : 0;
                return place > 0 ? Json.Map("ok", true, "story", afterStory, "idx", place) : Json.Map("ok", true, "story", afterStory);
            }
            bool footnote = placement == "footnote", endnote = placement == "endnote";
            bool unchanged = Unchanged(d, Json.Obj(Json.Get(p, "expect")));
            int note = 0;
            var atObj = Json.Obj(Json.Get(p, "at"));
            dynamic sel = null;
            dynamic range;
            int storyType;
            if (atObj != null)
            {
                // an explicit position in the main text (see Locate): the user's cursor is left where it is
                int atPos = Json.Int(atObj, "pos", -1);
                if (atPos < 0 || atPos > (int)d.Content.End) throw new ArgumentException("the insert position is outside the document");
                range = d.Range(atPos, atPos);
                storyType = wdMainTextStory;
            }
            else
            {
                sel = Sel;
                storyType = (int)sel.StoryType;
                if (storyType != wdMainTextStory && storyType != wdFootnotesStory && storyType != wdEndnotesStory)
                    throw new InvalidOperationException("Move the cursor to the document body, a footnote, or an endnote before inserting a citation or bibliography.");
                range = sel.Range;
            }
            // collapse before checking whether the insertion point lies inside a field (a selection can start outside and end inside)
            range.Collapse(0);
            if ((bool)range.Information(wdInFieldResult) || (bool)range.Information(wdInFieldCode))
            {
                // never nest: continue after the field the cursor is in
                int afterPos = FieldEndAround(d, storyType, (int)range.Start);
                // d.Range(pos, pos) is always in the main text, even when the position belongs to a note.
                if (afterPos >= 0) { range = range.Duplicate; range.SetRange(afterPos, afterPos); }
            }
            if (kind == "bibl")
            {
                range.InsertParagraphAfter();
                range.Collapse(0);
            }
            else
            {
                if ((footnote || endnote) && storyType == wdMainTextStory)
                {
                    dynamic nt = footnote ? d.Footnotes.Add(range) : d.Endnotes.Add(range);
                    note = (int)nt.Index;
                    range = nt.Range;
                    range.Collapse(1);
                }
            }
            dynamic f = NewField((object)range, code, runs, isBibl: kind == "bibl");
            // the bibliography's style and indents are our formatting, not the user's edit: applied with Track Changes on,
            // Word records them as tracked formatting changes, and one of those in a bibliography makes Word's list of
            // tracked changes loop without end (a refresh froze; Office.js never answers getTrackedChanges). The new
            // bibliography itself stays a tracked insertion.
            if (kind == "bibl") Untracked((object)d, () => ApplyBibliographyFormat((object)d, (object)f, Json.Obj(Json.Get(p, "format"))));
            int endPos = (int)f.Result.End + 1;
            if (kind == "bibl")
            {
                try { dynamic nx = f.Result.Duplicate; nx.SetRange(endPos, endPos + 1); if ((string)nx.Text != "\r") { nx.SetRange(endPos, endPos); nx.InsertParagraphAfter(); } } catch { }
            }
            int st = storyType;
            string story = st == wdMainTextStory ? (footnote ? "fn" : (endnote ? "en" : "main")) : (st == wdFootnotesStory ? "fn" : "en");
            if (_depth > 0 && _batchStory == null) _batchStory = story;
            if (sel != null && st == wdMainTextStory && !footnote && !endnote) { try { sel.SetRange(endPos, endPos); } catch { } }
            // in a note that was already there the note's number is not at hand: the caller reads the fields
            int idx = unchanged && (story == "main" || note > 0) ? IndexOf((object)f, story) : 0;
            return idx > 0 ? Json.Map("ok", true, "story", story, "idx", idx, "note", note) : Json.Map("ok", true, "story", story);
        }

        /// <summary>Create a Zotero field at a collapsed range: QUOTE field, its code replaced, the result set to the runs.</summary>
        dynamic NewField(object rangeObj, string code, object[] runs, bool isBibl = false)
        {
            dynamic range = rangeObj;
            dynamic f = range.Fields.Add(range, wdFieldEmpty, "QUOTE \"x\"", false);
            WriteCode((object)Doc, (object)f.Code, Wrap(code), clearAllCaps: true);
            SetResult((object)f, runs, isBibl: isBibl);
            return f;
        }

        /// <summary>
        /// Move a citation to another place: inline text, a footnote or an endnote (what Zotero does when the note type or
        /// the style class changes). A new field with the same code and the same visible text is created where the field, or the note's reference mark,
        /// was, and only then the old one is deleted (with its whole note when the note holds nothing else). A citation in a
        /// note that has other text is the user's own footnote text: it stays, and the answer says kept. Out of a note the new
        /// field goes just AFTER the reference mark: the sidebar converts last first, so each citation of one note lands in
        /// front of the ones already moved and they keep their order. The caller refreshes afterwards.
        /// p = {ref:{story,idx,kind,cid}, target: inline|footnote|endnote, code?}.
        /// </summary>
        public object ConvertField(Dictionary<string, object> p)
        {
            dynamic d = Doc;
            if (TrackingLocked(d)) throw new InvalidOperationException(TrackingLockedMessage);
            var r = Json.Obj(Json.Get(p, "ref"));
            string target = Json.Str(p, "target");
            if (target != "inline" && target != "footnote" && target != "endnote") throw new ArgumentException("target must be inline, footnote or endnote");
            string fromStory = Json.Str(r, "story", "main");
            string kind, existingCode;
            object codeRangeObj;
            dynamic f = FieldByRef(r, out kind, out codeRangeObj, out existingCode);
            dynamic codeRange = codeRangeObj;
            string code = Json.Str(p, "code") ?? existingCode.Trim();
            if (KindOf(code) != "item") throw new ArgumentException("only citations can be converted");
            string now = fromStory == "main" ? "inline" : (fromStory == "fn" ? "footnote" : "endnote");
            string targetStory = target == "inline" ? "main" : (target == "footnote" ? "fn" : "en");
            if (now == target) return Json.Map("ok", true, "story", fromStory);
            dynamic res = f.Result;
            string text = "";
            try { text = (string)res.Text ?? ""; } catch { }
            int fStart = (int)codeRange.Start - 1;
            int anchor;
            dynamic note = null;
            bool wholeNote = false;
            if (fromStory == "main") anchor = fStart;
            else
            {
                // the note this field sits in, and where its reference mark is in the main text:
                // res.Footnotes.Item(1) / res.Endnotes.Item(1) resolves the containing note in O(1) (Zotero's field.cpp:631-644),
                // avoiding an O(N^2) Coll.Item(i) scan per citation on note -> inline style switches.
                anchor = -1;
                try
                {
                    dynamic nt = (fromStory == "fn" ? res.Footnotes : res.Endnotes).Item(1);
                    dynamic nr = nt.Range;
                    int ns = (int)nr.Start, ne = (int)nr.End;
                    if (fStart >= ns - 1 && fStart <= ne) { note = nt; anchor = (int)nt.Reference.End; }
                }
                catch { }
                if (anchor < 0)
                {
                    dynamic coll = fromStory == "fn" ? d.Footnotes : d.Endnotes;
                    foreach (dynamic nt in coll)
                    {
                        dynamic nr = nt.Range;
                        int ns = (int)nr.Start, ne = (int)nr.End;
                        if (fStart >= ns - 1 && fStart <= ne) { note = nt; anchor = (int)nt.Reference.End; break; }
                    }
                }
                if (anchor < 0) throw new InvalidOperationException("Could not find the note this citation is in.");
                int citations = CitationsAlone((object)note.Range);
                if (citations < 0) return Json.Map("ok", true, "story", fromStory, "kept", true);
                wholeNote = citations <= 1;   // the note goes with its last citation
            }
            // the replacement is created first and the original removed only once it exists, so a failure here never loses the citation
            dynamic range = d.Range(anchor, anchor);
            dynamic newNote = null;
            try
            {
                if (target != "inline")
                {
                    newNote = target == "footnote" ? d.Footnotes.Add(range) : d.Endnotes.Add(range);
                    range = newNote.Range;
                    range.Collapse(1);
                }
                NewField((object)range, code, new object[] { Json.Map("t", text) });
            }
            catch
            {
                // undo the half-made replacement; the original is still untouched
                try { if (newNote != null) newNote.Delete(); } catch { }
                throw;
            }
            if (fromStory != "main" && wholeNote) note.Delete(); else f.Delete();
            return Json.Map("ok", true, "story", targetStory);
        }

        /// <summary>
        /// How many Zotero citations a note holds when it holds nothing else (white space aside), or -1 when it has anything
        /// of the user's: text, punctuation, another field.
        /// </summary>
        static int CitationsAlone(object noteRange)
        {
            dynamic note = noteRange;
            dynamic gap = note.Duplicate;
            int at = (int)note.Start, end = (int)note.End, citations = 0;
            foreach (dynamic f in note.Fields)
            {
                dynamic code = f.Code;
                if (KindOf((string)code.Text) != "item") continue;   // any other field stays in the text that is checked
                int start = (int)code.Start - 1;
                if (start > at) { gap.SetRange(at, start); if (!IsBlank((string)gap.Text)) return -1; }
                at = (int)f.Result.End + 1;
                citations++;
            }
            if (end > at) { gap.SetRange(at, end); if (!IsBlank((string)gap.Text)) return -1; }
            return citations;
        }

        /// <summary>White space, Word's note reference mark (2) and zero-width spaces only.</summary>
        static bool IsBlank(string s)
        {
            return s == null || s.All(c => char.IsWhiteSpace(c) || c == '\u0002' || c == '\u200B' || c == '\uFEFF');
        }

        /// <summary>The whole story the selection is in. Word's Selection has no StoryRange property.</summary>
        static object StoryOf(object selection)
        {
            dynamic sel = selection;
            dynamic story = sel.Range.Duplicate;
            story.WholeStory();
            return story;
        }

        /// <summary>Position just after the field that position pos is strictly inside of, or -1. Directly before or after
        /// a field is outside it: that is where the user put the cursor (Word's "in a field code" is true at the start).</summary>
        int FieldEndAround(dynamic d, int storyType, int pos)
        {
            try
            {
                dynamic story = storyType == wdMainTextStory ? d.Content : StoryOf((object)Sel);
                dynamic before = story.Duplicate; before.SetRange(story.Start, pos);
                int count = (int)story.Fields.Count;
                int idx = Math.Min((int)before.Fields.Count + 1, count);
                // a range ending in a table takes in the rest of its row, so before.Fields.Count can overshoot: step back
                for (int i = Math.Min(count, idx + 1); i >= 1; i--)
                {
                    dynamic f = story.Fields.Item(i);
                    int s = (int)f.Code.Start - 1, e = (int)f.Result.End + 1;
                    if (pos > s && pos < e) return e;
                    if (e <= pos && i < idx - 1) break;
                }
            }
            catch { }
            return -1;
        }

        /// <summary>Rewrite an existing field's code and/or result. Never tracked (see Untracked): with Track Changes on, a
        /// tracked rewrite would leave the old JSON in the document as a deletion, and an untracked one also cleans up a code
        /// an earlier tracked rewrite left as old + new.</summary>
        public object SetField(Dictionary<string, object> p)
        {
            dynamic d = Doc;
            if (TrackingLocked(d)) throw new InvalidOperationException(TrackingLockedMessage);
            string kind, existingCode;
            object codeRange;
            dynamic f = FieldByRef(Json.Obj(Json.Get(p, "ref")), out kind, out codeRange, out existingCode);
            string code = Json.Str(p, "code");
            if (code != null && KindOf(code) == null) throw new ArgumentException("not a Zotero field code");
            Untracked((object)d, () => WriteField((object)d, (object)f, p, kind, codeRange, existingCode, storyHasRevs: true));
            return Json.Map("ok", true);
        }

        sealed class FieldWrite
        {
            public string Story;
            public object Field;
            public object CodeRange;
            public string ExistingCode;
            public string Kind;
            public bool StoryHasRevs;
            public Dictionary<string, object> Item;
            /// <summary>The field's result range, when only its text has to change (set by <see cref="PrepareText"/>).</summary>
            public object Result;
            public string Text;
        }

        /// <summary>
        /// Looks up, before any field of the batch is written, what a citation's new text needs: when the text there already
        /// has the look of the new one (a renumbering, nearly always), writing it is then a single call. After a write Word
        /// works out its fields and ranges anew for the next lookup, so lookups between the writes made a refresh about
        /// twice as slow as all of them first.
        /// </summary>
        static void PrepareText(FieldWrite w)
        {
            var runs = Json.Arr(Json.Get(w.Item, "runs"));
            string code = Json.Str(w.Item, "code");
            if (runs.Length == 0 || (code != null ? KindOf(code) : w.Kind) == "bibl") return;
            List<RunSpan> spans; int styled; bool oneStyle; byte flags;
            string text = ParseRuns(runs, out spans, out styled, out oneStyle, out flags);
            if (!oneStyle) return;
            try
            {
                dynamic res = ((dynamic)w.Field).Result;
                if (FontIs((object)res.Font, flags)) { w.Text = text; w.Result = (object)res; }
            }
            catch { } // written the usual way, which reports what is wrong
        }

        /// <summary>
        /// doc.set for many fields in one call (a refresh): p.items = [{ref, code?, runs?, format?}, ...]. One walk per story
        /// finds every field named, where a doc.set each did Fields.Item(idx) (Word walks from the first field every time:
        /// quadratic over a refresh) plus a bridge round trip. Every field is checked before any is written, and Track
        /// Changes is switched off once around all the writes. Rewriting a code or result never adds or removes a field, so
        /// the indexes stay valid throughout. All lookups come before the first write (see <see cref="PrepareText"/>).
        /// </summary>
        public object SetFields(Dictionary<string, object> p)
        {
            dynamic d = Doc;
            if (TrackingLocked(d)) throw new InvalidOperationException(TrackingLockedMessage);
            var items = Json.Arr(Json.Get(p, "items")).Select(o => Json.Obj(o)).ToList();
            if (items.Count == 0) return Json.Map("ok", true, "count", 0);
            var wanted = new Dictionary<string, HashSet<int>>();
            foreach (var it in items)
            {
                var r = Json.Obj(Json.Get(it, "ref"));
                string story = Json.Str(r, "story", "main");
                if (!wanted.ContainsKey(story)) wanted[story] = new HashSet<int>();
                wanted[story].Add(Json.Int(r, "idx"));
            }
            var found = new Dictionary<string, object>();
            var storyHasRevs = new Dictionary<string, bool>();
            foreach (var kv in wanted)
            {
                dynamic storyRange = kv.Key == "main" ? d.Content : d.StoryRanges.Item(kv.Key == "fn" ? wdFootnotesStory : wdEndnotesStory);
                bool hasRevs = true;
                try { hasRevs = (int)storyRange.Revisions.Count > 0; } catch { }
                storyHasRevs[kv.Key] = hasRevs;
                dynamic fieldsObj = kv.Key == "main" ? d.Fields : storyRange.Fields;
                int last = kv.Value.Max(), i = 0;
                foreach (dynamic f in fieldsObj)
                {
                    i++;
                    if (kv.Value.Contains(i)) found[kv.Key + "|" + i] = f;
                    if (i >= last) break;
                }
            }
            var todo = new List<FieldWrite>(items.Count);
            foreach (var it in items)
            {
                var r = Json.Obj(Json.Get(it, "ref"));
                string story = Json.Str(r, "story", "main");
                object f;
                found.TryGetValue(story + "|" + Json.Int(r, "idx"), out f);
                string code = Json.Str(it, "code");
                if (code != null && KindOf(code) == null) throw new ArgumentException("not a Zotero field code");
                string kind, existingCode;
                object codeRange;
                object checkedField = (object)CheckField(f, r, out kind, out codeRange, out existingCode, allowRepair: _depth > 0);
                bool hasRevs;
                storyHasRevs.TryGetValue(story, out hasRevs);
                todo.Add(new FieldWrite { Story = story, Field = checkedField, CodeRange = codeRange, ExistingCode = existingCode, Kind = kind, StoryHasRevs = hasRevs, Item = it });
            }
            foreach (var t in todo) PrepareText(t);
            // Keep each story contiguous within the UndoRecord so Word's single Undo restores footnote/endnote edits too.
            var ordered = todo.OrderBy(t => StoryWriteRank(t.Story, _batchStory)).ToList();
            Untracked((object)d, () =>
            {
                foreach (var t in ordered)
                {
                    if (t.Result == null) { WriteField((object)d, t.Field, t.Item, t.Kind, t.CodeRange, t.ExistingCode, t.StoryHasRevs); continue; }
                    string wrapped = CodeToWrite(t.Item, t.ExistingCode, t.StoryHasRevs);
                    if (t.StoryHasRevs && t.Kind != "bibl")
                    {
                        var ins = FindTrackedInsertion(t.Result, t.CodeRange);
                        if (ins.HasValue)
                        {
                            List<RunSpan> spans; int styled; bool one; byte fl;
                            ParseRuns(Json.Arr(Json.Get(t.Item, "runs")), out spans, out styled, out one, out fl);
                            if (TryWriteTrackedInsertXml(t.Field, t.CodeRange, t.Result, ins.Value, wrapped, t.ExistingCode, spans)) continue;
                        }
                    }
                    if (wrapped != null) ((dynamic)t.CodeRange).Text = wrapped;
                    ((dynamic)t.Result).Text = t.Text;
                }
            });
            return Json.Map("ok", true, "count", todo.Count);
        }

        /// <summary>The field code to write for p.code, or null when there is none or the field has it already. In a story with
        /// tracked changes an identical code is written too: only that clears a hidden tracked deletion inside it.</summary>
        static string CodeToWrite(Dictionary<string, object> p, string existingCode, bool storyHasRevs)
        {
            string code = Json.Str(p, "code");
            string wrapped = code != null ? Wrap(code) : null;
            return wrapped != null && (storyHasRevs || !string.Equals(existingCode, wrapped, StringComparison.Ordinal)) ? wrapped : null;
        }

        /// <summary>Write p.code and/or p.runs (+ p.format for a bibliography) into field f. Called inside Untracked.</summary>
        void WriteField(object docObj, object fObj, Dictionary<string, object> p, string fieldKind, object codeRangeObj, string existingCode, bool storyHasRevs)
        {
            dynamic f = fObj;
            dynamic codeRange = codeRangeObj;
            string code = Json.Str(p, "code");
            string wrapped = CodeToWrite(p, existingCode, storyHasRevs);
            bool writeCode = wrapped != null;
            var runs = Json.Arr(Json.Get(p, "runs"));
            if (runs.Length > 0)
            {
                string kind = code != null ? KindOf(code) : fieldKind;
                if (kind == "bibl")
                {
                    // a bibliography holding tracked formatting changes is rebuilt rather than rewritten (see RebuildBibliography)
                    bool rebuild = false;
                    if (storyHasRevs)
                    {
                        try { rebuild = BibliographyNeedsRebuild(f); }
                        catch (Exception e) { Log.Error("could not check the bibliography for tracked formatting; rewriting it in place", e); }
                    }
                    if (rebuild) RebuildBibliography(f, code, runs);
                    else { if (writeCode) WriteCode(docObj, codeRangeObj, wrapped, clearAllCaps: true); SetResult(fObj, runs, isBibl: true); }
                    ApplyBibliographyFormat(docObj, fObj, Json.Obj(Json.Get(p, "format")), Json.Obj(Json.Get(p, "styleFormat")));
                    return;
                }
                if (storyHasRevs)
                {
                    object resObj = (object)f.Result;
                    var ins = FindTrackedInsertion(resObj, codeRangeObj);
                    if (ins.HasValue)
                    {
                        List<RunSpan> spans; int styled; bool one; byte fl;
                        ParseRuns(runs, out spans, out styled, out one, out fl);
                        if (TryWriteTrackedInsertXml(fObj, codeRangeObj, resObj, ins.Value, wrapped, existingCode, spans)) return;
                    }
                }
                if (writeCode) codeRange.Text = wrapped;
                SetResult(fObj, runs, isBibl: false);
            }
            else if (writeCode) codeRange.Text = wrapped;
        }

        /// <summary>
        /// Delete the field p.ref names. p.expect: as in <see cref="InsertField"/>; when the document still matches it, the
        /// answer says how many fields went (a field inside the citation's text goes with it).
        /// </summary>
        public object DeleteField(Dictionary<string, object> p)
        {
            EnsureTrackingUnlocked();
            var r = Json.Obj(Json.Get(p, "ref"));
            string story = Json.Str(r, "story", "main");
            bool asRead = Unchanged(Doc, Json.Obj(Json.Get(p, "expect")));
            dynamic f = FieldByRef(r);
            int before = asRead ? (int)StoryFields(story).Count : 0;
            f.Delete();   // removes the field and its result
            return asRead ? Json.Map("ok", true, "removed", before - (int)StoryFields(story).Count) : Json.Map("ok", true);
        }

        public object RemoveFieldCode(Dictionary<string, object> p)
        {
            EnsureTrackingUnlocked();
            dynamic f = FieldByRef(Json.Obj(Json.Get(p, "ref")));
            f.Unlink();   // keep the result as plain text (what Zotero's "Unlink citations" does)
            return Json.Map("ok", true);
        }

        public object SelectField(Dictionary<string, object> p)
        {
            dynamic f = FieldByRef(Json.Obj(Json.Get(p, "ref")));
            dynamic r = f.Result;
            dynamic sel = Sel;
            sel.SetRange((int)r.Start, (int)r.End);
            try { Window.ScrollIntoView(sel.Range, true); } catch { }
            return Json.Map("ok", true);
        }

        // ---------------------------------------------------------------- the bibliography's format, as Zotero sets it
        //
        // Zotero gives the bibliography's paragraphs the "Bibliography" style and nothing else; the indents, line spacing,
        // spacing after and tab stops live in that style, set once per document (setBibliographyStyle in Zotero's Word plugin,
        // bibliographyStyleHasBeenSet in the document preferences), so the user's own later changes to the style are kept.
        // The sidebar sends styleFormat (Zotero's values, in twips) only on that first write. Run inside Untracked.

        const int wdStyleBibliography = -266, wdStyleTypeParagraph = 1, wdAlignTabLeft = 0, wdTabLeaderSpaces = 0;

        void ApplyBibliographyFormat(object docObj, object fObj, Dictionary<string, object> fmt, Dictionary<string, object> styleFormat = null)
        {
            dynamic d = docObj;
            dynamic f = fObj;
            dynamic style = BibliographyStyle(d);
            if (styleFormat != null && style != null) SetBibliographyStyleFormat(style, styleFormat);
            ApplyBibliographyRangeStyle(docObj, (object)f.Result, style);
        }

        static void ApplyBibliographyRangeStyle(object docObj, object rangeObj, object styleObj = null)
        {
            dynamic d = docObj;
            dynamic range = rangeObj;
            dynamic style = styleObj ?? BibliographyStyle(d);
            try { if (style != null) range.Style = style; } catch (Exception e) { Log.Error("could not give the bibliography its style", e); }
            // no direct paragraph formatting (older add-ins put a fixed hanging indent and spacing on every entry): the style's
            // format shows through, as in a document Zotero wrote
            try { range.Paragraphs.Reset(); } catch { }
        }

        /// <summary>Apply parsed character formatting to an already-written range (explicitly clearing inherited effects first).</summary>
        static void FormatRangeRuns(object rangeObj, List<RunSpan> spans, int styledCount, bool oneStyle, byte uniformFlags)
        {
            dynamic range = rangeObj;
            if (oneStyle)
            {
                ApplyUniformFont((object)range.Font, uniformFlags);
                return;
            }
            ApplyUniformFont((object)range.Font, 0);
            int start = (int)range.Start;
            dynamic r = null;
            for (int k = 0; k < spans.Count; k++)
            {
                var sp = spans[k];
                if (sp.Text.Length == 0 || sp.Flags == 0) continue;
                if (r == null) r = range.Duplicate;
                r.SetRange(start + sp.Offset, start + sp.Offset + sp.Text.Length);
                if ((sp.Flags & (FlagSup | FlagSub | FlagSmallCaps | FlagUnderlineDash)) == 0)
                {
                    if ((sp.Flags & FlagItalic) != 0) r.Italic = 1;
                    if ((sp.Flags & FlagBold) != 0) r.Bold = 1;
                }
                else
                {
                    dynamic rf = r.Font;
                    if ((sp.Flags & FlagItalic) != 0) rf.Italic = 1;
                    if ((sp.Flags & FlagBold) != 0) rf.Bold = 1;
                    if ((sp.Flags & FlagSup) != 0) rf.Superscript = 1;
                    if ((sp.Flags & FlagSub) != 0) rf.Subscript = 1;
                    if ((sp.Flags & FlagSmallCaps) != 0) rf.SmallCaps = 1;
                    if ((sp.Flags & FlagUnderlineDash) != 0) rf.Underline = wdUnderlineDash;
                }
            }
        }

        /// <summary>
        /// Replace one contiguous range of entries [start, start + removed) inside a bibliography field result with
        /// `entries`, leaving all other paragraphs untouched. Returns false if the field's paragraph count does not match
        /// `total` or the result boundary moved unexpectedly (caller falls back to rewriting the whole result). Run inside Untracked.
        /// </summary>
        bool EditBibliographyRange(object docObj, object fieldObj, Dictionary<string, object> edit)
        {
            int start = Json.Int(edit, "start", -1);
            int removed = Json.Int(edit, "removed", -1);
            int total = Json.Int(edit, "total", -1);
            var rawEntries = Json.Arr(Json.Get(edit, "entries"));
            if (total < 1 || start < 0 || removed < 0 || start + removed > total || removed >= total) return false;
            if (rawEntries.Length == 0 && removed == 0) return false;
            if (total - removed + rawEntries.Length < 1) return false;
            // When most of a large list is replaced (e.g. renumbering Vancouver from #1), full-list SetResult is faster.
            if (total > 20 && removed * 2 >= total) return false;

            // Flatten entry run arrays into one combined run list separated by \r.
            var combined = new List<object>();
            for (int e = 0; e < rawEntries.Length; e++)
            {
                if (e > 0) combined.Add(Json.Map("t", "\r"));
                var entryRuns = Json.Arr(rawEntries[e]);
                for (int j = 0; j < entryRuns.Length; j++) combined.Add(entryRuns[j]);
            }
            List<RunSpan> spans = null; int styledCount = 0; bool oneStyle = true; byte uniformFlags = 0;
            string text = combined.Count > 0 ? ParseRuns(combined.ToArray(), out spans, out styledCount, out oneStyle, out uniformFlags) : "";
            // Very many styled runs in one range (rare: numbered style with italics renumbering dozens of entries): whole-list RTF is faster.
            if (styledCount > 40) return false;

            dynamic d = docObj, f = fieldObj, res = f.Result;
            dynamic paras = res.Paragraphs;
            if ((int)paras.Count != total) return false;
            int resStart = (int)res.Start, resEnd = (int)res.End;

            Func<int, int> entryStart = idx => idx == 0 ? resStart : (int)paras.Item(idx + 1).Range.Start;
            Func<int, int> entryEnd = idx => idx == total - 1 ? resEnd : (int)paras.Item(idx + 1).Range.End - 1;

            // Pure delete.
            if (rawEntries.Length == 0)
            {
                int delStart = start + removed < total ? entryStart(start) : entryEnd(start - 1);
                int delEnd = start + removed < total ? entryStart(start + removed) : resEnd;
                dynamic r = res.Duplicate;
                r.SetRange(delStart, delEnd);
                r.Text = "";
                return (int)f.Result.End == resEnd - (delEnd - delStart);
            }

            dynamic written = res.Duplicate;
            int expectedEnd;
            if (removed == 0 && start == 0)
            {
                // Insert before first entry; InsertBefore keeps the new text inside f.Result.
                res.InsertBefore(text + "\r");
                written.SetRange(resStart, resStart + text.Length);
                expectedEnd = resEnd + text.Length + 1;
            }
            else if (removed == 0 && start == total)
            {
                // Append after last entry; InsertAfter keeps the new text inside f.Result.
                res.InsertAfter("\r" + text);
                written.SetRange(resEnd + 1, resEnd + 1 + text.Length);
                expectedEnd = resEnd + text.Length + 1;
            }
            else if (removed == 0)
            {
                int at = entryStart(start);
                dynamic r = res.Duplicate;
                r.SetRange(at, at);
                r.Text = text + "\r";
                written.SetRange(at, at + text.Length);
                expectedEnd = resEnd + text.Length + 1;
            }
            else
            {
                int repStart = entryStart(start);
                int repEnd = entryEnd(start + removed - 1);
                dynamic r = res.Duplicate;
                r.SetRange(repStart, repEnd);
                r.Text = text;
                written.SetRange(repStart, repStart + text.Length);
                expectedEnd = resEnd - (repEnd - repStart) + text.Length;
            }

            if ((int)f.Result.End != expectedEnd) return false;
            // Apply Bibliography style BEFORE direct character effects so Word does not strip italics on an entry.
            ApplyBibliographyRangeStyle(docObj, (object)written);
            FormatRangeRuns((object)written, spans, styledCount, oneStyle, uniformFlags);
            return true;
        }

        /// <summary>The document's Bibliography paragraph style, made when the template has none (as Zotero does).</summary>
        static dynamic BibliographyStyle(dynamic d)
        {
            try { return d.Styles.Item(wdStyleBibliography); } catch { }
            try { return d.Styles.Item("Bibliography"); } catch { }
            try { return d.Styles.Add("Bibliography", wdStyleTypeParagraph); } catch (Exception e) { Log.Error("could not make the Bibliography style", e); }
            return null;
        }

        /// <summary>Zotero's setBibliographyStyle: indents, line spacing, spacing after and tab stops (twips) on the style.</summary>
        static void SetBibliographyStyleFormat(dynamic style, Dictionary<string, object> sf)
        {
            try
            {
                dynamic pf = style.ParagraphFormat;
                pf.FirstLineIndent = Json.Int(sf, "firstLineIndent") / 20f;
                pf.LeftIndent = Json.Int(sf, "indent") / 20f;
                pf.LineSpacing = Json.Int(sf, "lineSpacing", 240) / 20f;
                pf.SpaceAfter = Json.Int(sf, "entrySpacing", 240) / 20f;
                dynamic tabs = pf.TabStops;
                tabs.ClearAll();
                foreach (var t in Json.Arr(Json.Get(sf, "tabStops"))) tabs.Add(Convert.ToSingle(t) / 20f, wdAlignTabLeft, wdTabLeaderSpaces);
            }
            catch (Exception e) { Log.Error("could not set the Bibliography style's format", e); }
        }

        // ---------------------------------------------------------------- cursor

        /// <summary>The result range of the field the last Cursor() call found (null outside a field): the popup measures
        /// it on screen without looking the field up again (that lookup reads the whole JSON code every time).</summary>
        public object LastResult;

        /// <summary>
        /// Where the cursor is, in four cheap calls: window|start|end|story, or "none" without a document. The cursor
        /// watcher compares it each tick and only asks for the full <see cref="Cursor"/> once it has stopped changing.
        /// </summary>
        public string SelectionSig()
        {
            if ((int)_app.Documents.Count == 0) return "none";
            dynamic sel = _app.Selection;
            return (int)_app.ActiveWindow.Hwnd + "|" + (int)sel.Start + "|" + (int)sel.End + "|" + (int)sel.StoryType;
        }

        /// <summary>
        /// The Zotero field the cursor or selection is in (or the first one a selection covers). Each Word call here costs
        /// Word real work (Information and Fields.Item about 5 to 15 ms each on a 120-citation document), so the calls
        /// are kept few: no Fields.Count up front, each field part read once, tracked changes looked at only for a
        /// code that an earlier tracked rewrite left doubled.
        /// </summary>
        string _doubledKey, _doubledCode, _doubledText;

        public Dictionary<string, object> Cursor()
        {
            LastResult = null;
            if ((int)_app.Documents.Count == 0) return Json.Map("hasDoc", false);
            dynamic d = Doc;
            dynamic sel = Sel;
            int st = (int)sel.StoryType, s = (int)sel.Start, e = (int)sel.End;
            var res = Json.Map("hasDoc", true, "doc", (string)d.FullName, "start", s, "end", e, "story", st, "inField", false);
            // the window the cursor is in: each sidebar takes only its own window's cursor
            try { res["window"] = (int)Window.Hwnd; } catch { }
            try
            {
                // a field ref names the main text, the footnotes or the endnotes: a field anywhere else cannot be named
                if (st != wdMainTextStory && st != wdFootnotesStory && st != wdEndnotesStory) return res;
                dynamic story = st == wdMainTextStory ? d.Content : StoryOf((object)sel);
                int storyStart = (int)story.Start;
                int idx = -1;
                dynamic hit = null, hitCode = null, hitResult = null;
                // fields i, i+1, ... of the story from `first` on, until one matches (an index past the end throws: stop)
                Func<int, int, Func<int, int, bool>, bool> scan = (first, last, match) =>
                {
                    for (int i = Math.Max(1, first); i <= last; i++)
                    {
                        dynamic f, cr, rr;
                        try { f = story.Fields.Item(i); cr = f.Code; rr = f.Result; } catch { return false; }
                        if (match((int)cr.Start - 1, (int)rr.End + 1)) { idx = i; hit = f; hitCode = cr; hitResult = rr; return true; }
                    }
                    return false;
                };
                dynamic startRange = story.Duplicate; startRange.SetRange(s, s);
                // no Fields.Count first (Word walks the story to count): Information is false just as well where there is no field
                bool inside = (bool)startRange.Information(wdInFieldResult) || (bool)startRange.Information(wdInFieldCode);
                if (inside || e > s)
                {
                    dynamic before = story.Duplicate; before.SetRange(storyStart, s);
                    int guess = (int)before.Fields.Count + 1;
                    if (inside) scan(guess - 1, guess + 1, (fs, fe) => s >= fs && s <= fe);
                    else
                    {
                        // a selection covering whole fields (e.g. a double-clicked citation)
                        dynamic r = story.Duplicate; r.SetRange(s, e);
                        if ((int)r.Fields.Count > 0) scan(guess, guess + 3, (fs, fe) => fs >= s - 1 && fe <= e + 1);
                    }
                }
                if (idx > 0)
                {
                    string code = ReadCode((object)hitCode, allowRepair: false);
                    string kind = KindOf(code);
                    if (kind != null)
                    {
                        string text = (string)hitResult.Text ?? "";
                        if (LooksDoubled(code))
                        {
                            // left as old + new by a tracked rewrite: read it as it is with the changes accepted (only this
                            // field's own tracked changes: the story's can number hundreds, 30 s of Word time). Kept for
                            // as long as the field reads the same, as the cursor watcher re-reads a citation every few seconds.
                            int cs = (int)hitCode.Start, rs = (int)hitResult.Start;
                            string key = cs + "|" + rs + "|" + code + "|" + text;
                            if (key != _doubledKey)
                            {
                                dynamic whole = story.Duplicate;
                                whole.SetRange(cs - 1, (int)hitResult.End + 1);
                                var revs = RangeRevisions((object)whole);
                                bool t, w;
                                _doubledCode = FinalText(code, cs, (int)hitCode.End, revs, out t, out w);
                                _doubledText = FinalText(text, rs, (int)hitResult.End, revs, out t, out w);
                                _doubledKey = key;
                            }
                            code = _doubledCode;
                            text = _doubledText;
                        }
                        code = code.Trim();
                        res["inField"] = true;
                        res["ref"] = Json.Map("story", st == wdMainTextStory ? "main" : (st == wdFootnotesStory ? "fn" : "en"), "idx", idx);
                        res["kind"] = KindOf(code);
                        res["code"] = code;
                        res["text"] = text;
                        LastResult = (object)hitResult;
                    }
                }
            }
            catch (Exception ex) { res["error"] = ex.Message; }
            return res;
        }

        // ---------------------------------------------------------------- popup helpers

        /// <summary>Handle of Word's active window (owner for the citation popup).</summary>
        public int WindowHandle() { return (int)_app.ActiveWindow.Hwnd; }

        /// <summary>Screen rect [left, top, width, height] in pixels of a range (e.g. <see cref="LastResult"/>), or null if it cannot be measured.</summary>
        public int[] RangeRect(object range)
        {
            if (range == null) return null;
            try
            {
                int l = 0, t = 0, w = 0, h = 0;
                _app.ActiveWindow.GetPoint(ref l, ref t, ref w, ref h, range);
                if (w == 0 && h == 0) return null;
                return new[] { l, t, w, h };
            }
            catch { return null; }
        }

        /// <summary>Screen rect [left, top, width, height] in pixels of a Zotero field's result, or null if it cannot be measured.</summary>
        public int[] FieldRect(Dictionary<string, object> r)
        {
            try
            {
                dynamic f = FieldByRef(r);
                dynamic rng = f.Result;
                int l = 0, t = 0, w = 0, h = 0;
                _app.ActiveWindow.GetPoint(ref l, ref t, ref w, ref h, rng);
                if (w == 0 && h == 0) return null;
                return new[] { l, t, w, h };
            }
            catch { return null; }
        }

        // ---------------------------------------------------------------- preferences (ZOTERO_PREF_n custom properties)

        string ReadPrefsXml(dynamic d)
        {
            try
            {
                dynamic props = d.CustomDocumentProperties;
                var sb = new StringBuilder();
                for (int i = 1; i < 200; i++)
                {
                    string v;
                    try { v = (string)props.Item(PrefName + i).Value; } catch { break; }
                    sb.Append(v);
                }
                if (sb.Length == 0) return null;
                return sb.ToString();   // the raw <data ...> XML; Word escapes it once when it writes custom.xml
            }
            catch { return null; }
        }

        /// <summary>xml = the plain &lt;data ...&gt; document; it is stored escaped, in chunks Word does not truncate (255 chars).</summary>
        public object SetPrefs(Dictionary<string, object> p)
        {
            dynamic d = Doc;
            string xml = Json.Str(p, "xml");
            if (xml != null && string.Equals(xml, ReadPrefsXml(d), StringComparison.Ordinal)) return Json.Map("ok", true);
            dynamic props = d.CustomDocumentProperties;
            for (int i = 1; i < 200; i++)
            {
                try { props.Item(PrefName + i).Delete(); } catch { break; }
            }
            string esc = xml;
            int n = 1;
            for (int i = 0; i < esc.Length; i += 250, n++)
                props.Add(PrefName + n, false, 4, esc.Substring(i, Math.Min(250, esc.Length - i)));
            return Json.Map("ok", true);
        }

        public object GetPrefs() { return Json.Map("xml", ReadPrefsXml(Doc)); }

        // ---------------------------------------------------------------- batching

        static int _activeBatches;
        dynamic _undo;
        dynamic _batchView;
        string _batchStory;
        bool _restoreFieldCodes;
        bool _layoutPaused;
        int _restoreViewType;
        bool _restoreRevisionsView;
        bool _origShowRevisions;
        int _origRevFilterView, _origRevFilterMarkup;
        dynamic _revsDoc;
        int _depth;

        /// <summary>Above this many fields in one write, pausing layout saves more than switching the view and back costs.</summary>
        const int ManyWrites = 10;

        /// <summary>True while this WordDoc is inside an open Begin/End batch.</summary>
        public bool InBatch { get { return _depth > 0; } }

        /// <summary>True while any WordDoc instance in this process (sidebar or MCP) holds an open Begin/End batch.</summary>
        public static bool AnyBatchOpen { get { return Volatile.Read(ref _activeBatches) > 0; } }

        /// <summary>Start a batch: one Undo step, no screen flicker, and paused layout. Calls nest; only the outermost one acts.
        /// p.keepView: layout is paused only once the batch turns out to write many fields (<see cref="PauseLayout"/>).</summary>
        public object Begin(Dictionary<string, object> p)
        {
            if (_depth++ == 0)
            {
                Interlocked.Increment(ref _activeBatches);
                bool trace = Environment.GetEnvironmentVariable("ZN_HARNESS_TRACE") == "1";
                if (trace) Log.Write("begin: screen updating off");
                try { _app.ScreenUpdating = false; } catch { }

                dynamic view = null;
                try { if ((int)_app.Windows.Count > 0) view = Window.View; }
                catch { }
                _batchView = view;
                if (view != null)
                {
                    try
                    {
                        if ((bool)view.ShowFieldCodes) { view.ShowFieldCodes = false; _restoreFieldCodes = true; }
                    }
                    catch { }
                }
                if (!Json.Bool(p, "keepView")) PauseLayout();

                if (trace) Log.Write("begin: undo record");
                if (Environment.GetEnvironmentVariable("ZN_NO_UNDO") != "1")
                    try { _undo = _app.UndoRecord; _undo.StartCustomRecord(Json.Str(p, "name", "Zinc")); } catch { _undo = null; }
                if (trace) Log.Write("begin: done");
            }
            return Json.Map("ok", true);
        }

        /// <summary>
        /// Pause view/layout work while many fields are rewritten: ScreenUpdating=false stops painting but not Print Layout
        /// repagination. Never touches Word's global Options (spelling, grammar, pagination) so a crash or kill cannot leave
        /// the user's saved settings off. Guarded so a missing window or protected view never breaks the batch. End() restores.
        /// </summary>
        void PauseLayout()
        {
            if (_depth == 0 || _layoutPaused) return;
            _layoutPaused = true;
            dynamic view = _batchView;
            if (view != null)
            {
                try
                {
                    // Switching Print Layout to Draft view kicks Selection out of footnotes, endnotes, headers,
                    // footers, text boxes, and comments back into wdMainTextStory, so only switch from the main story.
                    int vt = (int)view.Type;
                    if (vt == wdPrintView && (int)Window.Selection.StoryType == wdMainTextStory)
                    {
                        view.Type = wdNormalView;
                        _restoreViewType = vt;
                    }
                }
                catch { }
            }
        }

        /// <summary>Switch to Final view with tracked markup hidden so CodesText reads accepted field codes. End() restores.</summary>
        void HideRevisions(dynamic d)
        {
            if (_depth == 0 || _restoreRevisionsView) return;
            _revsDoc = d;
            _origShowRevisions = (bool)d.ShowRevisions;
            _origRevFilterView = -1;
            dynamic view = _batchView;
            dynamic filter = null;
            if (view != null)
            {
                try
                {
                    filter = view.RevisionsFilter;
                    _origRevFilterView = (int)filter.View;
                    _origRevFilterMarkup = (int)filter.Markup;
                }
                catch { filter = null; _origRevFilterView = -1; }
            }
            // Mark for restore before the first mutation so a mid-switch error still puts the user's view back.
            _restoreRevisionsView = true;
            if (filter != null)
            {
                try { filter.View = 0; filter.Markup = 0; } catch { } // wdRevisionsViewFinal, wdRevisionsMarkupNone
            }
            else if (view != null) { try { view.RevisionsView = 0; } catch { } }
            d.ShowRevisions = false;
        }

        public object End()
        {
            if (_depth > 0 && --_depth == 0)
            {
                try
                {
                    dynamic undo = _undo; _undo = null;
                    if (undo != null) { try { undo.EndCustomRecord(); } catch { } }

                    _layoutPaused = false;
                    _batchStory = null;
                    dynamic view = _batchView; _batchView = null;
                    if (_restoreRevisionsView)
                    {
                        _restoreRevisionsView = false;
                        dynamic rd = _revsDoc; _revsDoc = null;
                        // Restore ShowRevisions first, then RevisionsFilter.View/Markup: setting ShowRevisions=true
                        // afterwards can turn Simple Markup (1) into All Markup (2).
                        if (rd != null) try { rd.ShowRevisions = _origShowRevisions; } catch { }
                        if (view != null && _origRevFilterView >= 0)
                            try { dynamic f = view.RevisionsFilter; f.View = _origRevFilterView; f.Markup = _origRevFilterMarkup; } catch { }
                    }
                    int rViewType = _restoreViewType; _restoreViewType = 0;
                    bool rCodes = _restoreFieldCodes; _restoreFieldCodes = false;
                    if (view != null)
                    {
                        if (rViewType != 0) { try { view.Type = rViewType; } catch { } }
                        if (rCodes) { try { view.ShowFieldCodes = true; } catch { } }
                    }

                    DeleteTempRtf();
                    try { _app.ScreenUpdating = true; } catch { }
                }
                finally
                {
                    Interlocked.Decrement(ref _activeBatches);
                    CursorWatch.Invalidate();
                }
            }
            return Json.Map("ok", true);
        }

        public object Save()
        {
            Doc.Save();
            return Json.Map("ok", true);
        }
    }
}

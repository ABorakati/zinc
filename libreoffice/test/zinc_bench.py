# Runs INSIDE soffice (the harness copies it into the private test profile's user/Scripts/python and calls it through the
# script provider), to time the extension's document code in-process, as the installed extension runs it. The harness's own
# calls cross a process boundary per UNO call, so its timings overstate the real cost many times over.
import json
import re
import statistics
import sys
import threading
import time

import unohelper
from com.sun.star.awt import XCallback


def bench(uid, pythonpath, method, params, n):
    if pythonpath not in sys.path:
        sys.path.insert(0, pythonpath)
    from zinc_lo.lodoc import LoDoc

    ctx = XSCRIPTCONTEXT.getComponentContext()  # noqa: F821 (provided by LibreOffice's script framework)
    desktop = XSCRIPTCONTEXT.getDesktop()  # noqa: F821
    doc = None
    e = desktop.getComponents().createEnumeration()
    while e.hasMoreElements():
        c = e.nextElement()
        try:
            if c.RuntimeUID == uid:
                doc = c
                break
        except Exception:
            pass
    if doc is None:
        return json.dumps({"error": "document not found"})
    ld = LoDoc(ctx, lambda: doc, desktop)
    n = max(1, int(n))
    p = json.loads(params or "{}")
    if method == "build":
        return json.dumps(build(doc, ld, int(p.get("body", 150)), int(p.get("notes", 300))))
    if method == "refresh":
        return json.dumps(refresh(ctx, ld, p))
    if method == "rewriteAll":
        # what a refresh that changes every citation costs on the document side: one read, one batched write of all
        fields = ld.fields()
        items = [{"ref": {"story": f["story"], "idx": f["idx"], "kind": f["kind"]}, "code": f["code"], "runs": [{"t": "(%d)" % (i + 1), "i": 1}]} for i, f in enumerate(fields)]
        t = time.perf_counter()
        ld.call("doc.begin", {"name": "bench"})
        ld.call("doc.fields", {})
        ld.call("doc.setMany", {"items": items})
        ld.call("doc.end", {})
        return json.dumps({"ms": (time.perf_counter() - t) * 1000, "n": len(items)})
    ld.call(method, p)
    t = time.perf_counter()
    for _ in range(n):
        ld.call(method, p)
    return json.dumps({"ms": (time.perf_counter() - t) * 1000 / n, "n": n})


FILLER = (
    "Outcomes after liver transplantation differ between centres, and the difference persists after adjustment for donor "
    "and recipient risk. Waiting-list mortality, graft survival and length of stay were compared across the cohort. "
)


def _code(n):
    return (
        'ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"b%d","properties":{"formattedCitation":"(%d)","plainCitation":"(%d)",'
        '"noteIndex":0},"citationItems":[{"id":%d,"uris":["http://zotero.org/users/local/bench/items/BNCH%04d"]}],'
        '"schema":"https://github.com/citation-style-language/schema/raw/master/csl-citation.json"}' % (n, n, n, n, n)
    )


def _mark(doc, text, at, label, n):
    from zinc_lo import codes

    c = text.createTextCursorByRange(at)
    c.setString(label)
    m = doc.createInstance("com.sun.star.text.ReferenceMark")
    m.setName(codes.code_to_name(_code(n)))
    text.insertTextContent(c, m, True)


def build(doc, ld, body, notes):
    """A long document: `body` paragraphs, each ending in a citation, with `notes` footnotes (two per paragraph while they
    last) that each hold one citation. Built in the format Zotero writes."""
    t0 = time.perf_counter()
    text = doc.getText()
    n = 0
    left = notes
    doc.lockControllers()
    try:
        for i in range(body):
            cur = text.createTextCursor()
            cur.gotoEnd(False)
            if i:
                text.insertControlCharacter(cur, 0, False)  # PARAGRAPH_BREAK
            text.insertString(cur, FILLER, False)
            for _ in range(2 if left else 0):
                if left <= 0:
                    break
                note = doc.createInstance("com.sun.star.text.Footnote")
                text.insertTextContent(cur, note, False)
                n += 1
                nc = note.createTextCursor()
                note.insertString(nc, "See ", False)
                nc.gotoEnd(False)
                _mark(doc, note, nc, "(%d)" % n, n)
                left -= 1
                cur.gotoEnd(False)
                text.insertString(cur, "Further detail follows. ", False)
            cur.gotoEnd(False)
            n += 1
            _mark(doc, text, cur, "(%d)" % n, n)
    finally:
        doc.unlockControllers()
    ld._entries = None
    f = ld.fields()
    return {"ms": (time.perf_counter() - t0) * 1000, "fields": len(f), "notes": sum(1 for x in f if x["story"] != "main"),
            "pages": doc.getCurrentController().getPropertyValue("PageCount")}


class _Main(unohelper.Base, XCallback):
    """Runs one function on LibreOffice's main thread and waits for it, as the extension runs each request from the pane."""

    def __init__(self, ctx):
        self._cb = ctx.ServiceManager.createInstanceWithContext("com.sun.star.awt.AsyncCallback", ctx)
        self._fn = None
        self._done = threading.Event()
        self._out = None

    def notify(self, data):
        try:
            self._out = (self._fn(), None)
        except Exception as e:  # report, do not lose the main thread
            self._out = (None, e)
        self._done.set()

    def run(self, fn):
        self._fn, self._out = fn, None
        self._done.clear()
        self._cb.addCallback(self, None)
        if not self._done.wait(120):
            raise RuntimeError("main thread did not run the job")
        if self._out[1] is not None:
            raise self._out[1]
        return self._out[0]


def refresh(ctx, ld, p):
    """Time what a refresh costs LibreOffice, with and without locked views. Each doc.* call runs as its own main-thread job,
    as the pane sends them: doc.begin, doc.fields, doc.setMany, doc.end. 'settle' is the layout and painting LibreOffice still
    does once doc.end returns (Toolkit.processEventsToIdle), which the user also waits for."""
    main = _Main(ctx)
    tk = ctx.ServiceManager.createInstanceWithContext("com.sun.star.awt.Toolkit", ctx)
    ld.lock_view = bool(p.get("lock", True))
    which = p.get("count", "all")
    recode = bool(p.get("code"))
    runs = max(1, int(p.get("runs", 3)))
    gap = float(p.get("gapMs", 2)) / 1000  # the round trip to the pane between requests, when LibreOffice is idle
    tk.processEventsToIdle()
    calls, settle, reads, writes, n_items = [], [], [], [], 0
    for r in range(runs):
        t0 = time.perf_counter()
        main.run(lambda: ld.call("doc.begin", {"name": "bench"}))
        time.sleep(gap)
        tr = time.perf_counter()
        fields = main.run(lambda: ld.call("doc.fields", {}))
        reads.append((time.perf_counter() - tr) * 1000)
        idx = range(len(fields)) if which == "all" else sorted({0, len(fields) // 2, len(fields) - 1})
        mark = "[%d]" if r % 2 == 0 else "(%d)"  # the text changes on every run
        items = []
        for i in idx:
            f = fields[i]
            it = {"ref": {"story": f["story"], "idx": f["idx"], "kind": f["kind"]}, "runs": [{"t": mark % (i + 1)}]}
            if recode:
                it["code"] = re.sub(r'"citationID":"[^"]*"', '"citationID":"r%d_%d"' % (r, i), f["code"], count=1)
            items.append(it)
        n_items = len(items)
        time.sleep(gap)
        tw = time.perf_counter()
        main.run(lambda: ld.call("doc.setMany", {"items": items}))
        writes.append((time.perf_counter() - tw) * 1000)
        time.sleep(gap)
        main.run(lambda: ld.call("doc.end", {}))
        t1 = time.perf_counter()
        tk.processEventsToIdle()
        t2 = time.perf_counter()
        calls.append((t1 - t0) * 1000)
        settle.append((t2 - t1) * 1000)
    ld.lock_view = True
    total = [a + b for a, b in zip(calls, settle)]
    return {"lock": bool(p.get("lock", True)), "count": which, "code": recode, "items": n_items, "runs": runs,
            "fieldsMs": round(statistics.median(reads), 1), "setManyMs": round(statistics.median(writes), 1),
            "callsMs": round(statistics.median(calls), 1), "settleMs": round(statistics.median(settle), 1),
            "totalMs": round(statistics.median(total), 1), "allTotalMs": [round(x, 1) for x in total]}


g_exportedScripts = (bench,)

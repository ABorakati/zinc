# Drives the LibreOffice that bench-lock.ps1 started (windowed on a hidden desktop, or headless): builds a long document with
# many citations, then times refreshes with the document's views locked during the batch and without. The timing runs
# inside soffice (zinc_bench.py through the script provider). Run with LibreOffice's bundled Python.
#   python.exe bench_lock.py <pipe name> <body citations> <footnote citations> <runs>
import json
import os
import sys
import time

import uno
from com.sun.star.beans import PropertyValue

HERE = os.path.dirname(os.path.abspath(__file__))
PYTHONPATH = os.path.abspath(os.path.join(HERE, "..", "extension", "pythonpath"))


def pv(n, v):
    p = PropertyValue()
    p.Name = n
    p.Value = v
    return p


def main():
    pipe, body, notes, runs = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
    headless = len(sys.argv) > 5 and sys.argv[5] == "headless"
    local = uno.getComponentContext()
    resolver = local.ServiceManager.createInstanceWithContext("com.sun.star.bridge.UnoUrlResolver", local)
    ctx = None
    for _ in range(480):
        try:
            ctx = resolver.resolve("uno:pipe,name=%s;urp;StarOffice.ComponentContext" % pipe)
            break
        except Exception:
            time.sleep(0.25)
    if ctx is None:
        print(json.dumps({"error": "no connection"}))
        return
    smgr = ctx.ServiceManager
    desktop = smgr.createInstanceWithContext("com.sun.star.frame.Desktop", ctx)
    doc = desktop.loadComponentFromURL("private:factory/swriter", "_blank", 0, (pv("Hidden", True),) if headless else ())
    if not headless:
        try:
            doc.getCurrentController().getFrame().getContainerWindow().setPosSize(0, 0, 1500, 950, 15)
        except Exception:
            pass
    sp = smgr.createInstanceWithContext("com.sun.star.script.provider.MasterScriptProviderFactory", ctx).createScriptProvider("")
    script = sp.getScript("vnd.sun.star.script:zinc_bench.py$bench?language=Python&location=user")

    def call(method, params):
        r = json.loads(script.invoke((doc.RuntimeUID, PYTHONPATH, method, json.dumps(params), 1), (), ())[0])
        if "error" in r:
            raise RuntimeError(r["error"])
        return r

    out = {"mode": "headless" if headless else "windowed (hidden desktop)", "build": call("build", {"body": body, "notes": notes})}
    cases = [
        {"name": "all citations, new text", "count": "all", "code": False},
        {"name": "all citations, new text and code (style change)", "count": "all", "code": True},
        {"name": "3 citations, new text", "count": 3, "code": False},
    ]
    results = []
    for case in cases:
        n = runs if case["count"] == "all" else runs * 4
        rows = {False: [], True: []}
        # alternate unlocked and locked, so drift (caches, memory) does not favour either
        for lock in (False, True, True, False):
            r = call("refresh", {"lock": lock, "count": case["count"], "code": case["code"], "runs": n})
            rows[lock].append(r)
        def med(rs, k):
            vals = sorted(v for r in rs for v in ([r[k]] if k != "allTotalMs" else r[k]))
            return round(vals[len(vals) // 2], 1)
        results.append({
            "case": case["name"], "items": rows[True][0]["items"],
            "unlocked": {"fieldsMs": med(rows[False], "fieldsMs"), "setManyMs": med(rows[False], "setManyMs"), "callsMs": med(rows[False], "callsMs"), "settleMs": med(rows[False], "settleMs"), "totalMs": med(rows[False], "allTotalMs")},
            "locked": {"fieldsMs": med(rows[True], "fieldsMs"), "setManyMs": med(rows[True], "setManyMs"), "callsMs": med(rows[True], "callsMs"), "settleMs": med(rows[True], "settleMs"), "totalMs": med(rows[True], "allTotalMs")},
            "rawTotalsMs": {"unlocked": [x for r in rows[False] for x in r["allTotalMs"]], "locked": [x for r in rows[True] for x in r["allTotalMs"]]},
        })
    out["results"] = results
    # the document still reads back: every citation there, and undo takes one refresh back as one step
    um = doc.getUndoManager()
    out["undoTitle"] = um.getCurrentUndoActionTitle() if um.isUndoPossible() else None
    print(json.dumps(out))
    sys.stdout.flush()
    try:
        doc.close(True)
    except Exception:
        pass
    try:
        desktop.terminate()
    except Exception:
        pass


main()

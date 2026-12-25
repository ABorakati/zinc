---
name: word-insert-slower-than-zotero
description: Adding a citation in Word was several times slower than Zotero's own plug-in; fixed 2026-12-25 via bulk reads, chunked doc.prepare, and single-range bibliography updates
metadata:
  node_type: memory
  type: project
  modified: 2026-12-25T04:00:00.000Z
---

### Before (2026-12-25 baseline)
Measured 2026-12-25 in a visible Word (16.0.20625) with the real plug-ins, on a 200-citation APA document (`timing-apa-200.docx` with other body text), three runs. Time from confirming the paper, second citation added after opening the document:

- Zotero 10.0.11's own Word plug-in: citation on screen after 0.5 to 0.8 s, reference list updated after 0.7 to 1.1 s.
- Zinc (0.9.1 add-in, 0.9.2 test build): 5.6 to 7.2 s and 5.7 to 7.3 s.
- First citation after opening: about the same in both (Zotero's dialog closed after 3.8 to 7.4 s, Zinc finished after 6.5 to 7.0 s).

### After (2026-12-25, fast route in `ZincCommands.cs` + `zn-zport/src/integration.rs` + `doc_copy.rs`)
Measured in a visible Word window placed off-screen (`timing-apa-200.docx` and `timing-vancouver-200.docx`, 200 citations, 4 new uncited items, debug `zinc-cite-api` + out-of-process harness, PC 100% CPU at start settling to 32% CPU):

- **APA 200 (end):** old route 10.14 s (#1), 6.28 / 7.40 / 11.42 s (#2–#4) → new route **1.79 s from pick** / 3.26 s from click (#1), **1.18 / 0.87 / 0.96 s** (#2–#4, all `bib:range`, ~166–198 ms in debug Zinc).
- **Vancouver 200 (end, common):** old route 5.55 s (#1), 4.30 / 4.67 / 4.28 s (#2–#4) → new route **0.75 s from pick** / 1.63 s from click (#1, `doc.prepare` max block 70 ms), **0.80 / 0.84 / 0.86 s** (#2–#4, all `bib:range`).
- **Vancouver 200 (start, all 200 renumbered):** old route 10.21 s (#1), 8.95 / 10.83 / 9.48 s (#2–#4; `doc.setMany` 4.81–6.39 s) → new route **7.05 s from pick** / 7.91 s from click (#1, `doc.prepare` max block 84 ms), **5.73 / 4.98 / 5.23 s** (#2–#4; `WriteBatch` **2.10–2.48 s**).
- **Tracked changes refusal cost** (kept because bulk `CodesText` omits `<w:del>` fields and hides `<w:delInstrText>` doubled codes): APA-200 +3.3 s (1st) / +6.6 s (2nd); Vancouver-200 +14.3 s (1st) / +6.9 s (2nd). `Range.WordOpenXML` of a 200-citation main story takes 420–486 ms warm (418 KB) with `<w:del>`, `<w:ins>`, `<w:delInstrText>` intact, and could replace `CodesText` for tracked-changes docs if read before `Begin()` (outside `UndoRecord`, since `WordOpenXML` inside `UndoRecord` splits undo) and gated on document/media size (~1.3–1.8 s expected per insert).

**How to apply:** always measure Word speed in a visible window (not only hidden Word), and re-verify with the packaged release add-in + release Zinc against Zotero's plug-in before publishing any comparison.

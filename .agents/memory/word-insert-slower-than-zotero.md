---
name: word-insert-slower-than-zotero
description: Adding a citation in Word is several times slower in Zinc than with Zotero's own Word plug-in; fix planned, Word film not published
metadata:
  node_type: memory
  type: project
  modified: 2026-12-25T00:00:00.000Z
---

Measured 2026-12-25 in a visible Word (16.0.20625) with the real plug-ins, on a 200-citation APA document (`timing-apa-200.docx` with other body text), three runs. Time from confirming the paper, second citation added after opening the document:

- Zotero 10.0.11's own Word plug-in: citation on screen after 0.5 to 0.8 s, reference list updated after 0.7 to 1.1 s.
- Zinc (0.9.1 add-in, 0.9.2 test build): 5.6 to 7.2 s and 5.7 to 7.3 s.
- First citation after opening: about the same in both (Zotero's dialog closed after 3.8 to 7.4 s, Zinc finished after 6.5 to 7.0 s).

**Why it matters:** the Word figures on the website and in the README compare Zinc with `citeproc-js` running inside Zinc, in a hidden Word. They say nothing about Zotero's plug-in, and hidden Word hides part of the cost.

**Where to look (not proven):**
- About the first half passes before the document changes: `doc.fields` reads every citation after Enter. Zotero may do this while its dialog is open. `doc.signature` / `expect` could let Zinc read when the sidebar search gets the focus.
- The second half starts when the edit begins. `WordDoc.Begin` switches a visible Print Layout window to Draft view and back; hidden Word does not show what that costs.

**How to apply:** measure Word speed in a visible window against Zotero's plug-in, not only in the hidden harness. Do not publish a Word comparison with Zotero until this is fixed.

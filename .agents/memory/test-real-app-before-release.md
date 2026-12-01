---
name: test-real-app-before-release
description: "Before any Zinc release, install and run the actual packaged app and check it on screen; the UI harness is not enough"
metadata:
  node_type: memory
  type: feedback
  originSessionId: 460da6fb-d510-4c11-aae9-1647385df55b
  modified: 2026-11-23T02:06:03.378Z
---

Always test the actual app before shipping a Zinc release: build the installer, install it (or run the packaged exe), open the real window and look at it (library, item pane, top bar, settings, a PDF, a note), before publishing or offering an update.

**Why:** 0.2.7 (2026-11-22) shipped with the panes drawn ~70 px too high over the menu bar and top bar on Windows. The UI harness had shown the same offset with the custom GPUIX renderer, and it was dismissed as a test-window quirk; unit tests, CI and harness runs on the npm renderer all passed. The user found it in the installed app.

**How to apply:** treat any layout difference between the harness and the real app as a bug until shown otherwise. Run the packaged build with the renderer that ships (the custom Windows addon, see [[gpuix-custom-renderer]]), not only the npm one. Ask the user before showing a window on their screen; otherwise use a hidden desktop and real screenshots of the packaged exe.

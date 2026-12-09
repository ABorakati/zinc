// Ported from Quiet.md (editor/keymap.rs), MIT, (c) 2026 s1dashu, via the GPUIX fork.
//! Actions and key bindings for the note editor (key context `RichText`).
//!
//! The bindings are installed lazily, once per `App`, when the first editor is
//! created (see [`ensure_bound`]), so the app needs no init hook.

use gpui::{actions, App, Global, KeyBinding};

actions!(
    zn_ui_richtext,
    [
        MoveLeft,
        MoveRight,
        MoveUp,
        MoveDown,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        LineStart,
        LineEnd,
        SelectLineStart,
        SelectLineEnd,
        DocStart,
        DocEnd,
        SelectToDocStart,
        SelectToDocEnd,
        Backspace,
        Delete,
        DeleteWordBack,
        DeleteWordForward,
        DeleteToLineStart,
        Enter,
        SoftBreak,
        Tab,
        ShiftTab,
        Escape,
        SelectAll,
        Copy,
        Cut,
        Paste,
        PastePlain,
        Undo,
        Redo,
        Bold,
        Italic,
        Underline,
        Link,
        Paragraph,
        Heading1,
        Heading2,
        Heading3,
        Heading4,
        Heading5,
        Heading6,
        CodeBlock,
        InsertMath,
        InsertRule,
        InsertTable,
        Strike,
    ]
);

/// A binding whose keystroke is built at run time (the strings live for the
/// whole run: the bindings are installed once per app).
fn kb<A: gpui::Action>(keys: String, action: A, context: Option<&str>) -> KeyBinding {
    KeyBinding::new(Box::leak(keys.into_boxed_str()), action, context)
}

pub const KEY_CONTEXT: &str = "RichText";

struct Bound;
impl Global for Bound {}

/// Install the bindings if this `App` has none yet.
pub fn ensure_bound(cx: &mut App) {
    if cx.has_global::<Bound>() {
        return;
    }
    cx.set_global(Bound);
    cx.bind_keys(bindings());
}

/// Install the bindings again after the host cleared the whole key map (it does that to apply
/// changed shortcuts).
pub fn rebind(cx: &mut App) {
    cx.set_global(Bound);
    cx.bind_keys(bindings());
}

/// Every binding. `cmd` is the platform key on macOS and the Windows key
/// elsewhere, so each shortcut is also bound with `ctrl`.
pub fn bindings() -> Vec<KeyBinding> {
    let c = Some(KEY_CONTEXT);
    let mac = zn_ui_theme::tokens::is_macos_platform();
    // Word movement uses alt on macOS and ctrl elsewhere.
    let word = if mac { "alt" } else { "ctrl" };
    let mut b = vec![
        KeyBinding::new("left", MoveLeft, c),
        KeyBinding::new("right", MoveRight, c),
        KeyBinding::new("up", MoveUp, c),
        KeyBinding::new("down", MoveDown, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("shift-up", SelectUp, c),
        KeyBinding::new("shift-down", SelectDown, c),
        kb(format!("{word}-left"), WordLeft, c),
        kb(format!("{word}-right"), WordRight, c),
        kb(format!("{word}-shift-left"), SelectWordLeft, c),
        kb(format!("{word}-shift-right"), SelectWordRight, c),
        KeyBinding::new("home", LineStart, c),
        KeyBinding::new("end", LineEnd, c),
        KeyBinding::new("shift-home", SelectLineStart, c),
        KeyBinding::new("shift-end", SelectLineEnd, c),
        KeyBinding::new("ctrl-home", DocStart, c),
        KeyBinding::new("ctrl-end", DocEnd, c),
        KeyBinding::new("ctrl-shift-home", SelectToDocStart, c),
        KeyBinding::new("ctrl-shift-end", SelectToDocEnd, c),
        KeyBinding::new("escape", Escape, c),
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("shift-backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        kb(format!("{word}-backspace"), DeleteWordBack, c),
        kb(format!("{word}-delete"), DeleteWordForward, c),
        KeyBinding::new("enter", Enter, c),
        KeyBinding::new("shift-enter", SoftBreak, c),
        KeyBinding::new("tab", Tab, c),
        KeyBinding::new("shift-tab", ShiftTab, c),
    ];
    if mac {
        b.extend([
            KeyBinding::new("cmd-left", LineStart, c),
            KeyBinding::new("cmd-right", LineEnd, c),
            KeyBinding::new("cmd-shift-left", SelectLineStart, c),
            KeyBinding::new("cmd-shift-right", SelectLineEnd, c),
            KeyBinding::new("cmd-up", DocStart, c),
            KeyBinding::new("cmd-down", DocEnd, c),
            KeyBinding::new("cmd-shift-up", SelectToDocStart, c),
            KeyBinding::new("cmd-shift-down", SelectToDocEnd, c),
            KeyBinding::new("cmd-backspace", DeleteToLineStart, c),
            KeyBinding::new("ctrl-b", MoveLeft, c),
            KeyBinding::new("ctrl-f", MoveRight, c),
            KeyBinding::new("ctrl-p", MoveUp, c),
            KeyBinding::new("ctrl-n", MoveDown, c),
            KeyBinding::new("ctrl-a", LineStart, c),
            KeyBinding::new("ctrl-e", LineEnd, c),
            KeyBinding::new("ctrl-h", Backspace, c),
            KeyBinding::new("ctrl-d", Delete, c),
        ]);
    } else {
        b.push(KeyBinding::new("ctrl-shift-backspace", DeleteToLineStart, c));
    }
    // macOS keeps ctrl for emacs movement, so shortcuts are cmd only there.
    let primaries: &[&str] = if mac { &["cmd"] } else { &["cmd", "ctrl"] };
    for p in primaries {
        b.extend([
            kb(format!("{p}-a"), SelectAll, c),
            kb(format!("{p}-c"), Copy, c),
            kb(format!("{p}-x"), Cut, c),
            kb(format!("{p}-v"), Paste, c),
            kb(format!("{p}-shift-v"), PastePlain, c),
            kb(format!("{p}-z"), Undo, c),
            kb(format!("{p}-shift-z"), Redo, c),
            kb(format!("{p}-y"), Redo, c),
            kb(format!("{p}-b"), Bold, c),
            kb(format!("{p}-i"), Italic, c),
            kb(format!("{p}-u"), Underline, c),
            kb(format!("{p}-k"), Link, c),
        ]);
        b.extend([
            kb(format!("{p}-alt-0"), Paragraph, c),
            kb(format!("{p}-alt-1"), Heading1, c),
            kb(format!("{p}-alt-2"), Heading2, c),
            kb(format!("{p}-alt-3"), Heading3, c),
            kb(format!("{p}-alt-4"), Heading4, c),
            kb(format!("{p}-alt-5"), Heading5, c),
            kb(format!("{p}-alt-6"), Heading6, c),
            kb(format!("{p}-alt-c"), CodeBlock, c),
            kb(format!("{p}-alt-m"), InsertMath, c),
            kb(format!("{p}-alt-r"), InsertRule, c),
            kb(format!("{p}-alt-t"), InsertTable, c),
            kb(format!("{p}-shift-x"), Strike, c),
        ]);
    }
    if !mac {
        b.extend([
            KeyBinding::new("shift-delete", Cut, c),
            KeyBinding::new("ctrl-insert", Copy, c),
            KeyBinding::new("shift-insert", Paste, c),
        ]);
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bindings_are_valid_keystrokes() {
        // KeyBinding::new panics on a malformed keystroke.
        assert!(bindings().len() > 50);
    }
}

//! Native built-in imports, not interceptors (plugins.rs:255-267). Run with Verus.
//! Manual inventory of permission-bearing effects, not verification of the Rust.
//! One effect per batch change, optional path disclosure and actual network hop.
//! An unsuccessful import can still have made earlier requests. Check those too.
//! Assume correct plugin identity, a snapshot of its grants, correct host matching,
//! pinned connections, isolated private resources and faithful translation of args
//! and effects. No proof of callbacks, UI focus, OS paths, revocation mid-call,
//! manifest validation or dispatch completeness as Rust or the WIT evolves.
use vstd::prelude::*;
verus! {

pub enum Cap {
    Read, Write, Trash, Erase, Paths, Files, AttachmentInfo, FullRead, FullAlias,
    FullWrite, Cite, Styles, FormatAlias, Translate, TranslateAlias, AnRead, AnWrite,
    ClipRead, ClipWrite, Url, OpenAlias, Prefs, Plugins, Mcp, Windows, Theme, Drop,
    ReaderRead, Control, Themes, ReaderUi,
    // Host(h) means some granted pattern matches this particular destination.
    Host(int),
}
use Cap::*;

// Group only calls with identical guards and effects. All other WIT calls
// requiring authority but not implemented (e.g. reader.rotate-pages, extend
// navigation, shell.open-file) end in unavailable, not a permission-free effect.
// Free covers plugin-private operations, public helpers, own cleanup, ordinary
// UI/extend contributions and metadata without a required permission.
pub enum Call {
    Free, Unavailable,
    // host_bridge.rs:651-659: list-libraries, query-items/keys, count-items,
    // get-items/summaries/children, list-collections/tags/saved-searches,
    // get-collection-items, get-saved-search. Path is a separate disclosure.
    Query, Path,
    // 1369-1494: ordinary changes include restore-items (library.wit:416).
    Apply, PatchDeleted, TrashItems, EraseItems, EraseCollection(bool), EraseSearch,
    // 1514-1542: get-info, best-attachment(s), read-file(-all).
    Info, Bytes,
    // 1668-1673: get-content/index-state, search, set-content.
    IndexRead, IndexWrite,
    // 1803-1839,2015-2049: list-styles/get-style-xml, format, list-translators,
    // import-text, export-items. 2268-2307: list/get/image, create/update/remove.
    Style, Format, Translators, Import, Export, AnnotationRead, AnnotationWrite,
    // 2689-2753,2787-2821,3168,3308: send, send-many, send-streamed, download.
    Hop(int, bool), // destination and remaining scheme/port/address checks
    // 3791,3847-3868,3930: handler installed, already confirmed, answer.
    ClipboardRead(bool, bool, bool), ClipboardWrite, OpenUrl,
    // plugins.rs:566,575,616,648,679,702,803,822: get-app/observe(app),
    // register/unregister/list-tools, observe-plugins, register-listener, subscribe.
    AppPref, McpTool, ObservePlugins, Listener, Subscribe,
    // host_ui.rs:2921,2951; host_extend.rs:2290,2322,2330.
    OpenWindow, OverrideTheme, RegisterPanel, RegisterDrop, RegisterDrag,
    // host_reader.rs:525-605,1150: list/get/by-tab/selected, state/selection,
    // outline/labels/page-text and list-themes. 640-1091: open/close/focus,
    // navigate/step, run-command, layout/tool/filter, show/select annotations,
    // clear-selection, sidebar/split/find. 1160-1228: set-choice/save/delete.
    ReaderQuery, ReaderControl, EditTheme,
}
use Call::*;

// Operational gates, including the extended names accepted by require_any_cap.
pub open spec fn passes(c: Call, g: Set<Cap>) -> bool {
    match c {
        Free => true, Unavailable => false,
        Query => g.contains(Read), Path => g.contains(Paths),
        Apply => g.contains(Write),
        PatchDeleted | TrashItems => g.contains(Write) && g.contains(Trash),
        EraseItems | EraseSearch => g.contains(Write) && g.contains(Erase),
        EraseCollection(t) => g.contains(Write) && g.contains(Erase) && (!t || g.contains(Trash)),
        Info => g.contains(Read) || g.contains(Files) || g.contains(AttachmentInfo),
        Bytes => g.contains(Files),
        IndexRead => g.contains(FullRead) || g.contains(FullAlias),
        IndexWrite => g.contains(FullWrite),
        Style => g.contains(Cite) || g.contains(Styles) || g.contains(FormatAlias),
        Format => g.contains(Cite) || g.contains(FormatAlias),
        Translators => g.contains(Translate) || g.contains(TranslateAlias),
        Import => (g.contains(Translate) || g.contains(TranslateAlias)) && g.contains(Write),
        Export => (g.contains(Translate) || g.contains(TranslateAlias)) && g.contains(Read),
        AnnotationRead => g.contains(AnRead), AnnotationWrite => g.contains(AnWrite),
        Hop(h, ok) => ok && g.contains(Host(h)),
        ClipboardRead(hook, prior, yes) => g.contains(ClipRead) && (!hook || prior || yes),
        ClipboardWrite => g.contains(ClipWrite), OpenUrl => g.contains(Url) || g.contains(OpenAlias),
        AppPref => g.contains(Prefs), McpTool => g.contains(Mcp), ObservePlugins => g.contains(Plugins),
        Listener => g.contains(ReaderUi), Subscribe => g.contains(ReaderRead),
        OpenWindow => g.contains(Windows), OverrideTheme => g.contains(Theme),
        RegisterPanel => g.contains(Windows), RegisterDrop | RegisterDrag => g.contains(Drop),
        ReaderQuery => g.contains(ReaderRead), ReaderControl => g.contains(Control),
        EditTheme => g.contains(Themes),
    }
}

// Independent policy: which normalized rights does each effect consume?
pub open spec fn rights(g: Set<Cap>, p: Cap) -> bool {
    g.contains(p) || match p {
        AttachmentInfo => g.contains(Read) || g.contains(Files),
        Styles => g.contains(Cite) || g.contains(FormatAlias),
        Cite => g.contains(FormatAlias), FullRead => g.contains(FullAlias),
        Translate => g.contains(TranslateAlias), Url => g.contains(OpenAlias),
        _ => false,
    }
}

pub open spec fn needs(c: Call, p: Cap) -> bool {
    match c {
        Free | Unavailable => false,
        Query => p == Read, Path => p == Paths, Apply => p == Write,
        TrashItems | PatchDeleted => p == Write || p == Trash,
        EraseItems | EraseSearch => p == Erase || p == Write,
        EraseCollection(t) => p == Erase || p == Write || (t && p == Trash),
        Info => p == AttachmentInfo, Bytes => p == Files,
        IndexRead => p == FullRead, IndexWrite => p == FullWrite,
        Format => p == Cite, Style => p == Styles, Translators => p == Translate,
        Import => p == Translate || p == Write, Export => p == Translate || p == Read,
        AnnotationRead => p == AnRead, AnnotationWrite => p == AnWrite,
        Hop(h, _) => p == Host(h), OpenUrl => p == Url,
        ClipboardRead(..) => p == ClipRead, ClipboardWrite => p == ClipWrite,
        AppPref => p == Prefs, ObservePlugins => p == Plugins, McpTool => p == Mcp,
        OpenWindow | RegisterPanel => p == Windows, RegisterDrag | RegisterDrop => p == Drop,
        OverrideTheme => p == Theme, ReaderQuery | Subscribe => p == ReaderRead,
        ReaderControl => p == Control, EditTheme => p == Themes, Listener => p == ReaderUi,
    }
}

pub proof fn every_gate(c: Call, g: Set<Cap>, p: Cap)
    ensures
        passes(c, g) && needs(c, p) ==> rights(g, p),
        passes(c, g) && c != Free ==> exists|r: Cap| needs(c, r),
{
    match c {
        Free | Unavailable => {},
        Query | Export => { assert(needs(c, Read)); }, Path => { assert(needs(c, Paths)); },
        Apply | PatchDeleted | TrashItems | EraseItems | EraseSearch | EraseCollection(_) | Import => {
            assert(needs(c, Write));
        },
        Info => { assert(needs(c, AttachmentInfo)); }, Bytes => { assert(needs(c, Files)); },
        IndexRead => { assert(needs(c, FullRead)); }, IndexWrite => { assert(needs(c, FullWrite)); },
        Format => { assert(needs(c, Cite)); }, Style => { assert(needs(c, Styles)); },
        Translators => { assert(needs(c, Translate)); }, Hop(h, _) => { assert(needs(c, Host(h))); },
        AnnotationRead => { assert(needs(c, AnRead)); }, AnnotationWrite => { assert(needs(c, AnWrite)); },
        ClipboardRead(..) => { assert(needs(c, ClipRead)); }, ClipboardWrite => { assert(needs(c, ClipWrite)); },
        OpenUrl => { assert(needs(c, Url)); }, AppPref => { assert(needs(c, Prefs)); },
        ObservePlugins => { assert(needs(c, Plugins)); }, McpTool => { assert(needs(c, Mcp)); },
        OpenWindow | RegisterPanel => { assert(needs(c, Windows)); },
        RegisterDrop | RegisterDrag => { assert(needs(c, Drop)); }, OverrideTheme => { assert(needs(c, Theme)); },
        ReaderQuery | Subscribe => { assert(needs(c, ReaderRead)); }, ReaderControl => { assert(needs(c, Control)); },
        EditTheme => { assert(needs(c, Themes)); }, Listener => { assert(needs(c, ReaderUi)); },
    }
}

// The accumulated prefix of accepted effects. Rejection never adds an effect.
pub open spec fn checked(xs: Seq<Call>, g: Set<Cap>) -> bool
    decreases xs.len(),
{
    xs.len() == 0 || (passes(xs.last(), g) && checked(xs.drop_last(), g))
}

pub proof fn every_change_and_redirect(xs: Seq<Call>, g: Set<Cap>, i: int, p: Cap)
    requires checked(xs, g), 0 <= i < xs.len(), needs(xs[i], p),
    ensures rights(g, p),
    decreases xs.len(),
{
    if i == xs.len() - 1 { every_gate(xs[i], g, p); }
    else { every_change_and_redirect(xs.drop_last(), g, i, p); }
}

// lifecycle.wit:803-805 requires BOTH focus and first-read confirmation.
// host_bridge.rs:225,3847-3868: default context, grant, no handler, first
// read while unfocused -> native read attempted (Windows: 3652-3657).
pub open spec fn consent(focus: bool, prior: bool, confirmed: bool) -> bool {
    focus && (prior || confirmed)
}
pub proof fn grant_is_not_session_consent()
    ensures
        passes(ClipboardRead(false, false, false), set![ClipRead]) && !consent(true, false, false),
        passes(ClipboardRead(true, true, false), set![ClipRead]) && !consent(false, true, false),
        !passes(ClipboardRead(true, false, false), set![ClipRead]),
{}

fn main() {}
} // verus!

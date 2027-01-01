//! What a merge and an overwrite decide for each field, file and note.
//!
//! Zinc runs these functions, and Verus proves them: `docs/spikes/verus-zn-sync/copy_rules.rs` reads this very file.
//! `rustc` skips the contracts (`verus_spec`), so Zinc does not depend on Verus. They hold for every input. Keep
//! database, files and JSON out of here, and loops too.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// What the person chose where the two differ.
#[cfg_attr(verus_keep_ghost, verus_verify)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Keep {
    #[default]
    Existing,
    New,
    /// Both files or notes. A field has room for one value only.
    Both,
}

/// How a file or note of the original relates to those of the copy.
#[cfg_attr(verus_keep_ghost, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// One with the same content.
    Same,
    /// Its counterpart has other content.
    Differs,
    Missing,
}

#[cfg_attr(verus_keep_ghost, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// The one in the copy stays, and nothing is added.
    Leave,
    Add,
    /// Adds the new one. The old one goes to the trash after that.
    Replace,
}

/// Whether the person has to decide about a field.
#[cfg_attr(verus_keep_ghost, verus_spec(asks =>
    ensures asks == (!original_empty && !copy_empty && !same),
))]
pub fn field_differs(original_empty: bool, copy_empty: bool, same: bool) -> bool {
    !original_empty && !copy_empty && !same
}

/// Whether a merge writes the original's value into a field of the copy.
#[cfg_attr(verus_keep_ghost, verus_spec(takes =>
    ensures
        // It never empties a field.
        takes ==> !original_empty,
        // It fills an empty one.
        !original_empty && copy_empty ==> takes,
        // It replaces another value only when the person chose that.
        takes && !copy_empty && !same ==> chosen,
        // And then it does.
        chosen && !original_empty ==> takes,
))]
pub fn merge_takes_original(original_empty: bool, copy_empty: bool, same: bool, chosen: bool) -> bool {
    !original_empty && (!field_differs(original_empty, copy_empty, same) || chosen)
}

/// What happens with a file or note of the original. `chosen` counts only for a merge.
#[cfg_attr(verus_keep_ghost, verus_spec(act =>
    ensures
        // What the copy has already is not added again.
        found is Same ==> act is Leave,
        // What it does not have is added.
        found is Missing ==> act is Add,
        // Something of the copy is replaced only by an overwrite, or when the person chose the new one.
        act is Replace ==> found is Differs && (overwrite || chosen is New),
        // After an overwrite the copy has all that the original has.
        overwrite && !(found is Same) ==> !(act is Leave),
        // A merge does what was chosen.
        !overwrite && found is Differs ==> (chosen is Existing <==> act is Leave) && (chosen is Both <==> act is Add),
))]
pub fn piece_act(found: Found, overwrite: bool, chosen: Keep) -> Act {
    match found {
        Found::Same => Act::Leave,
        Found::Missing => Act::Add,
        Found::Differs if overwrite => Act::Replace,
        Found::Differs => match chosen {
            Keep::Existing => Act::Leave,
            Keep::New => Act::Replace,
            Keep::Both => Act::Add,
        },
    }
}

/// A file or note of the copy, when all that is new has been added.
#[cfg_attr(verus_keep_ghost, verus_verify)]
#[derive(Debug, Clone, Copy)]
pub struct Old {
    /// The original has one with the same content.
    pub same: bool,
    /// A new one took its place ([`Act::Replace`]), and is stored.
    pub replaced: bool,
    /// Notes and AI notes count only if the person ticked them.
    pub wanted: bool,
    pub is_file: bool,
}

/// Whether it goes to the trash. `files_left_out`: a file of the original could not be copied.
#[cfg_attr(verus_keep_ghost, verus_spec(trash =>
    ensures
        // A merge moves only what it replaced, and a new one is there for it.
        trash && !overwrite ==> old.replaced,
        // What the original has too stays.
        old.same ==> !trash,
        // Notes that the person did not tick stay, unless a new one took their place.
        trash && !old.wanted ==> old.replaced,
        // When a file could not be copied, no file goes without a new one.
        trash && old.is_file && files_left_out ==> old.replaced,
        // Otherwise an overwrite leaves only what the original has.
        overwrite && old.wanted && !old.same && !(old.is_file && files_left_out) ==> trash,
))]
pub fn goes_to_trash(old: Old, overwrite: bool, files_left_out: bool) -> bool {
    !old.same && (old.replaced || (overwrite && old.wanted && !(old.is_file && files_left_out)))
}

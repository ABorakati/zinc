//! Proofs about the code that decides what merging and overwriting do. This is not a model:
//! Verus reads the file that Zinc is built from.
//!
//!   verus docs/spikes/verus-zn-sync/copy_rules.rs
use vstd::prelude::*;

#[path = "../../../core/native/crates/zn-connector/src/additems/copy_to_library/rules.rs"]
mod rules;

fn main() {
}

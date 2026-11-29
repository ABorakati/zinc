//! GPUI-free rich text core for the `<richtext>` element: a document model,
//! the editing engine, and a ProseMirror JSON bridge for Zotero's note schema.

pub mod commands;
pub mod editor;
#[cfg(any(test, feature = "fuzz"))]
pub mod fuzz;
pub mod html;
pub mod model;
pub mod pm;

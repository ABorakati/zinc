//! Table editing in the note editor: toolbar commands (`table…` names of
//! [`crate::RichTextEditor::run_command`]) and selecting a rectangle of cells
//! by dragging or shift-clicking from one cell into another.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{Bounds, Pixels, Point};
use serde_json::Value;
use zn_richtext::editor::core::Core;
use zn_richtext::editor::table_ops::{CellSel, CellSelKind};
use zn_richtext::model::{BlockId, ColorName};

use crate::editor::RichTextEditor;

/// Painted box of every table cell, by (table, row, column).
pub type CellBoundsMap = Rc<RefCell<HashMap<(BlockId, usize, usize), Bounds<Pixels>>>>;

#[derive(Clone, Debug, PartialEq)]
pub enum TableAction {
    InsertRow { after: bool },
    InsertColumn { after: bool },
    DeleteRow,
    DeleteColumn,
    DeleteTable,
    Merge,
    Split,
    ToggleHeaderRow,
    ToggleHeaderColumn,
    EqualWidths,
    Background(Option<String>),
}

/// The action a `table…` command name stands for.
pub fn action_for(name: &str, args: &Value) -> Option<TableAction> {
    Some(match name {
        "tableInsertRowAbove" => TableAction::InsertRow { after: false },
        "tableInsertRowBelow" => TableAction::InsertRow { after: true },
        "tableInsertColumnLeft" => TableAction::InsertColumn { after: false },
        "tableInsertColumnRight" => TableAction::InsertColumn { after: true },
        "tableDeleteRow" => TableAction::DeleteRow,
        "tableDeleteColumn" => TableAction::DeleteColumn,
        "tableDelete" => TableAction::DeleteTable,
        "tableMerge" => TableAction::Merge,
        "tableSplit" => TableAction::Split,
        "tableToggleHeaderRow" => TableAction::ToggleHeaderRow,
        "tableToggleHeaderColumn" => TableAction::ToggleHeaderColumn,
        "tableEqualWidths" => TableAction::EqualWidths,
        "tableSetBackground" => TableAction::Background(args["color"].as_str().map(String::from)),
        _ => return None,
    })
}

/// The table the caret or the selected cells are in, with the slots they cover.
struct Ctx {
    table: BlockId,
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
}

fn context(core: &Core) -> Option<Ctx> {
    if let Some((table, r)) = core.cell_range() {
        return Some(Ctx { table, top: r.top, bottom: r.bottom, left: r.left, right: r.right });
    }
    let (table, r, c) = core.cell_of(core.sel.head.block)?;
    let cell = core.table(table)?.rows.get(r)?.get(c)?;
    Some(Ctx {
        table,
        top: r,
        bottom: r + cell.rowspan.max(1) as usize - 1,
        left: c,
        right: c + cell.colspan.max(1) as usize - 1,
    })
}

/// Runs a table action on the table at the caret. False when the caret is not
/// in a table or the action does not apply (merging a single cell).
pub fn apply(core: &mut Core, action: &TableAction) -> bool {
    let Some(Ctx { table, top, bottom, left, right }) = context(core) else { return false };
    let rows = core.table(table).map_or(0, |t| t.rows.len());
    let select = |core: &mut Core, anchor: (usize, usize), head: (usize, usize), kind: CellSelKind| {
        core.select_cells(CellSel { table, anchor, head, kind });
    };
    match action {
        TableAction::InsertRow { after } => core.table_insert(table, false, if *after { bottom + 1 } else { top }),
        TableAction::InsertColumn { after } => core.table_insert(table, true, if *after { right + 1 } else { left }),
        TableAction::DeleteRow => {
            select(core, (top, 0), (bottom, 0), CellSelKind::Rows);
            core.table_delete_selected();
        }
        TableAction::DeleteColumn => {
            select(core, (0, left), (0, right), CellSelKind::Cols);
            core.table_delete_selected();
        }
        TableAction::DeleteTable => {
            select(core, (0, 0), (rows.saturating_sub(1), 0), CellSelKind::Rows);
            core.table_delete_selected();
        }
        TableAction::Merge => {
            if core.cell_sel.is_none() || core.selected_cells().len() < 2 {
                return false;
            }
            core.table_merge();
        }
        TableAction::Split => {
            if core.cell_sel.is_none() {
                select(core, (top, left), (top, left), CellSelKind::Range);
            }
            if core.merged_selected().is_none() {
                return false;
            }
            core.table_unmerge();
        }
        TableAction::ToggleHeaderRow => core.table_toggle_header_row(table),
        TableAction::ToggleHeaderColumn => core.table_toggle_header_col(table),
        TableAction::EqualWidths => core.table_distribute(table),
        TableAction::Background(color) => {
            let made = core.cell_sel.is_none();
            if made {
                select(core, (top, left), (top, left), CellSelKind::Range);
            }
            core.table_set_bg(color.clone().map(ColorName));
            if made {
                core.cell_sel = None;
            }
        }
    }
    true
}

impl RichTextEditor {
    /// The table cell (its top-left slot) under a window point.
    fn cell_under(&self, table: BlockId, p: Point<Pixels>) -> Option<(usize, usize)> {
        let t = self.core.table(table)?;
        let bounds = self.cell_bounds.borrow();
        t.cells().map(|(r, c, _)| (r, c)).find(|&(r, c)| bounds.get(&(table, r, c)).is_some_and(|b| b.contains(&p)))
    }

    /// A drag or shift-click from the anchor's table cell into another cell
    /// of the same table selects the rectangle of cells. True when the point
    /// belongs to a cell selection (the caller then skips text selection).
    pub(crate) fn extend_cells_to(&mut self, p: Point<Pixels>) -> bool {
        let (table, ar, ac) = match self.core.cell_sel {
            Some(s) => (s.table, s.anchor.0, s.anchor.1),
            None => match self.core.cell_of(self.core.sel.anchor.block) {
                Some(x) => x,
                None => return false,
            },
        };
        let Some((r, c)) = self.cell_under(table, p) else { return self.core.cell_sel.is_some() };
        if (r, c) == (ar, ac) {
            // Back in the first cell: plain text selection again.
            self.core.cell_sel = None;
            return false;
        }
        let sel = CellSel { table, anchor: (ar, ac), head: (r, c), kind: CellSelKind::Range };
        if self.core.cell_sel != Some(sel) {
            self.core.select_cells(sel);
            self.marked = None;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zn_richtext::editor::core::{Pos, Selection};
    use zn_richtext::model::{Block, BlockKind, Document, RichText, Table, TableCell};

    fn table_core(rows: usize, cols: usize) -> (Core, BlockId) {
        let t = Table {
            col_widths: vec![Table::DEFAULT_WIDTH; cols],
            header_rows: 1,
            header_col: false,
            rows: (0..rows).map(|_| (0..cols).map(|_| TableCell::empty()).collect()).collect(),
        };
        let b = Block::new(BlockKind::Table(t), RichText::default());
        let id = b.id;
        let mut core = Core::new(Document { blocks: vec![b, Block::text("after")] });
        let first = core.units()[0].id;
        core.sel = Selection::caret(Pos::new(first, 0));
        (core, id)
    }

    #[test]
    fn typing_in_a_cell_edits_that_cell() {
        let (mut core, id) = table_core(2, 2);
        core.insert_text("hi");
        assert_eq!(core.table(id).unwrap().rows[0][0].blocks[0].text.text, "hi");
        assert_eq!(core.table(id).unwrap().rows[0][1].blocks[0].text.text, "");
    }

    #[test]
    fn row_and_column_commands_change_the_grid() {
        let (mut core, id) = table_core(2, 2);
        assert!(apply(&mut core, &TableAction::InsertRow { after: true }));
        assert_eq!(core.table(id).unwrap().rows.len(), 3);
        assert!(apply(&mut core, &TableAction::InsertColumn { after: true }));
        assert_eq!(core.table(id).unwrap().ncols(), 3);
        assert!(apply(&mut core, &TableAction::ToggleHeaderRow));
        assert_eq!(core.table(id).unwrap().header_rows, 0);
        assert!(apply(&mut core, &TableAction::DeleteColumn));
        assert_eq!(core.table(id).unwrap().ncols(), 2);
        assert!(apply(&mut core, &TableAction::DeleteRow));
        assert_eq!(core.table(id).unwrap().rows.len(), 2);
    }

    #[test]
    fn merge_needs_a_cell_selection_and_background_applies_to_the_caret_cell() {
        let (mut core, id) = table_core(2, 2);
        assert!(!apply(&mut core, &TableAction::Merge));
        assert!(apply(&mut core, &TableAction::Background(Some("#ffd40055".into()))));
        assert_eq!(core.table(id).unwrap().rows[0][0].bg, Some(ColorName("#ffd40055".into())));
        core.select_cells(CellSel { table: id, anchor: (0, 0), head: (0, 1), kind: CellSelKind::Range });
        assert!(apply(&mut core, &TableAction::Merge));
        assert_eq!(core.table(id).unwrap().rows[0][0].colspan, 2);
        assert!(apply(&mut core, &TableAction::Split));
        assert_eq!(core.table(id).unwrap().rows[0][0].colspan, 1);
    }

    #[test]
    fn delete_table_and_names() {
        let (mut core, id) = table_core(2, 2);
        assert!(apply(&mut core, &TableAction::DeleteTable));
        assert!(core.table(id).is_none());
        assert_eq!(action_for("tableMerge", &json!({})), Some(TableAction::Merge));
        assert_eq!(action_for("tableSetBackground", &json!({ "color": "red" })), Some(TableAction::Background(Some("red".into()))));
        assert!(action_for("toggleBold", &json!({})).is_none());
        let (mut other, _) = table_core(1, 1);
        let after = other.units().last().unwrap().id;
        other.sel = Selection::caret(Pos::new(after, 0));
        assert!(!apply(&mut other, &TableAction::DeleteRow));
    }
}

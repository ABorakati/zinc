//! Pointer selection over the chat's own flow layout (answers with citation chips), which Ely's
//! markdown selection does not draw. One message has a selection at a time.

use std::{cell::Cell, cmp::Ordering, ops::Range, rc::Rc};

use gpui::{Bounds, Pixels, Point, SharedString, TextLayout, px};

/// One run of selectable text in a message, in reading order.
pub(crate) struct Piece {
    /// What separates it from the piece before it when both are copied.
    pub lead: String,
    /// What is copied: for a citation chip, its label in parentheses.
    pub text: SharedString,
    pub at: PieceAt,
}

/// Where a piece is drawn.
pub(crate) enum PieceAt {
    Text(TextLayout),
    /// A chip or a code block: its bounds, filled when it is laid out.
    Whole(Rc<Cell<Bounds<Pixels>>>),
}

impl Piece {
    fn bounds(&self) -> Bounds<Pixels> {
        match &self.at {
            PieceAt::Text(layout) => layout.bounds(),
            PieceAt::Whole(bounds) => bounds.get(),
        }
    }
}

/// A place in the text: a byte offset in a piece.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Spot {
    pub piece: usize,
    pub offset: usize,
}

#[derive(Default)]
pub(crate) struct Selection {
    /// The id of the message it is in.
    pub row: SharedString,
    pub anchor: Spot,
    pub head: Spot,
    pub dragging: bool,
}

impl Selection {
    /// The selected ends in reading order, when `row` has something selected.
    pub fn span(&self, row: &str) -> Option<(Spot, Spot)> {
        (self.row.as_ref() == row && self.anchor != self.head)
            .then(|| (self.anchor.min(self.head), self.anchor.max(self.head)))
    }
}

/// The bytes of piece `k`, holding `text`, that are inside `span`.
pub(crate) fn part(span: Option<(Spot, Spot)>, k: usize, text: &str) -> Range<usize> {
    let Some((from, to)) = span else {
        return 0..0;
    };
    if k < from.piece || k > to.piece {
        return 0..0;
    }
    // A streaming answer can change under a selection: stay on a character.
    let floor = |i: usize| {
        let mut i = i.min(text.len());
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let start = if k == from.piece {
        floor(from.offset)
    } else {
        0
    };
    let end = if k == to.piece {
        floor(to.offset)
    } else {
        text.len()
    };
    start..end.max(start)
}

/// The text inside `span`.
pub(crate) fn copied(pieces: &[Piece], span: (Spot, Spot)) -> Option<String> {
    let mut out = String::new();
    for (k, piece) in pieces
        .iter()
        .enumerate()
        .take(span.1.piece.saturating_add(1))
        .skip(span.0.piece)
    {
        let range = part(Some(span), k, &piece.text);
        if !out.is_empty() {
            out.push_str(&piece.lead);
        }
        out.push_str(&piece.text[range]);
    }
    (!out.is_empty()).then_some(out)
}

/// The place in the text nearest to `position`: the closest line first, then the closest piece on it.
pub(crate) fn spot(pieces: &[Piece], position: Point<Pixels>) -> Option<Spot> {
    let gap =
        |at: Pixels, low: Pixels, high: Pixels| f32::from((low - at).max(at - high).max(px(0.)));
    let distance = |b: &Bounds<Pixels>| {
        (
            gap(position.y, b.top(), b.bottom()),
            gap(position.x, b.left(), b.right()),
        )
    };
    let (piece, bounds) = pieces
        .iter()
        .map(Piece::bounds)
        .enumerate()
        .filter(|(_, b)| b.size.width > px(0.) || b.size.height > px(0.))
        .min_by(|a, b| {
            distance(&a.1)
                .partial_cmp(&distance(&b.1))
                .unwrap_or(Ordering::Equal)
        })
        .or_else(|| {
            pieces
                .iter()
                .map(Piece::bounds)
                .enumerate()
                .min_by(|a, b| {
                    distance(&a.1)
                        .partial_cmp(&distance(&b.1))
                        .unwrap_or(Ordering::Equal)
                })
        })?;
    // Above or below all of the text: its start or its end.
    let (mut top, mut bottom) = (bounds.top(), bounds.bottom());
    for b in pieces.iter().map(Piece::bounds).filter(|b| b.size.height > px(0.)) {
        (top, bottom) = (top.min(b.top()), bottom.max(b.bottom()));
    }
    if position.y < top {
        return Some(Spot::default());
    }
    if position.y > bottom {
        let last = pieces.len() - 1;
        return Some(Spot { piece: last, offset: pieces[last].text.len() });
    }
    let len = pieces[piece].text.len();
    let offset = if position.y < bounds.top() {
        0
    } else if position.y > bounds.bottom() {
        len
    } else if position.x <= bounds.left() {
        0
    } else if position.x >= bounds.right() {
        len
    } else {
        match &pieces[piece].at {
            PieceAt::Text(layout) => layout.index_for_position(position).unwrap_or_else(|i| i),
            PieceAt::Whole(_) if position.x < bounds.center().x => 0,
            PieceAt::Whole(_) => len,
        }
    };
    Some(Spot { piece, offset })
}

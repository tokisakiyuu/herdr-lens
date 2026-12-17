//! Projection between preview rows and a display that includes inline review cards.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Inserts variable-height cards into the viewport coordinate space while keeping
/// content row indices stable for navigation, line numbers, and review anchors.
pub(super) struct Projection {
    pub cards: Vec<Card>,
    pub len: usize,
}

pub(super) struct Card {
    pub after: usize,
    pub top: usize,
    pub height: usize,
    pub content: CardContent,
}

pub(super) enum CardContent {
    Comment {
        selection: usize,
        label: String,
        lines: Vec<String>,
    },
    Editor,
}

pub(super) enum DisplayRow {
    Content(usize),
    Card(usize),
}

impl Projection {
    pub fn new(
        content_len: usize,
        cards: impl IntoIterator<Item = (usize, CardContent, usize)>,
    ) -> Self {
        let mut extra = 0;
        let cards = cards
            .into_iter()
            .map(|(after, content, height)| {
                let top = after + 1 + extra;
                extra += height;
                Card {
                    after,
                    top,
                    height,
                    content,
                }
            })
            .collect();
        Self {
            cards,
            len: content_len + extra,
        }
    }

    pub fn content_position(&self, row: usize) -> usize {
        let before = self.cards.partition_point(|card| card.after < row);
        let extra = before
            .checked_sub(1)
            .map_or(0, |index| self.cards[index].extra_after());
        row + extra
    }

    pub fn row_at(&self, position: usize) -> DisplayRow {
        let before = self.cards.partition_point(|card| card.top <= position);
        if let Some(index) = before.checked_sub(1) {
            let card = &self.cards[index];
            if position < card.top + card.height {
                return DisplayRow::Card(index);
            }
            return DisplayRow::Content(position - card.extra_after());
        }
        DisplayRow::Content(position)
    }

    pub fn content_near(&self, position: usize, forward: bool) -> usize {
        match self.row_at(position) {
            DisplayRow::Content(row) => row,
            DisplayRow::Card(index) => self.cards[index].after + usize::from(forward),
        }
    }
}

impl Card {
    fn extra_after(&self) -> usize {
        self.top + self.height - (self.after + 1)
    }
}

pub(in crate::ui) fn wrap_comment(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for symbol in line.graphemes(true) {
            let size = symbol.width();
            if used > 0 && used + size > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            if size > width {
                row.push('�');
                used += 1;
            } else {
                row.push_str(symbol);
                used += size;
            }
        }
        rows.push(row);
    }
    rows
}

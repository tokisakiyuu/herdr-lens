//! Incremental smart-case preview search, match navigation, and highlight styling.

use std::{borrow::Cow, ops::Range};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use regex::RegexBuilder;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::theme;

#[derive(Debug, PartialEq, Eq)]
struct Hit {
    row: usize,
    bytes: Range<usize>,
}

#[derive(Default)]
pub(super) struct Search {
    query: String,
    pub editing: bool,
    anchor: usize,
    hits: Vec<Hit>,
    current: usize,
}

pub(super) enum Action {
    Unhandled,
    Consumed,
    Rebuild,
    Jump,
}

fn prompt(query: &str, hits: &str, width: usize, editing: bool) -> (String, Option<u16>) {
    let suffix = format!(" · {hits}");
    let suffix = if editing && width <= suffix.width() + 2 {
        ""
    } else {
        suffix.as_str()
    };
    let reserved = suffix.width().max(usize::from(editing));
    let available = width.saturating_sub(reserved + 2);
    let prefix = format!(" /{}", theme::elide_left(query, available));
    let cursor = (editing && width > 0).then(|| prefix.width().min(width - 1) as u16);
    (format!("{prefix}{suffix}"), cursor)
}

impl Search {
    pub fn has_matches(&self) -> bool {
        !self.hits.is_empty()
    }

    pub fn is_active(&self) -> bool {
        self.editing || !self.query.is_empty()
    }

    pub fn clear(&mut self) -> bool {
        if self.is_active() {
            *self = Self::default();
            true
        } else {
            false
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, row: usize) -> Action {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        if self.editing {
            if key.kind == KeyEventKind::Release {
                return Action::Consumed;
            }
            match key.code {
                KeyCode::Enter if key.kind == KeyEventKind::Press => self.editing = false,
                KeyCode::Esc if key.kind == KeyEventKind::Press => {
                    self.clear();
                }
                KeyCode::Backspace => {
                    if let Some((offset, _)) = self.query.grapheme_indices(true).next_back() {
                        self.query.truncate(offset);
                        return Action::Rebuild;
                    }
                }
                KeyCode::Char(ch) if plain && !ch.is_control() => {
                    self.query.push(ch);
                    return Action::Rebuild;
                }
                _ => {}
            }
            return Action::Consumed;
        }
        if !plain || key.kind == KeyEventKind::Release {
            return Action::Unhandled;
        }
        match key.code {
            KeyCode::Char('/') if key.kind == KeyEventKind::Press => {
                self.clear();
                self.anchor = row;
                self.editing = true;
                Action::Consumed
            }
            KeyCode::Char(ch @ ('n' | 'N')) if self.has_matches() => {
                self.step(row, ch == 'n');
                Action::Jump
            }
            KeyCode::Esc if key.kind == KeyEventKind::Press && self.clear() => Action::Consumed,
            _ => Action::Unhandled,
        }
    }

    pub fn rebuild(&mut self, rows: impl IntoIterator<Item = impl AsRef<str>>) {
        self.hits.clear();
        self.current = 0;
        if self.query.is_empty() {
            return;
        }
        let Ok(pattern) = RegexBuilder::new(&regex::escape(&self.query))
            .case_insensitive(!self.query.chars().any(char::is_uppercase))
            .build()
        else {
            return;
        };
        for (row, text) in rows.into_iter().enumerate() {
            self.hits
                .extend(pattern.find_iter(text.as_ref()).map(|hit| Hit {
                    row,
                    bytes: hit.range(),
                }));
        }
        let next = self.hits.partition_point(|hit| hit.row < self.anchor);
        if next < self.hits.len() {
            self.current = next;
        }
    }

    pub fn reanchor(&mut self, row: usize) {
        self.anchor = row;
    }

    fn step(&mut self, row: usize, forward: bool) {
        let next = if self.hits[self.current].row == row {
            if forward {
                self.current + 1
            } else {
                self.current.checked_sub(1).unwrap_or(self.hits.len() - 1)
            }
        } else if forward {
            self.hits.partition_point(|hit| hit.row <= row)
        } else {
            self.hits
                .partition_point(|hit| hit.row < row)
                .checked_sub(1)
                .unwrap_or(self.hits.len() - 1)
        };
        self.current = next % self.hits.len();
    }

    pub fn active_row(&self) -> Option<usize> {
        self.hits.get(self.current).map(|hit| hit.row)
    }

    pub fn horizontal(&self, line: &str, left: u16, width: u16) -> u16 {
        let Some(hit) = self.hits.get(self.current) else {
            return left;
        };
        let start = line[..hit.bytes.start].width();
        let end = line[..hit.bytes.end].width();
        let width = usize::from(width);
        if start < usize::from(left) || end > usize::from(left) + width {
            let margin = width.saturating_sub(end - start).min(4);
            u16::try_from(start.saturating_sub(margin)).unwrap_or(u16::MAX)
        } else {
            left
        }
    }

    pub fn status(&self, width: usize) -> Option<(String, Option<u16>)> {
        if !self.is_active() {
            return None;
        }
        let count = self.hits.len();
        let current = if count == 0 { 0 } else { self.current + 1 };
        Some(prompt(
            &self.query,
            &format!("{current}/{count}"),
            width,
            self.editing,
        ))
    }

    pub fn highlight(&self, row: usize, line: &mut Line<'_>) {
        let start = self.hits.partition_point(|hit| hit.row < row);
        if self.hits.get(start).is_none_or(|hit| hit.row != row) {
            return;
        }
        let mut index = start;
        let mut offset = 0;
        let mut output = Vec::new();
        for span in std::mem::take(&mut line.spans) {
            let end = offset + span.content.len();
            let mut position = offset;
            while let Some(hit) = self
                .hits
                .get(index)
                .filter(|hit| hit.row == row && hit.bytes.start < end)
            {
                let first = hit.bytes.start.max(position);
                let last = hit.bytes.end.min(end);
                push_span(
                    &mut output,
                    &span,
                    position - offset..first - offset,
                    span.style,
                );
                let highlight = if index == self.current {
                    Style::new().fg(theme::BASE).bg(theme::AMBER).bold()
                } else {
                    Style::new().bg(Color::Rgb(78, 66, 38)).fg(theme::AMBER)
                };
                let style = span
                    .style
                    .patch(highlight)
                    .remove_modifier(Modifier::DIM | Modifier::REVERSED | Modifier::HIDDEN);
                push_span(&mut output, &span, first - offset..last - offset, style);
                position = last;
                if hit.bytes.end > end {
                    break;
                }
                index += 1;
            }
            push_span(
                &mut output,
                &span,
                position - offset..end - offset,
                span.style,
            );
            offset = end;
        }
        line.spans = output;
    }
}

fn push_span<'a>(output: &mut Vec<Span<'a>>, span: &Span<'a>, range: Range<usize>, style: Style) {
    if !range.is_empty() {
        let text = match &span.content {
            Cow::Borrowed(text) => Cow::Borrowed(&text[range]),
            Cow::Owned(text) => Cow::Owned(text[range].to_owned()),
        };
        output.push(Span::styled(text, style));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_literal_unicode_with_smart_case_and_wraps_in_both_directions() {
        let mut search = Search {
            query: "é.a".into(),
            anchor: 1,
            ..Search::default()
        };
        let rows = ["é.a", "É.A and é.a", "éza"];
        search.rebuild(rows);
        assert_eq!(search.status(40), Some((" /é.a · 2/3".into(), None)));
        search.step(1, true);
        assert_eq!(search.current, 2);
        search.step(1, true);
        assert_eq!(search.current, 0);
        search.step(0, false);
        assert_eq!(search.current, 2);

        search.query = "É.A".into();
        search.rebuild(rows);
        assert_eq!(search.status(40), Some((" /É.A · 1/1".into(), None)));
        assert_eq!(search.active_row(), Some(1));
    }

    #[test]
    fn highlights_matches_across_style_spans() {
        let mut search = Search {
            query: "foo".into(),
            ..Search::default()
        };
        search.rebuild(["foo foo"]);
        let mut line = Line::from(vec![
            Span::styled("f", Style::new().fg(theme::GREEN)),
            Span::styled("oo foo", Style::new().fg(theme::BLUE)),
        ]);
        search.highlight(0, &mut line);
        assert_eq!(
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "foo foo"
        );
        assert_eq!(line.spans[0].style.bg, Some(theme::AMBER));
        assert_eq!(line.spans[1].style.bg, Some(theme::AMBER));
        assert_eq!(line.spans[2].style.fg, Some(theme::BLUE));
        assert_eq!(line.spans[3].style.bg, Some(Color::Rgb(78, 66, 38)));
    }
}

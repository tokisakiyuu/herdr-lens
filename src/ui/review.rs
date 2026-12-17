//! Global review queue overlay and navigation to queued files and ranges.

use std::path::Path;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use super::{comment, display_text, theme};

pub(super) struct Item<'a> {
    pub path: &'a Path,
    pub range: Option<(usize, usize)>,
    pub comment: Option<&'a str>,
}

#[derive(Default)]
pub(super) struct ReviewList {
    pub selected: usize,
    pub area: Rect,
    body: Rect,
    offset: usize,
    visible: usize,
}

impl ReviewList {
    pub fn move_selection(&mut self, delta: isize, count: usize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(count.saturating_sub(1));
    }

    pub fn item_at(&self, at: Position) -> Option<usize> {
        if !self.body.contains(at) {
            return None;
        }
        let row = usize::from(at.y - self.body.y) / 2;
        (row < self.visible).then_some(self.offset + row)
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        items: &[Item<'_>],
        base: Option<&Path>,
        status: Option<&str>,
    ) {
        let bounds = frame.area();
        let width = bounds.width.saturating_sub(2).min(74);
        let content_width = usize::from(width.saturating_sub(2));
        let hint = "Enter jump · x remove · S send · Esc close";
        let hints = if hint.width() <= content_width || bounds.height < 7 {
            vec![hint]
        } else {
            vec!["Enter jump · x remove", "S send · Esc close"]
        };
        let status_rows = status.map_or_else(Vec::new, |status| {
            theme::wrap_text(&display_text(status), content_width, 2)
        });
        let footer_height = (hints.len() + status_rows.len()) as u16;
        let height = 1 + (items.len().clamp(1, 9) * 2) as u16 + footer_height;
        self.area = theme::centered(
            bounds,
            width,
            height.min(bounds.height.saturating_sub(2).max(1)),
        );
        theme::paint(frame, self.area, theme::MODAL);
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(footer_height.min(self.area.height.saturating_sub(3))),
        ])
        .areas(self.area);
        theme::paint(frame, header, theme::MODAL_BAR);
        frame.render_widget(
            Line::styled(
                format!("Review queue ({})", items.len()),
                Style::new().fg(theme::CYAN).bold(),
            ),
            theme::inset(header, 1, 0),
        );

        self.body = theme::inset(body, 1, 0);
        let page = (usize::from(self.body.height) / 2).max(1);
        self.selected = self.selected.min(items.len().saturating_sub(1));
        self.offset = self
            .offset
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(page))
            .min(items.len().saturating_sub(page));
        self.visible = 0;
        for (row, item) in items.iter().skip(self.offset).take(page).enumerate() {
            let area = Rect::new(
                self.body.x,
                self.body.y + (row * 2) as u16,
                self.body.width,
                self.body.height.saturating_sub((row * 2) as u16).min(2),
            );
            if area.is_empty() {
                break;
            }
            self.visible += 1;
            if self.offset + row == self.selected {
                frame.buffer_mut().set_style(area, theme::SELECTION);
            }
            let label = comment::reference_label(item.path, base, item.range);
            let label = theme::elide_left(&label, usize::from(area.width));
            frame.render_widget(
                Line::styled(
                    label,
                    Style::new()
                        .fg(if self.offset + row == self.selected {
                            theme::AMBER
                        } else {
                            theme::CYAN
                        })
                        .bold(),
                ),
                Rect { height: 1, ..area },
            );
            if area.height == 2 {
                let (text, color) = item.comment.map_or_else(
                    || ("citation".into(), theme::MODAL_MUTED),
                    |comment| (display_text(comment), theme::TEXT),
                );
                let summary = theme::wrap_text(text.trim(), usize::from(area.width), 1);
                let line = summary.into_iter().next().unwrap_or_default();
                frame.render_widget(
                    Line::styled(line, Style::new().fg(color)),
                    Rect {
                        y: area.y + 1,
                        height: 1,
                        ..area
                    },
                );
            }
        }
        if items.is_empty() {
            frame.render_widget(
                Line::styled(
                    "Nothing queued for review.",
                    Style::new().fg(theme::MODAL_MUTED),
                ),
                self.body,
            );
        }
        let footer = theme::inset(footer, 1, 0);
        for (row, span) in status_rows
            .into_iter()
            .map(|row| Span::styled(row, Style::new().fg(theme::AMBER)))
            .chain(
                hints
                    .into_iter()
                    .map(|hint| Span::styled(hint, Style::new().fg(theme::TEXT))),
            )
            .take(usize::from(footer.height))
            .enumerate()
        {
            frame.render_widget(
                Line::from(span),
                Rect {
                    y: footer.y + row as u16,
                    height: 1,
                    ..footer
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn hit_testing_tracks_the_scrolled_viewport_and_ignores_the_footer() {
        let paths: Vec<_> = (0..12)
            .map(|index| PathBuf::from(format!("{index}.rs")))
            .collect();
        let items: Vec<_> = paths
            .iter()
            .map(|path| Item {
                path,
                range: None,
                comment: None,
            })
            .collect();
        let mut terminal = Terminal::new(TestBackend::new(36, 10)).unwrap();
        let mut queue = ReviewList::default();
        terminal
            .draw(|frame| queue.draw(frame, &items, None, None))
            .unwrap();
        assert_eq!(
            queue.item_at(Position::new(queue.body.x, queue.body.y)),
            Some(0)
        );

        queue.move_selection(9, items.len());
        terminal
            .draw(|frame| queue.draw(frame, &items, None, None))
            .unwrap();
        let last_visible = queue.visible - 1;
        let y = queue.body.y + (last_visible * 2) as u16;
        let hit = Position::new(queue.body.x, y);
        assert_eq!(queue.item_at(hit), Some(9));
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(queue.area.x, queue.area.y)].bg, theme::MODAL_BAR);
        assert_eq!(buffer[hit].fg, theme::AMBER);
        assert_eq!(buffer[(hit.x, hit.y + 1)].fg, theme::MODAL_MUTED);
        assert_eq!(
            queue.item_at(Position::new(queue.body.x, queue.body.bottom())),
            None
        );
    }
}

//! Shared palette and layout helpers for Unicode-safe terminal rendering.

use ratatui::{
    Frame,
    buffer::{Buffer, CellDiffOption, CellWidth},
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::Clear,
};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub const NARROW_WIDTH: u16 = 76;

pub const BASE: Color = Color::Rgb(0x1a, 0x1b, 0x26);
pub const PANEL: Color = Color::Rgb(0x1f, 0x23, 0x35);
pub const MODAL: Color = Color::Rgb(0x32, 0x38, 0x52);
pub const MODAL_BAR: Color = Color::Rgb(0x3b, 0x42, 0x61);
pub const MODAL_MUTED: Color = Color::Rgb(0x9f, 0xa9, 0xcd);
pub const BAR: Color = Color::Rgb(0x24, 0x28, 0x3b);
pub const LINE_CURSOR: Color = Color::Rgb(54, 65, 102);
pub const LINE_SELECTION: Color = Color::Rgb(38, 51, 86);
pub const SELECTED: Color = Color::Rgb(0x2e, 0x3c, 0x64);
pub const MUTED: Color = Color::Rgb(0x56, 0x5f, 0x89);
pub const TEXT: Color = Color::Rgb(0xc0, 0xca, 0xf5);
pub const BLUE: Color = Color::Rgb(0x7a, 0xa2, 0xf7);
pub const CYAN: Color = Color::Rgb(0x7d, 0xcf, 0xff);
pub const GREEN: Color = Color::Rgb(0x9e, 0xce, 0x6a);
pub const AMBER: Color = Color::Rgb(0xe0, 0xaf, 0x68);
pub const RED: Color = Color::Rgb(0xf7, 0x76, 0x8e);

pub const CURSOR_NUMBER: Style = Style::new().fg(BASE).bg(CYAN).add_modifier(Modifier::BOLD);
pub const SELECTION: Style = Style::new().bg(SELECTED);

pub fn paint(frame: &mut Frame, area: Rect, background: Color) {
    let area = area.intersection(*frame.buffer_mut().area());
    if area.is_empty() {
        return;
    }
    // A CJK character or emoji can straddle either overlay edge. Clear outside
    // cells covered by that glyph before replacing the cells inside the rectangle.
    clear_crossing_glyphs(frame.buffer_mut(), area);
    frame.render_widget(Clear, area);
    frame
        .buffer_mut()
        .set_style(area, Style::new().fg(TEXT).bg(background));
}

fn clear_crossing_glyphs(buffer: &mut Buffer, area: Rect) {
    let bounds = *buffer.area();
    if area.left() == bounds.left() && area.right() == bounds.right() {
        return;
    }
    for y in area.top()..area.bottom() {
        // Walk glyph starts so this also finds a head several columns before an edge.
        let mut x = bounds.left();
        while x < area.right() {
            let end = x
                .saturating_add(buffer[(x, y)].cell_width().max(1))
                .min(bounds.right());
            if end > area.left() {
                for col in (x..area.left()).chain(area.right()..end) {
                    let cell = &mut buffer[(col, y)];
                    let style = cell.style();
                    cell.reset();
                    // A previous wide glyph can still occupy this terminal cell when both
                    // buffers record a blank here.
                    cell.set_style(style)
                        .set_diff_option(CellDiffOption::AlwaysUpdate);
                }
            }
            x = end;
        }
    }
}

pub fn inset(area: Rect, horizontal: u16, vertical: u16) -> Rect {
    let horizontal = horizontal.min(area.width.saturating_sub(1) / 2);
    let vertical = vertical.min(area.height.saturating_sub(1) / 2);
    Rect::new(
        area.x + horizontal,
        area.y + vertical,
        area.width - 2 * horizontal,
        area.height - 2 * vertical,
    )
}

pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let [area] = Layout::horizontal([Constraint::Length(width.min(area.width))])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    area
}

pub fn section(frame: &mut Frame, area: Rect, title: &str, background: Color) -> Rect {
    paint(frame, area, background);
    let [label, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    frame.render_widget(
        Line::styled(title, Style::new().fg(BLUE).bold()),
        inset(label, 1, 0),
    );
    inset(body, 1, 0)
}

pub fn card(frame: &mut Frame, area: Rect, title: Line<'_>) -> Rect {
    paint(frame, area, PANEL);
    let [band, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    paint(frame, band, BAR);
    frame.render_widget(title.alignment(Alignment::Left), inset(band, 1, 0));
    inset(body, 1, 1)
}

pub fn elide_left(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut used = 1;
    let mut start = text.len();
    for (index, glyph) in text.grapheme_indices(true).rev() {
        used += glyph.width();
        if used > width {
            break;
        }
        start = index;
    }
    format!("…{}", &text[start..])
}

pub fn wrap_text(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    if width == 0 || max_lines == 0 {
        return Vec::new();
    }
    let mut lines = vec![String::new()];
    let mut used = 0;
    for glyph in text.graphemes(true) {
        let (glyph, size) = if glyph.width() > width {
            ("�", 1)
        } else {
            (glyph, glyph.width())
        };
        if used + size > width {
            if lines.len() == max_lines {
                let line = lines.last_mut().unwrap();
                if used == width
                    && let Some((last, _)) = line.grapheme_indices(true).next_back()
                {
                    line.truncate(last);
                }
                line.push('…');
                break;
            }
            lines.push(String::new());
            used = 0;
        }
        lines.last_mut().unwrap().push_str(glyph);
        used += size;
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use ratatui::{
        Terminal,
        backend::TestBackend,
        widgets::{Block, BorderType},
    };

    use super::*;

    #[test]
    fn clears_the_full_outside_span_of_glyphs_wider_than_two_cells() {
        let mut terminal = Terminal::new(TestBackend::new(14, 4)).unwrap();
        let overlay = Rect::new(4, 0, 5, 3);
        terminal
            .draw(|frame| {
                let buffer = frame.buffer_mut();
                for (head, tail) in [(2, 3), (8, 9)] {
                    buffer[(head, 1)]
                        .set_symbol("界")
                        .set_style(Style::new().bg(BASE))
                        .set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::new(3).unwrap()));
                    buffer[(tail, 1)]
                        .set_symbol("")
                        .set_style(Style::new().bg(BASE))
                        .set_diff_option(CellDiffOption::Skip);
                }
                buffer[(10, 1)]
                    .set_symbol("")
                    .set_diff_option(CellDiffOption::Skip);
                buffer[(11, 1)].set_symbol("X");
                paint(frame, overlay, PANEL);
                frame.render_widget(Block::bordered().border_type(BorderType::Rounded), overlay);
                let buffer = frame.buffer_mut();
                for x in [2, 3, 9, 10] {
                    assert_eq!(buffer[(x, 1)].symbol(), " ");
                    assert_eq!(buffer[(x, 1)].diff_option, CellDiffOption::AlwaysUpdate);
                }
                assert_eq!(buffer[(2, 1)].bg, BASE);
                assert_eq!(buffer[(9, 1)].bg, BASE);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(4, 1)].symbol(), "│");
        assert_eq!(buffer[(8, 1)].symbol(), "│");
        assert_eq!(buffer[(11, 1)].symbol(), "X");
    }
}

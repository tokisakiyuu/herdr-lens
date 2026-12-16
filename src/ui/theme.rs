use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Style},
    text::Line,
    widgets::Clear,
};

pub const BASE: Color = Color::Rgb(0x1a, 0x1b, 0x26);
pub const PANEL: Color = Color::Rgb(0x1f, 0x23, 0x35);
pub const BAR: Color = Color::Rgb(0x24, 0x28, 0x3b);
pub const SELECTED: Color = Color::Rgb(0x2e, 0x3c, 0x64);
pub const MUTED: Color = Color::Rgb(0x56, 0x5f, 0x89);
pub const TEXT: Color = Color::Rgb(0xc0, 0xca, 0xf5);
pub const BLUE: Color = Color::Rgb(0x7a, 0xa2, 0xf7);
pub const CYAN: Color = Color::Rgb(0x7d, 0xcf, 0xff);
pub const GREEN: Color = Color::Rgb(0x9e, 0xce, 0x6a);
pub const AMBER: Color = Color::Rgb(0xe0, 0xaf, 0x68);
pub const RED: Color = Color::Rgb(0xf7, 0x76, 0x8e);

pub const SELECTION: Style = Style::new().bg(SELECTED);

pub fn paint(frame: &mut Frame, area: Rect, background: Color) {
    frame.render_widget(Clear, area);
    frame
        .buffer_mut()
        .set_style(area, Style::new().fg(TEXT).bg(background));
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

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout},
    style::{Color, Style},
    text::Line,
    widgets::{Block, Clear, Paragraph},
};

const GROUPS: &[(&str, &[&str])] = &[
    (
        "Global",
        &[
            "1 / 2 / 3       Refs / Git / Files",
            "?               Toggle help",
            "q / Esc         Close or go back",
            "r               Refresh active view",
            "Preview         hjkl / arrows to scroll",
            "                Ctrl+d/u half page · g/G ends",
        ],
    ),
    (
        "Refs",
        &[
            "hjkl / arrows   Move cursor or list selection",
            "Tab / Shift+Tab Next / previous reference",
            "f / v           Switch focus / toggle list",
            "Enter / y       Open / copy target",
        ],
    ),
    (
        "Git",
        &[
            "j/k / arrows    Select changed file",
            "Enter / z       Expand diff",
            "[ / ]           Previous / next hunk",
            "o / y           Open at hunk / copy path",
        ],
    ),
    (
        "Files",
        &[
            "j/k / arrows    Select file",
            "/               Search (Enter confirm, Esc cancel)",
            ".               Toggle hidden and ignored files",
            "Enter / z / y   Expand preview / copy path",
        ],
    ),
];

#[derive(Default)]
pub(super) struct Help {
    offset: u16,
    max_offset: u16,
}

impl Help {
    pub fn scroll(&mut self, key: KeyCode) {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.offset = self.offset.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.offset = (self.offset + 1).min(self.max_offset)
            }
            _ => {}
        }
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let heading = Style::new().fg(Color::Cyan).bold();
        let mut lines = Vec::new();
        for (title, shortcuts) in GROUPS {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::styled(*title, heading));
            lines.extend(shortcuts.iter().map(|text| Line::raw(*text)));
        }

        let [area] = Layout::horizontal([Constraint::Length(54)])
            .flex(Flex::Center)
            .areas(frame.area());
        let [area] = Layout::vertical([Constraint::Length(lines.len() as u16 + 2)])
            .flex(Flex::Center)
            .areas(area);
        let block = Block::bordered()
            .title(" Keyboard shortcuts ")
            .title_bottom(" ↑↓ scroll · ?/Esc/q close ");
        let inner = block.inner(area);
        self.max_offset = (lines.len() as u16).saturating_sub(inner.height);
        self.offset = self.offset.min(self.max_offset);

        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines).scroll((self.offset, 0)).block(block),
            area,
        );
    }
}

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::theme;

const GROUPS: &[(&str, &[&str])] = &[
    (
        "Global",
        &[
            "1 / 2 / 3       Refs / Git / Files",
            "Space           Open the context menu",
            "Space e / f     Toggle file tree / find files",
            "Space g / r     Git / Refs",
            "Space R/q/?     Refresh / quit / help",
            "?               Toggle help",
            "q               Quit Rimuru",
            "Esc             Cancel, go back, or quit",
            "r               Refresh active view",
            "S/Ctrl+s/Space s  Insert all reviews and close",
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
            "o / y           Open in Files / copy path",
        ],
    ),
    (
        "Files",
        &[
            "j/k / ↑↓        Select tree node",
            "Enter           Toggle directory",
            "h/l / ←→        Collapse / expand or navigate",
            "/               Search (Enter confirm, Esc cancel)",
            ".               Toggle hidden and ignored files",
            "Enter / z / y   Expand preview / copy path",
            "Markdown m/Space m  Toggle rendered view / source",
            "Preview v / V   Start or lock a range (vv for one line)",
            "Preview x / d   Remove the current selection",
            "Preview Space X Clear all file selections",
            "Preview [ / ]   Previous / next selection",
            "a / c           Toggle file reference / comment",
            "With selection  Ranges are queued / comment inline",
            "Preview Esc     Cancel visual, clear, or show tree",
            "Preview z       Toggle expanded preview",
            "Comment Enter   Save locally and show inline",
            "Comment Esc    Cancel and keep selection",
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
        let heading = Style::new().fg(theme::CYAN).bold();
        let mut lines = Vec::new();
        for (title, shortcuts) in GROUPS {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::styled(*title, heading));
            lines.extend(shortcuts.iter().map(|text| Line::raw(*text)));
        }

        let area = theme::centered(frame.area(), 54, lines.len() as u16 + 3);
        let inner = theme::card(
            frame,
            area,
            Line::from(vec![
                Span::styled("Keyboard shortcuts", Style::new().fg(theme::CYAN).bold()),
                Span::styled(
                    "  ·  ↑↓ scroll  ·  ?/Esc close  ·  q quit",
                    Style::new().fg(theme::TEXT),
                ),
            ]),
        );
        self.max_offset = (lines.len() as u16).saturating_sub(inner.height);
        self.offset = self.offset.min(self.max_offset);
        frame.render_widget(Paragraph::new(lines).scroll((self.offset, 0)), inner);
    }
}

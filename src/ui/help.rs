use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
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
            "Space p         Open the global Review queue",
            "S/Ctrl+s/Space s  Insert all reviews and close",
            "Preview         hjkl / arrows to scroll",
            "                Ctrl+d/u half page · g/G ends",
        ],
    ),
    (
        "Review queue",
        &[
            "j/k / ↑↓        Select an item",
            "Enter           Jump to the item in Files",
            "x / d           Remove the item",
            "S / Ctrl+s      Insert all reviews and close Rimuru",
            "Esc             Close the queue",
        ],
    ),
    (
        "Refs",
        &[
            "Tab / j / l / ↓ / →   Next reference",
            "Shift+Tab / k / h / ↑ / ←   Previous reference",
            "f / v           Switch focus / toggle list",
            "Enter / y       Open / copy target",
        ],
    ),
    (
        "Git",
        &[
            "j/k / arrows    Select changed file",
            "List Enter / z  Expand diff",
            "Diff j/k / ↑↓   Move line cursor",
            "[ / ]           Previous / next hunk",
            "Diff Enter / o  Open cursor line in Files",
            "Diff Esc / z    Return to changed files",
            "y               Copy file path",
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
    pub area: Rect,
}

impl Help {
    pub fn scroll(&mut self, key: KeyCode) {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.scroll_rows(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_rows(1),
            _ => {}
        }
    }

    pub fn scroll_rows(&mut self, delta: isize) {
        self.offset = usize::from(self.offset)
            .saturating_add_signed(delta)
            .min(usize::from(self.max_offset)) as u16;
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

        let bounds = frame.area();
        let mut title = Line::from(vec![
            Span::styled("Keyboard shortcuts", heading),
            Span::raw("  ·  ↑↓ scroll  ·  ?/Esc close  ·  q quit "),
        ]);
        let width =
            (lines.iter().map(Line::width).max().unwrap_or_default() + 4).max(title.width() + 2);
        let width = if bounds.width < theme::NARROW_WIDTH {
            width.min(usize::from(bounds.width.saturating_sub(2)))
        } else {
            width
        };
        if title.width() + 2 > width {
            title = Line::styled("Keyboard shortcuts", heading);
        }
        if bounds.width < theme::NARROW_WIDTH {
            lines = lines
                .into_iter()
                .flat_map(|line| {
                    let text: String = line
                        .spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect();
                    let style = line.spans.first().map_or(Style::new(), |span| span.style);
                    theme::wrap_text(&text, width.saturating_sub(2), usize::MAX)
                        .into_iter()
                        .map(move |row| Line::styled(row, style))
                })
                .collect();
        }
        let area = theme::centered(bounds, width as u16, lines.len() as u16 + 3);
        self.area = area;
        theme::paint(frame, area, theme::MODAL);
        let [header, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        theme::paint(frame, header, theme::BAR);
        frame.render_widget(title, theme::inset(header, 1, 0));
        let inner = theme::inset(body, 1, 1);
        self.max_offset = (lines.len() as u16).saturating_sub(inner.height);
        self.offset = self.offset.min(self.max_offset);
        frame.render_widget(Paragraph::new(lines).scroll((self.offset, 0)), inner);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn help_draws_a_distinct_padded_modal_and_keeps_scrolling() {
        let mut terminal = Terminal::new(TestBackend::new(72, 8)).unwrap();
        let mut help = Help::default();
        terminal
            .draw(|frame| {
                theme::paint(frame, frame.area(), theme::PANEL);
                help.draw(frame);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let x = (0..72)
            .find(|&x| buffer[(x, 1)].bg == theme::MODAL)
            .unwrap();
        assert_eq!(buffer[(x, 0)].bg, theme::BAR);
        assert_eq!(buffer[(x + 1, 0)].symbol(), "K");
        assert_eq!(buffer[(x, 2)].symbol(), " ");
        assert_eq!(buffer[(x + 1, 2)].symbol(), "G");
        assert_eq!(buffer[(x, 7)].symbol(), " ");
        assert_eq!(buffer[(x, 7)].bg, theme::MODAL);
        assert_eq!(buffer[(0, 1)].bg, theme::PANEL);

        help.scroll(KeyCode::Down);
        terminal.draw(|frame| help.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(x + 1, 2)].symbol(), "1");
        assert_eq!(buffer[(x, 2)].symbol(), " ");
    }
}

use std::{fs::File, io::Read, path::Path};

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::Result;

use super::display_text;

pub struct Preview {
    title: String,
    lines: Vec<String>,
    row: Option<usize>,
    col: Option<usize>,
    vertical: usize,
    horizontal: u16,
}

impl Preview {
    pub fn open(path: &Path, row: Option<usize>, col: Option<usize>) -> Result<Self> {
        const MAX_BYTES: u64 = 2 * 1024 * 1024;
        if !path.is_absolute() {
            return Err("Could not resolve this path from the source pane".into());
        }
        if !path.metadata()?.is_file() {
            return Err("Expected a regular file".into());
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("Text preview supports files up to 2 MiB".into());
        }
        if bytes.contains(&0) {
            return Err("Binary files cannot be displayed in the text preview".into());
        }
        let lines: Vec<_> = String::from_utf8_lossy(&bytes)
            .split('\n')
            .map(|line| display_text(line.trim_end_matches('\r')))
            .collect();
        let mut title = display_text(&path.display().to_string());
        let target_row = row.map(|row| row.saturating_sub(1).min(lines.len() - 1));
        if let Some(row) = row {
            title.push_str(&format!(":{row}"));
            if let Some(col) = col {
                title.push_str(&format!(":{col}"));
            }
            if row > lines.len() {
                title.push_str(" (line past end of file)");
            }
        }
        let column_width = target_row
            .zip(col)
            .map(|(row, col)| {
                lines[row]
                    .graphemes(true)
                    .take(col.saturating_sub(1))
                    .map(UnicodeWidthStr::width)
                    .sum::<usize>()
            })
            .unwrap_or(0);
        Ok(Self {
            title,
            lines,
            row: target_row,
            col,
            vertical: target_row.unwrap_or_default().saturating_sub(3),
            horizontal: u16::try_from(column_width.saturating_sub(8)).unwrap_or(u16::MAX),
        })
    }

    pub fn handle_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.vertical = self.vertical.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.vertical = (self.vertical + 1).min(self.lines.len() - 1)
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.horizontal = self.horizontal.saturating_sub(1)
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.horizontal = self.horizontal.saturating_add(1)
            }
            _ => {}
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        if area.width < 6 || area.height < 3 {
            return;
        }
        let [area] = Layout::horizontal([Constraint::Percentage(90)])
            .flex(Flex::Center)
            .areas(area);
        let [area] = Layout::vertical([Constraint::Percentage(90)])
            .flex(Flex::Center)
            .areas(area);
        let block = Block::bordered()
            .title(self.title.as_str())
            .border_style(Style::new().fg(Color::Cyan));
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        if inner.is_empty() {
            return;
        }

        let digits = self.lines.len().to_string().len();
        let number_width = (digits as u16 + 2).min(inner.width / 2);
        let [numbers, code] =
            Layout::horizontal([Constraint::Length(number_width), Constraint::Min(0)]).areas(inner);
        let mut labels = Vec::new();
        let mut lines = Vec::new();
        for (index, text) in self
            .lines
            .iter()
            .enumerate()
            .skip(self.vertical)
            .take(inner.height.into())
        {
            let selected = Some(index) == self.row;
            let row_style = if selected {
                Style::new().bg(Color::DarkGray)
            } else {
                Style::new()
            };
            let number = format!("{:>digits$}  ", index + 1);
            labels.push(Line::styled(
                number,
                row_style.fg(if selected { Color::Yellow } else { Color::Gray }),
            ));
            let mut line = Line::styled(text.as_str(), row_style);
            if let Some(col) = self.col.filter(|_| selected) {
                let (start, grapheme) = text
                    .grapheme_indices(true)
                    .nth(col.saturating_sub(1))
                    .unwrap_or((text.len(), " "));
                let end = (start + grapheme.len()).min(text.len());
                line = Line::from(vec![
                    Span::raw(&text[..start]),
                    Span::styled(
                        grapheme,
                        Style::new()
                            .fg(Color::Black)
                            .bg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(&text[end..]),
                ])
                .style(row_style);
            }
            lines.push(line);
        }
        frame.render_widget(Paragraph::new(labels), numbers);
        frame.render_widget(Paragraph::new(lines).scroll((0, self.horizontal)), code);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn highlights_the_requested_grapheme_with_line_numbers() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(file, "first\n界abc\nthird").unwrap();
        let preview = Preview::open(file.path(), Some(2), Some(3)).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(70, 12)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|cell| { cell.symbol() == "b" && cell.bg == Color::Yellow })
        );
    }
}

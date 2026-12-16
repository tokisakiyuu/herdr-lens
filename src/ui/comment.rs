use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::Line,
    widgets::{Block, BorderType, Padding, Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{Result, refs::FileLocation};

use super::{display_text, theme};

pub(super) struct Comment {
    path: PathBuf,
    base: Option<PathBuf>,
    range: (usize, usize),
    input: String,
    cursor: usize,
    error: Option<String>,
}

pub(super) enum Outcome {
    Editing,
    Cancelled,
    Sent { label: String, text: String },
}

impl Comment {
    pub fn new(path: &Path, base: Option<&Path>, range: (usize, usize), previous: &str) -> Self {
        let input = one_line(previous);
        let cursor = input.len();
        Self {
            path: path.to_owned(),
            base: base.map(Path::to_owned),
            range,
            input,
            cursor,
            error: None,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, send: impl FnOnce(&str) -> Result<()>) -> Outcome {
        if key.kind == KeyEventKind::Release {
            return Outcome::Editing;
        }
        match key.code {
            KeyCode::Esc if key.kind == KeyEventKind::Press => return Outcome::Cancelled,
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                if one_line(&self.input).trim().is_empty() {
                    self.error = Some("Enter a comment first.".into());
                    return Outcome::Editing;
                }
                let (start, end) = self.range;
                let text =
                    format_agent_comment(&self.path, self.base.as_deref(), start, end, &self.input);
                match send(&text) {
                    Ok(()) => {
                        return Outcome::Sent {
                            label: self.label(),
                            text: one_line(&self.input).trim().to_owned(),
                        };
                    }
                    Err(error) => self.error = Some(format!("Could not insert comment: {error}")),
                }
            }
            KeyCode::Backspace => {
                let previous = self.previous_boundary();
                if previous < self.cursor {
                    self.input.drain(previous..self.cursor);
                    self.cursor = previous;
                    self.error = None;
                }
            }
            KeyCode::Left => self.cursor = self.previous_boundary(),
            KeyCode::Right => {
                self.cursor = self
                    .input
                    .grapheme_indices(true)
                    .find(|&(index, _)| index > self.cursor)
                    .map_or(self.input.len(), |(index, _)| index);
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) =>
            {
                self.input.insert(self.cursor, ch);
                self.cursor += ch.len_utf8();
                self.error = None;
            }
            _ => {}
        }
        Outcome::Editing
    }

    fn previous_boundary(&self) -> usize {
        self.input
            .grapheme_indices(true)
            .rfind(|&(index, _)| index < self.cursor)
            .map_or(0, |(index, _)| index)
    }

    fn label(&self) -> String {
        comment_label(&self.path, self.base.as_deref(), self.range.0, self.range.1)
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        if area.width < 5 || area.height < 3 {
            self.draw_input(frame, Rect::new(area.x, area.y, area.width, 1));
            return;
        }
        theme::paint(frame, area, theme::PANEL);
        let mut border = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(theme::CYAN))
            .title(Line::styled(
                format!(" Comment · {} ", self.label()),
                Style::new().fg(theme::CYAN).bold(),
            ))
            .padding(Padding::horizontal(1));
        if area.height == 3
            && let Some(error) = &self.error
        {
            border = border.title_bottom(Line::styled(
                format!(" {} ", display_text(error)),
                Style::new().fg(theme::RED),
            ));
        }
        let inner = border.inner(area);
        frame.render_widget(border, area);

        let input = Rect::new(inner.x, inner.y, inner.width, 1);
        self.draw_input(frame, input);

        if inner.height > 1 {
            let (message, color) = match &self.error {
                Some(error) => (display_text(error), theme::RED),
                None => ("Enter insert · Esc cancel".into(), theme::BLUE),
            };
            let status = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
            frame.render_widget(
                Paragraph::new(message)
                    .style(Style::new().fg(color))
                    .wrap(Wrap { trim: true }),
                status,
            );
        }
    }

    fn draw_input(&self, frame: &mut Frame, input: Rect) {
        theme::paint(frame, input, theme::BAR);
        let column = self.input[..self.cursor].width();
        let hidden = column.saturating_sub(usize::from(input.width - 1));
        let mut offset = 0;
        let mut start = 0;
        for (index, grapheme) in self.input[..self.cursor].grapheme_indices(true) {
            if offset >= hidden {
                break;
            }
            offset += grapheme.width();
            start = index + grapheme.len();
        }
        frame.render_widget(Line::raw(&self.input[start..]), input);
        frame.set_cursor_position((input.x + column.saturating_sub(offset) as u16, input.y));
    }
}

fn one_line(text: &str) -> String {
    display_text(text).replace(['\u{2028}', '\u{2029}'], " ")
}

fn comment_label(path: &Path, base: Option<&Path>, start: usize, end: usize) -> String {
    let path = base
        .and_then(|base| path.strip_prefix(base).ok())
        .unwrap_or(path);
    let location = FileLocation {
        row: Some(start),
        end_row: Some(end),
        col: None,
    };
    format!("{}{location}", one_line(&path.to_string_lossy()))
}

pub(super) fn format_citations(
    path: &Path,
    base: Option<&Path>,
    ranges: &[(usize, usize)],
) -> String {
    let mut text = String::new();
    for &(start, end) in ranges {
        text.push('@');
        text.push_str(&comment_label(path, base, start, end));
        text.push(' ');
    }
    text
}

pub(super) fn format_agent_comment(
    path: &Path,
    base: Option<&Path>,
    start: usize,
    end: usize,
    comment: &str,
) -> String {
    format!(
        "@{} {} ",
        comment_label(path, base, start, end),
        one_line(comment).trim()
    )
}

pub(super) fn send_to_pane(binary: &OsStr, pane: &str, text: &str) -> Result<()> {
    let output = Command::new(binary)
        .args(["pane", "send-text", pane, text])
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    if error.trim().is_empty() {
        Err(format!("herdr pane send-text exited with {}", output.status).into())
    } else {
        Err(error.trim().to_owned().into())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn formats_single_and_multi_line_references_using_project_relative_paths() {
        let base = Some(Path::new("/repo"));
        let path = Path::new("/repo/src/ui/files.rs");
        assert_eq!(
            format_agent_comment(path, base, 37, 37, "  Review this.  "),
            "@src/ui/files.rs:37 Review this. "
        );
        assert_eq!(
            format_agent_comment(path, base, 37, 40, "检查这个分支"),
            "@src/ui/files.rs:37-40 检查这个分支 "
        );
        assert_eq!(
            format_agent_comment(Path::new("/outside/example.rs"), base, 3, 4, "Check"),
            "@/outside/example.rs:3-4 Check "
        );
    }

    #[test]
    fn sanitizes_newlines_and_control_characters_in_comment_and_path() {
        let text = format_agent_comment(
            Path::new("/repo/control\r\n\u{1b}.rs"),
            Some(Path::new("/repo")),
            1,
            1,
            "\r\nfirst\nsecond\r\nthird\u{2028}fourth\u{1b}\u{7f}\n",
        );
        assert_eq!(text, "@control   .rs:1 first second  third fourth ");
        assert!(!text.contains(['\r', '\n']));
        assert!(!text.chars().any(char::is_control));
    }

    #[test]
    fn edits_chinese_text_and_only_enter_submits() {
        let mut comment = Comment::new(
            Path::new("/repo/example.rs"),
            Some(Path::new("/repo")),
            (7, 9),
            "",
        );
        for code in [
            KeyCode::Char('你'),
            KeyCode::Char('好'),
            KeyCode::Left,
            KeyCode::Char('中'),
            KeyCode::Right,
            KeyCode::Backspace,
            KeyCode::Home,
            KeyCode::Char('A'),
            KeyCode::End,
            KeyCode::Char('!'),
        ] {
            assert!(matches!(
                comment.handle_key(key(code), |_| panic!("unexpected send")),
                Outcome::Editing
            ));
        }
        assert_eq!(comment.input, "A你中!");
        let mut terminal = Terminal::new(TestBackend::new(50, 9)).unwrap();
        terminal
            .draw(|frame| comment.draw(frame, frame.area()))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Comment · example.rs:7-9"));
        assert!(screen.contains('中'));

        let sent = Cell::new(false);
        let outcome = comment.handle_key(key(KeyCode::Enter), |text| {
            sent.set(true);
            assert_eq!(text, "@example.rs:7-9 A你中! ");
            Ok(())
        });
        assert!(sent.get());
        assert!(
            matches!(outcome, Outcome::Sent { label, text } if label == "example.rs:7-9" && text == "A你中!")
        );
    }

    #[test]
    fn blank_submission_and_cancel_do_not_send_and_failures_keep_the_draft() {
        let mut comment = Comment::new(Path::new("/example.rs"), None, (7, 7), "");
        comment.handle_key(key(KeyCode::Char(' ')), |_| panic!("unexpected send"));
        assert!(matches!(
            comment.handle_key(key(KeyCode::Enter), |_| panic!("unexpected send")),
            Outcome::Editing
        ));
        assert_eq!(comment.error.as_deref(), Some("Enter a comment first."));
        assert!(matches!(
            comment.handle_key(key(KeyCode::Esc), |_| panic!("unexpected send")),
            Outcome::Cancelled
        ));

        comment.handle_key(key(KeyCode::Char('字')), |_| panic!("unexpected send"));
        assert!(matches!(
            comment.handle_key(key(KeyCode::Enter), |_| Err("pane closed".into())),
            Outcome::Editing
        ));
        assert_eq!(comment.input, " 字");
        assert!(comment.error.unwrap().contains("pane closed"));
    }
}

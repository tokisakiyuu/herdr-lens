use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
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
    label: String,
    input: String,
    cursor: usize,
    error: Option<String>,
}

pub(super) enum Outcome {
    Editing,
    Cancelled,
    Saved(String),
}

impl Comment {
    pub fn new(
        path: &Path,
        base: Option<&Path>,
        range: Option<(usize, usize)>,
        previous: &str,
    ) -> Self {
        let input = one_line(previous);
        let cursor = input.len();
        Self {
            label: reference_label(path, base, range),
            input,
            cursor,
            error: None,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        if key.kind == KeyEventKind::Release {
            return Outcome::Editing;
        }
        match key.code {
            KeyCode::Esc if key.kind == KeyEventKind::Press => return Outcome::Cancelled,
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                let text = one_line(&self.input);
                let text = text.trim();
                if !text.is_empty() {
                    return Outcome::Saved(text.to_owned());
                }
                self.error = Some("Enter a comment first.".into());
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
                format!(" Comment · {} ", self.label),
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
                None => ("Enter save · Esc cancel".into(), theme::BLUE),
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

pub(super) fn draw_file_comment(frame: &mut Frame, area: Rect, label: &str, text: &str) -> Rect {
    if area.width < 5 || area.height < 4 {
        return area;
    }
    let width = usize::from(area.width - 4);
    let max_lines = usize::from((area.height / 2).max(3) - 2);
    let mut lines = super::preview::wrap_comment(text, width);
    let clipped = lines.len() > max_lines;
    lines.truncate(max_lines);
    if clipped {
        lines[max_lines - 1] = "…".into();
    }
    let height = lines.len() as u16 + 2;
    let card = Rect { height, ..area };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::BLUE))
        .title(Line::styled(
            format!(" Comment queued · {label} "),
            Style::new().fg(theme::BLUE).bold(),
        ))
        .padding(Padding::horizontal(1));
    theme::paint(frame, card, theme::PANEL);
    frame.render_widget(
        Paragraph::new(lines.into_iter().map(Line::raw).collect::<Vec<_>>()).block(block),
        card,
    );
    Rect::new(area.x, area.y + height, area.width, area.height - height)
}

fn one_line(text: &str) -> String {
    display_text(text).replace(['\u{2028}', '\u{2029}'], " ")
}

pub(super) fn reference_label(
    path: &Path,
    base: Option<&Path>,
    range: Option<(usize, usize)>,
) -> String {
    let path = base
        .and_then(|base| path.strip_prefix(base).ok())
        .unwrap_or(path);
    let location = range.map_or_else(String::new, |(start, end)| {
        FileLocation {
            row: Some(start),
            end_row: Some(end),
            col: None,
        }
        .to_string()
    });
    format!("[{}{location}]", one_line(&path.to_string_lossy()))
}

pub(super) fn format_review_item(
    path: &Path,
    base: Option<&Path>,
    range: Option<(usize, usize)>,
    comment: Option<&str>,
) -> String {
    let label = reference_label(path, base, range);
    match comment {
        Some(comment) => format!("{label}\n{}", one_line(comment).trim()),
        None => label,
    }
}

pub(super) fn send_to_pane(pane: &str, text: &str) -> Result<()> {
    let socket = std::env::var_os("HERDR_SOCKET_PATH")
        .ok_or("Herdr socket is required to paste the review.")?;
    paste_to_agent(pane, text, |method, params| {
        request(Path::new(&socket), method, params)
    })
}

fn paste_to_agent(
    pane: &str,
    text: &str,
    mut request: impl FnMut(&str, serde_json::Value) -> Result<serde_json::Value>,
) -> Result<()> {
    // Raw send-text writes LF as keystrokes. The paste endpoint uses the pane's
    // live bracketed-paste state, so reserve it for recognized agent inputs.
    let target = request("pane.get", serde_json::json!({ "pane_id": pane }))?;
    if target["pane"]["agent"].as_str().is_none_or(str::is_empty) {
        return Err("Multiline paste requires a detected agent in the source pane.".into());
    }
    request(
        "pane.send_input",
        serde_json::json!({ "pane_id": pane, "text": text }),
    )?;
    // Agents may trim a paste's trailing newlines. Add them as input keys
    // after the paste has been accepted.
    request(
        "pane.send_input",
        serde_json::json!({ "pane_id": pane, "keys": ["shift+enter", "shift+enter"] }),
    )
    .map_err(|error| format!("Review text was pasted, but Shift+Enter failed: {error}"))?;
    Ok(())
}

fn request(socket: &Path, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
    let mut stream = UnixStream::connect(socket)?;
    let timeout = Some(Duration::from_secs(3));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    serde_json::to_writer(
        &mut stream,
        &serde_json::json!({
            "id": "rimuru-tui-review", "method": method, "params": params,
        }),
    )?;
    stream.write_all(b"\n")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let mut response: serde_json::Value = serde_json::from_str(&line)?;
    if let Some(message) = response["error"]["message"].as_str() {
        return Err(message.to_owned().into());
    }
    response
        .as_object_mut()
        .and_then(|response| response.remove("result"))
        .ok_or_else(|| format!("Missing result from Herdr {method}").into())
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn formats_file_and_line_blocks_with_optional_comment() {
        let base = Some(Path::new("/repo"));
        let path = Path::new("/repo/src/ui/files.rs");
        for (range, body, expected) in [
            (
                Some((37, 37)),
                "  Review this.  ",
                "[src/ui/files.rs:37]\nReview this.",
            ),
            (
                Some((37, 40)),
                "检查这个分支",
                "[src/ui/files.rs:37-40]\n检查这个分支",
            ),
            (None, "Whole file", "[src/ui/files.rs]\nWhole file"),
        ] {
            assert_eq!(format_review_item(path, base, range, Some(body)), expected);
        }
        assert_eq!(
            format_review_item(path, base, None, None),
            "[src/ui/files.rs]"
        );
        assert_eq!(
            format_review_item(Path::new("/outside/example.rs"), base, Some((3, 4)), None),
            "[/outside/example.rs:3-4]"
        );
    }

    #[test]
    fn retains_only_the_structural_newline_in_comments() {
        let text = format_review_item(
            Path::new("/repo/control\r\n\u{1b}.rs"),
            Some(Path::new("/repo")),
            Some((1, 1)),
            Some("\r\nfirst\nsecond\r\nthird\u{2028}fourth\u{1b}\u{7f}\n"),
        );
        assert_eq!(text, "[control   .rs:1]\nfirst second  third fourth");
        assert_eq!(
            text.chars()
                .filter(|ch| ch.is_control())
                .collect::<String>(),
            "\n"
        );
    }

    #[test]
    fn refuses_multiline_input_when_the_source_pane_has_no_agent() {
        let error = paste_to_agent("w1:p1", "[file]\ncomment", |method, params| {
            assert_eq!(method, "pane.get");
            assert_eq!(params, serde_json::json!({ "pane_id": "w1:p1" }));
            Ok(serde_json::json!({ "pane": {} }))
        })
        .unwrap_err();
        assert!(error.to_string().contains("requires a detected agent"));
    }

    #[test]
    fn pastes_review_then_sends_two_shift_enter_keys() {
        let mut calls = Vec::new();
        paste_to_agent("w1:p1", "[file]\ncomment", |method, params| {
            calls.push((method.to_owned(), params));
            if method == "pane.get" {
                Ok(serde_json::json!({ "pane": { "agent": "codex" } }))
            } else {
                Ok(serde_json::json!({ "type": "ok" }))
            }
        })
        .unwrap();
        assert_eq!(
            calls,
            [
                ("pane.get".into(), serde_json::json!({ "pane_id": "w1:p1" })),
                (
                    "pane.send_input".into(),
                    serde_json::json!({ "pane_id": "w1:p1", "text": "[file]\ncomment" })
                ),
                (
                    "pane.send_input".into(),
                    serde_json::json!({ "pane_id": "w1:p1", "keys": ["shift+enter", "shift+enter"] })
                ),
            ]
        );
    }

    #[test]
    fn skips_newline_keys_when_pasting_fails() {
        let error = paste_to_agent("w1:p1", "[file]", |method, params| {
            if method == "pane.get" {
                return Ok(serde_json::json!({ "pane": { "agent": "codex" } }));
            }
            assert_eq!(
                params,
                serde_json::json!({ "pane_id": "w1:p1", "text": "[file]" })
            );
            Err("pane closed".into())
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "pane closed");
    }

    #[test]
    fn edits_chinese_text_and_only_enter_saves() {
        let mut comment = Comment::new(
            Path::new("/repo/example.rs"),
            Some(Path::new("/repo")),
            Some((7, 9)),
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
            assert!(matches!(comment.handle_key(key(code)), Outcome::Editing));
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
        assert!(screen.contains("Comment · [example.rs:7-9]"));
        assert!(screen.contains('中'));

        let outcome = comment.handle_key(key(KeyCode::Enter));
        assert!(matches!(outcome, Outcome::Saved(text) if text == "A你中!"));
    }

    #[test]
    fn blank_or_cancelled_comments_are_not_saved() {
        let mut comment = Comment::new(Path::new("/example.rs"), None, Some((7, 7)), "");
        comment.handle_key(key(KeyCode::Char(' ')));
        assert!(matches!(
            comment.handle_key(key(KeyCode::Enter)),
            Outcome::Editing
        ));
        assert_eq!(comment.error.as_deref(), Some("Enter a comment first."));
        assert!(matches!(
            comment.handle_key(key(KeyCode::Esc)),
            Outcome::Cancelled
        ));
    }
}

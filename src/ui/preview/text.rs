use std::{ops::Range, path::Path, sync::LazyLock};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use syntect::{
    easy::HighlightLines,
    highlighting::{FontStyle, Theme, ThemeSet},
    parsing::SyntaxSet,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::super::theme;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static THEME: LazyLock<Theme> = LazyLock::new(|| {
    ThemeSet::load_defaults()
        .themes
        .remove("base16-ocean.dark")
        .unwrap()
});

struct SyntaxSpan {
    range: Range<usize>,
    style: Style,
}

struct SyntaxCache {
    parser: HighlightLines<'static>,
    lines: Vec<Vec<SyntaxSpan>>,
}

pub(super) struct TextPreview {
    text: String,
    starts: Vec<usize>,
    syntax: Option<SyntaxCache>,
    target_row: Option<usize>,
    target_col: Option<usize>,
    vertical: usize,
    horizontal: u16,
    page: usize,
    initial: bool,
}

impl TextPreview {
    pub(super) fn new(path: &Path, source: &str, row: Option<usize>, col: Option<usize>) -> Self {
        let text: String = source
            .chars()
            .map(|ch| {
                if ch.is_control() && !matches!(ch, '\t' | '\r' | '\n') {
                    ' '
                } else {
                    ch
                }
            })
            .collect();
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(index, _)| index + 1));
        let syntax = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| SYNTAXES.find_syntax_by_extension(name))
            .or_else(|| {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .and_then(|ext| SYNTAXES.find_syntax_by_extension(ext))
            })
            .or_else(|| {
                text.lines()
                    .next()
                    .and_then(|line| SYNTAXES.find_syntax_by_first_line(line))
            })
            .map(|syntax| SyntaxCache {
                parser: HighlightLines::new(syntax, &THEME),
                lines: Vec::new(),
            });
        let target_row = row.map(|row| row.saturating_sub(1).min(starts.len() - 1));
        Self {
            text,
            starts,
            syntax,
            target_row,
            target_col: col,
            vertical: 0,
            horizontal: 0,
            page: 1,
            initial: true,
        }
    }

    pub(super) fn line_count(&self) -> usize {
        self.starts.len()
    }

    fn raw_line(&self, index: usize) -> &str {
        raw_line(&self.text, &self.starts, index)
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) {
        let half_page = (self.page / 2).max(1);
        let last_page = self.starts.len().saturating_sub(self.page);
        match (key.code, key.modifiers.contains(KeyModifiers::CONTROL)) {
            (KeyCode::Char('d'), true) => {
                self.vertical = (self.vertical + half_page).min(last_page)
            }
            (KeyCode::Char('u'), true) => self.vertical = self.vertical.saturating_sub(half_page),
            (KeyCode::Up | KeyCode::Char('k'), false) => {
                self.vertical = self.vertical.saturating_sub(1)
            }
            (KeyCode::Down | KeyCode::Char('j'), false) => {
                self.vertical = (self.vertical + 1).min(last_page)
            }
            (KeyCode::Left | KeyCode::Char('h'), false) => {
                self.horizontal = self.horizontal.saturating_sub(1)
            }
            (KeyCode::Right | KeyCode::Char('l'), false) => {
                self.horizontal = self.horizontal.saturating_add(1)
            }
            (KeyCode::Home | KeyCode::Char('g'), false) => {
                self.vertical = 0;
                self.horizontal = 0;
            }
            (KeyCode::End | KeyCode::Char('G'), false) => self.vertical = last_page,
            _ => {}
        }
    }

    fn cache_through(&mut self, end: usize) {
        let Some(cache) = self.syntax.as_mut() else {
            return;
        };
        for index in cache.lines.len()..end {
            let line = raw_line(&self.text, &self.starts, index);
            // Keep a single minified or generated line from monopolizing the parser.
            let spans = if line.len() <= 16 * 1024 {
                cache
                    .parser
                    .highlight_line(line, &SYNTAXES)
                    .ok()
                    .map(|tokens| {
                        let mut offset = 0;
                        tokens
                            .into_iter()
                            .map(|(style, token)| {
                                let end = offset + token.len();
                                let span = SyntaxSpan {
                                    range: offset..end,
                                    style: rgb_style(style),
                                };
                                offset = end;
                                span
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            cache.lines.push(spans);
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        self.page = area.height.into();
        let digits = self.starts.len().to_string().len();
        let number_width = (digits as u16 + 2).min(area.width / 2);
        let [numbers, code] =
            Layout::horizontal([Constraint::Length(number_width), Constraint::Min(0)]).areas(area);
        if self.initial {
            self.initial = false;
            if let Some(row) = self.target_row {
                self.vertical = row.saturating_sub(self.page / 2);
                if let Some(col) = self.target_col {
                    let width: usize = self
                        .raw_line(row)
                        .trim_end_matches(['\n', '\r'])
                        .graphemes(true)
                        .take(col.saturating_sub(1))
                        .map(|part| if part == "\t" { 4 } else { part.width() })
                        .sum();
                    self.horizontal =
                        u16::try_from(width.saturating_sub(usize::from(code.width) / 2))
                            .unwrap_or(u16::MAX);
                }
            }
        }
        self.vertical = self
            .vertical
            .min(self.starts.len().saturating_sub(self.page));
        let end = (self.vertical + self.page).min(self.starts.len());
        self.cache_through(end);

        let mut labels = Vec::with_capacity(end - self.vertical);
        let mut lines = Vec::with_capacity(end - self.vertical);
        for index in self.vertical..end {
            let selected = Some(index) == self.target_row;
            let row_style = if selected {
                theme::SELECTION
            } else {
                Style::new()
            };
            let label = format!("{:>digits$}  ", index + 1);
            labels.push(Line::styled(
                label,
                row_style.fg(if selected { theme::AMBER } else { theme::MUTED }),
            ));
            let text = self.raw_line(index).trim_end_matches(['\n', '\r']);
            let styles = self
                .syntax
                .as_ref()
                .map(|cache| cache.lines[index].as_slice())
                .unwrap_or_default();
            let target = self.target_col.filter(|_| selected).map(|col| {
                let (start, token) = text
                    .grapheme_indices(true)
                    .nth(col.saturating_sub(1))
                    .unwrap_or((text.len(), ""));
                start..start + token.len()
            });
            lines.push(render_line(text, styles, target, row_style));
        }
        frame.render_widget(Paragraph::new(labels), numbers);
        frame.render_widget(Paragraph::new(lines).scroll((0, self.horizontal)), code);
    }
}

fn raw_line<'a>(text: &'a str, starts: &[usize], index: usize) -> &'a str {
    &text[starts[index]..starts.get(index + 1).copied().unwrap_or(text.len())]
}

fn rgb_style(style: syntect::highlighting::Style) -> Style {
    let color = style.foreground;
    let mut output = Style::new().fg(Color::Rgb(color.r, color.g, color.b));
    for (flag, modifier) in [
        (FontStyle::BOLD, Modifier::BOLD),
        (FontStyle::ITALIC, Modifier::ITALIC),
        (FontStyle::UNDERLINE, Modifier::UNDERLINED),
    ] {
        if style.font_style.contains(flag) {
            output = output.add_modifier(modifier);
        }
    }
    output
}

fn render_line<'a>(
    text: &'a str,
    styles: &[SyntaxSpan],
    target: Option<Range<usize>>,
    row_style: Style,
) -> Line<'a> {
    let mut spans = Vec::new();
    let target_style = Style::new().fg(theme::BASE).bg(theme::AMBER).bold();
    if let Some(target) = target {
        append_range(&mut spans, text, styles, 0..target.start);
        let symbol = if target.is_empty() {
            " "
        } else {
            &text[target.clone()]
        };
        spans.push(span(symbol, target_style));
        append_range(&mut spans, text, styles, target.end..text.len());
    } else {
        append_range(&mut spans, text, styles, 0..text.len());
    }
    Line::from(spans).style(row_style)
}

fn append_range<'a>(
    spans: &mut Vec<Span<'a>>,
    text: &'a str,
    styles: &[SyntaxSpan],
    range: Range<usize>,
) {
    if range.is_empty() {
        return;
    }
    if styles.is_empty() {
        spans.push(span(&text[range], Style::new()));
        return;
    }
    for token in styles
        .iter()
        .skip_while(|token| token.range.end <= range.start)
        .take_while(|token| token.range.start < range.end)
    {
        let start = token.range.start.max(range.start);
        let end = token.range.end.min(range.end);
        spans.push(span(&text[start..end], token.style));
    }
}

fn span(text: &str, style: Style) -> Span<'_> {
    if text.contains(['\t', '\r']) {
        Span::styled(text.replace('\t', "    ").replace('\r', " "), style)
    } else {
        Span::styled(text, style)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn renders_truecolor_and_preserves_a_target_column() {
        let mut preview = TextPreview::new(
            Path::new("main.rs"),
            "fn hello() {\n\t界abc\n}\n",
            Some(2),
            Some(4),
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert!(matches!(buffer[(3, 0)].fg, Color::Rgb(..)));
        assert_ne!(buffer[(3, 0)].fg, buffer[(6, 0)].fg);
        assert!(
            buffer
                .content()
                .iter()
                .any(|cell| cell.symbol() == "b" && cell.bg == theme::AMBER)
        );
        assert_eq!(buffer[(0, 1)].symbol(), "2");
    }

    #[test]
    fn recognizes_shebang_and_only_highlights_through_the_viewport_once() {
        let source = format!("#!/bin/bash\n{}", "echo hi\n".repeat(1_000));
        let mut preview = TextPreview::new(Path::new("script"), &source, None, None);
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        assert_eq!(preview.syntax.as_ref().unwrap().lines.len(), 10);
        preview.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        assert_eq!(preview.syntax.as_ref().unwrap().lines.len(), 15);
        preview.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        assert_eq!(preview.syntax.as_ref().unwrap().lines.len(), 15);
    }
}

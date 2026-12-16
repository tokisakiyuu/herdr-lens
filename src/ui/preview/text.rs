use std::{
    ops::{Range, RangeInclusive},
    path::Path,
    sync::LazyLock,
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use syntect::{
    easy::HighlightLines,
    highlighting::{FontStyle, Theme},
    parsing::{SyntaxReference, SyntaxSet},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::refs::FileLocation;

use super::super::theme;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
static THEME: LazyLock<Theme> = LazyLock::new(|| {
    two_face::theme::extra()
        .get(two_face::theme::EmbeddedThemeName::Dracula)
        .clone()
});

fn syntax_for(path: &Path, source: &str) -> Option<&'static SyntaxReference> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    if let Some(syntax) = SYNTAXES
        .find_syntax_by_extension(name)
        .or_else(|| SYNTAXES.find_syntax_by_extension(ext))
    {
        return Some(syntax);
    }

    let aliases: &[&str] = match name {
        "Cargo.lock" => &["toml"],
        "Dockerfile" | "Containerfile" => &["Dockerfile"],
        "Makefile" | "GNUmakefile" | "justfile" | "Justfile" => &["Makefile"],
        ".gitignore" | ".dockerignore" | ".npmignore" | ".prettierignore" | ".eslintignore" => {
            &["Git Ignore"]
        }
        ".prettierrc" | ".eslintrc" | ".babelrc" => &["json"],
        ".zshrc" | ".zprofile" | ".bashrc" | ".bash_profile" | ".profile" => &["sh"],
        _ if name == ".env" || name.starts_with(".env.") => &["DotENV", "sh"],
        _ if name.starts_with("Dockerfile.") || name.starts_with("Containerfile.") => {
            &["Dockerfile"]
        }
        _ => match ext.to_ascii_lowercase().as_str() {
            "cjs" | "mjs" => &["js"],
            "cts" | "mts" => &["ts"],
            // The fancy-regex bundle excludes the Babel JSX syntax. TSX also parses JSX.
            "jsx" => &["tsx"],
            "jsonc" | "json5" => &["json"],
            "mdx" => &["md"],
            "conf" | "cfg" => &["ini"],
            _ => &[],
        },
    };
    aliases
        .iter()
        .find_map(|alias| SYNTAXES.find_syntax_by_token(alias))
        .or_else(|| {
            source
                .lines()
                .next()
                .and_then(|line| SYNTAXES.find_syntax_by_first_line(line))
        })
}

struct SyntaxSpan {
    range: Range<usize>,
    style: Style,
}

struct SyntaxCache {
    parser: HighlightLines<'static>,
    lines: Vec<Vec<SyntaxSpan>>,
}

#[derive(Default)]
enum Selection {
    #[default]
    None,
    Visual(usize),
    Fixed(RangeInclusive<usize>),
}

pub(super) struct TextPreview {
    text: String,
    starts: Vec<usize>,
    syntax: Option<SyntaxCache>,
    location: FileLocation,
    target_rows: Option<RangeInclusive<usize>>,
    cursor: usize,
    selection: Selection,
    vertical: usize,
    horizontal: u16,
    page: usize,
    initial: bool,
}

impl TextPreview {
    pub(super) fn new(path: &Path, source: &str, location: FileLocation) -> Self {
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
        starts.extend(
            text.match_indices('\n')
                .map(|(index, _)| index + 1)
                .filter(|&start| start < text.len()),
        );
        let syntax = syntax_for(path, &text).map(|syntax| SyntaxCache {
            parser: HighlightLines::new(syntax, &THEME),
            lines: Vec::new(),
        });
        let last = starts.len() - 1;
        let target_rows = location.row.map(|row| {
            let end_row = location.end_row.unwrap_or(row).max(row);
            row.saturating_sub(1).min(last)..=end_row.saturating_sub(1).min(last)
        });
        let cursor = target_rows.as_ref().map_or(0, |rows| *rows.start());
        Self {
            text,
            starts,
            syntax,
            location,
            target_rows,
            cursor,
            selection: Selection::None,
            vertical: 0,
            horizontal: 0,
            page: 1,
            initial: true,
        }
    }

    pub(super) fn location_suffix(&self) -> String {
        let last = self.starts.len();
        let mut location = self.location;
        if location.end_row.is_some_and(|end| end > last) {
            location.row = location.row.map(|row| row.min(last));
            location.end_row = Some(last);
            location.col = None;
            format!("{location} (range clipped at EOF)")
        } else if location.row.is_some_and(|row| row > last) {
            format!("{location} (line past end of file)")
        } else {
            location.to_string()
        }
    }

    fn raw_line(&self, index: usize) -> &str {
        raw_line(&self.text, &self.starts, index)
    }

    fn selection(&self) -> Option<(usize, usize)> {
        match &self.selection {
            Selection::None => None,
            Selection::Visual(anchor) => Some((self.cursor.min(*anchor), self.cursor.max(*anchor))),
            Selection::Fixed(rows) => Some((*rows.start(), *rows.end())),
        }
    }

    pub(super) fn selected_range(&self) -> Option<(usize, usize)> {
        self.selection().map(|(first, last)| (first + 1, last + 1))
    }

    pub(super) fn clear_selection(&mut self) -> bool {
        !matches!(std::mem::take(&mut self.selection), Selection::None)
    }

    fn keep_cursor_visible(&mut self) {
        self.vertical = self
            .vertical
            .min(self.cursor)
            .max((self.cursor + 1).saturating_sub(self.page))
            .min(self.starts.len().saturating_sub(self.page));
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) {
        let half_page = (self.page / 2).max(1);
        let last = self.starts.len() - 1;
        match (key.code, key.modifiers.contains(KeyModifiers::CONTROL)) {
            (KeyCode::Char('d'), true) => {
                self.cursor = (self.cursor + half_page).min(last);
                self.vertical += half_page;
            }
            (KeyCode::Char('u'), true) => {
                self.cursor = self.cursor.saturating_sub(half_page);
                self.vertical = self.vertical.saturating_sub(half_page);
            }
            (KeyCode::Up | KeyCode::Char('k'), false) => {
                self.cursor = self.cursor.saturating_sub(1);
            }
            (KeyCode::Down | KeyCode::Char('j'), false) => {
                self.cursor = (self.cursor + 1).min(last);
            }
            (KeyCode::Left | KeyCode::Char('h'), false) => {
                self.horizontal = self.horizontal.saturating_sub(1);
            }
            (KeyCode::Right | KeyCode::Char('l'), false) => {
                self.horizontal = self.horizontal.saturating_add(1);
            }
            (KeyCode::Home | KeyCode::Char('g'), false) => {
                self.cursor = 0;
                self.horizontal = 0;
            }
            (KeyCode::End | KeyCode::Char('G'), false) => self.cursor = last,
            (KeyCode::Char(' '), false) if key.kind == KeyEventKind::Press => {
                self.selection = if self
                    .selection()
                    .is_some_and(|(first, last)| (first..=last).contains(&self.cursor))
                {
                    Selection::None
                } else {
                    Selection::Fixed(self.cursor..=self.cursor)
                };
            }
            (KeyCode::Char('v' | 'V'), false) if key.kind == KeyEventKind::Press => {
                self.selection = match self.selection {
                    Selection::Visual(anchor) if anchor != self.cursor => {
                        Selection::Fixed(anchor.min(self.cursor)..=anchor.max(self.cursor))
                    }
                    Selection::Visual(_) => Selection::None,
                    _ => Selection::Visual(self.cursor),
                };
            }
            _ => {}
        }
        self.keep_cursor_visible();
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
        let target_start = self.target_rows.as_ref().map(|rows| *rows.start());
        if self.initial {
            self.initial = false;
            if let Some(row) = target_start {
                let context = if self.location.end_row.is_some() {
                    3
                } else {
                    self.page / 2
                };
                self.vertical = self.cursor.saturating_sub(context);
                if let Some(col) = self.location.col {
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
        self.keep_cursor_visible();
        let end = (self.vertical + self.page).min(self.starts.len());
        self.cache_through(end);

        let mut labels = Vec::with_capacity(end - self.vertical);
        let mut lines = Vec::with_capacity(end - self.vertical);
        let selection = self.selection();
        for index in self.vertical..end {
            let manual = selection.is_some_and(|(first, last)| (first..=last).contains(&index));
            let linked = self
                .target_rows
                .as_ref()
                .is_some_and(|rows| rows.contains(&index));
            let row_style = if manual || linked {
                theme::SELECTION
            } else if index == self.cursor {
                Style::new().bg(theme::BAR)
            } else {
                Style::new()
            };
            let y = area.y + (index - self.vertical) as u16;
            frame
                .buffer_mut()
                .set_style(Rect::new(area.x, y, area.width, 1), row_style);
            let marker = if manual { "┃" } else { " " };
            let label_style = if manual {
                row_style.fg(theme::AMBER).bold()
            } else if index == self.cursor {
                row_style.fg(theme::CYAN).bold()
            } else if linked {
                row_style.fg(theme::AMBER)
            } else {
                row_style.fg(theme::MUTED)
            };
            labels.push(Line::styled(
                format!("{:>digits$} {marker}", index + 1),
                label_style,
            ));
            let text = self.raw_line(index).trim_end_matches(['\n', '\r']);
            let styles = self
                .syntax
                .as_ref()
                .map(|cache| cache.lines[index].as_slice())
                .unwrap_or_default();
            let target = self
                .location
                .col
                .filter(|_| Some(index) == target_start)
                .map(|col| {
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
    fn renders_distinct_token_colors_for_native_syntaxes_and_aliases() {
        for (name, source) in [
            (
                "Cargo.toml",
                "[package]\nname = \"rimuru\"\ncount = 12 # comment",
            ),
            (
                "app.ts",
                "export const item: string = 'example'; // comment",
            ),
            (
                "app.tsx",
                "export const View = () => <span className=\"title\">Hello</span>;",
            ),
            (
                "app.jsx",
                "export const View = () => <span className=\"title\">Hello</span>;",
            ),
            (
                "main.rs",
                "pub fn example() -> &'static str { \"example\" } // comment",
            ),
            (
                "app.cjs",
                "const ready = true; module.exports = { ready, name: 'rimuru' }; // comment",
            ),
            (
                "app.mjs",
                "export const ready = true; export const name = 'rimuru'; // comment",
            ),
            ("app.cts", "export const ready: boolean = true; // comment"),
            (
                "app.mts",
                "export const name: string = 'rimuru'; // comment",
            ),
            (
                "settings.jsonc",
                "{\n  \"name\": \"rimuru\", // comment\n  \"ready\": true\n}",
            ),
            (
                ".env.local",
                "# comment\nexport PORT=42\nAPI_URL=\"https://example.com\"\n",
            ),
        ] {
            let mut preview = TextPreview::new(Path::new(name), source, FileLocation::default());
            let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
            terminal
                .draw(|frame| preview.draw(frame, frame.area()))
                .unwrap();
            let colors: std::collections::HashSet<_> = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .filter(|cell| {
                    !cell.symbol().trim().is_empty() && matches!(cell.fg, Color::Rgb(..))
                })
                .map(|cell| cell.fg)
                .collect();
            assert!(colors.len() >= 3, "{name} rendered only {colors:?}");
        }
    }

    #[test]
    fn resolves_aliases_without_replacing_native_syntaxes() {
        for (name, extension, alias) in [
            ("app.cjs", "cjs", "js"),
            ("app.mjs", "mjs", "js"),
            ("app.cts", "cts", "ts"),
            ("app.mts", "mts", "ts"),
            ("app.jsx", "jsx", "tsx"),
            ("settings.jsonc", "jsonc", "json"),
            ("settings.json5", "json5", "json"),
            (".prettierrc", "", "json"),
            (".eslintrc", "", "json"),
            (".babelrc", "", "json"),
            ("README.mdx", "mdx", "md"),
            (".env", "", "DotENV"),
            (".env.local", "local", "DotENV"),
            (".zshrc", "", "sh"),
            (".zprofile", "", "sh"),
            (".bashrc", "", "sh"),
            (".bash_profile", "", "sh"),
            (".profile", "", "sh"),
            ("justfile", "", "Makefile"),
            ("Justfile", "", "Makefile"),
            (".dockerignore", "", "Git Ignore"),
            (".npmignore", "", "Git Ignore"),
            (".prettierignore", "", "Git Ignore"),
            (".eslintignore", "", "Git Ignore"),
            ("app.conf", "conf", "ini"),
            ("app.cfg", "cfg", "ini"),
        ] {
            let expected = SYNTAXES
                .find_syntax_by_extension(name)
                .or_else(|| SYNTAXES.find_syntax_by_extension(extension))
                .or_else(|| SYNTAXES.find_syntax_by_token(alias))
                .unwrap_or_else(|| panic!("No expected syntax for {name}"));
            let actual =
                syntax_for(Path::new(name), "").unwrap_or_else(|| panic!("No syntax for {name}"));
            assert!(
                std::ptr::eq(actual, expected),
                "{name} matched {} instead of {}",
                actual.name,
                expected.name
            );
        }
    }

    #[test]
    fn identifies_special_filenames_and_modern_language_extensions() {
        for (path, token) in [
            ("Cargo.toml", "toml"),
            ("herdr-plugin.toml", "toml"),
            ("Cargo.lock", "toml"),
            ("Dockerfile", "Dockerfile"),
            ("Containerfile.dev", "Dockerfile"),
            ("Makefile", "Makefile"),
            ("GNUmakefile", "Makefile"),
            (".gitignore", "Git Ignore"),
            ("config.zig", "Zig"),
            ("view.swift", "Swift"),
            ("app.kt", "Kotlin"),
            ("view.vue", "Vue"),
            ("view.svelte", "Svelte"),
            ("schema.sql", "SQL"),
        ] {
            let syntax = syntax_for(Path::new(path), "")
                .unwrap_or_else(|| panic!("{path} was not recognized"));
            assert_eq!(
                syntax.name,
                SYNTAXES.find_syntax_by_token(token).unwrap().name,
                "{path}"
            );
        }
    }

    #[test]
    fn moves_cursor_follows_the_viewport_and_keeps_horizontal_scroll_independent() {
        let mut preview = TextPreview::new(
            Path::new("main.rs"),
            &"fn line() {}\n".repeat(30),
            FileLocation {
                row: Some(12),
                ..FileLocation::default()
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(50, 6)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let input = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!((preview.cursor, preview.vertical), (11, 8));
        let gutter = &terminal.backend().buffer()[(0, 3)];
        assert!(gutter.modifier.contains(Modifier::BOLD));
        assert_eq!(gutter.fg, theme::CYAN);
        preview.handle_key(input(KeyCode::Char('j')));
        preview.handle_key(input(KeyCode::Up));
        assert_eq!(preview.cursor, 11);
        preview.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!((preview.cursor, preview.vertical), (14, 11));
        preview.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!((preview.cursor, preview.vertical), (11, 8));
        preview.handle_key(input(KeyCode::Char('G')));
        assert_eq!((preview.cursor, preview.vertical), (29, 24));
        preview.handle_key(input(KeyCode::Char('l')));
        assert_eq!((preview.cursor, preview.horizontal), (29, 1));
        preview.handle_key(input(KeyCode::Char('g')));
        assert_eq!(
            (preview.cursor, preview.vertical, preview.horizontal),
            (0, 0, 0)
        );
    }

    #[test]
    fn toggles_single_rows_and_expands_shrinks_and_locks_visual_ranges() {
        let mut preview = TextPreview::new(
            Path::new("file.txt"),
            "one\ntwo\nthree\nfour\nfive",
            FileLocation::default(),
        );
        let input = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut terminal = Terminal::new(TestBackend::new(30, 5)).unwrap();
        preview.handle_key(input(KeyCode::Down));
        preview.handle_key(input(KeyCode::Char(' ')));
        assert_eq!(preview.selected_range(), Some((2, 2)));
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(2, 1)].symbol(), "┃");
        assert_eq!(buffer[(0, 1)].fg, theme::AMBER);
        assert_eq!(buffer[(29, 1)].bg, theme::SELECTED);
        preview.handle_key(input(KeyCode::Char(' ')));
        assert_eq!(preview.selected_range(), None);

        preview.handle_key(input(KeyCode::Char('v')));
        preview.handle_key(input(KeyCode::Char('G')));
        assert_eq!(preview.selected_range(), Some((2, 5)));
        preview.handle_key(input(KeyCode::Char('k')));
        assert_eq!(preview.selected_range(), Some((2, 4)));
        preview.handle_key(input(KeyCode::Char('g')));
        assert_eq!(preview.selected_range(), Some((1, 2)));
        preview.handle_key(input(KeyCode::Char('V')));
        preview.handle_key(input(KeyCode::Char('G')));
        assert_eq!(preview.selected_range(), Some((1, 2)));
        assert!(preview.clear_selection());
        assert!(!preview.clear_selection());
        preview.handle_key(input(KeyCode::Char('v')));
        preview.handle_key(input(KeyCode::Char('v')));
        assert_eq!(preview.selected_range(), None);
    }

    #[test]
    fn renders_truecolor_and_preserves_a_target_column() {
        let mut preview = TextPreview::new(
            Path::new("main.rs"),
            "fn hello() {\n\t界abc\n}\n",
            FileLocation {
                row: Some(2),
                col: Some(4),
                ..FileLocation::default()
            },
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
    fn highlights_every_row_in_the_range_across_the_full_preview_width() {
        let source = "fn line() {}\n".repeat(45);
        let mut preview = TextPreview::new(
            Path::new("main.rs"),
            &source,
            FileLocation {
                row: Some(37),
                end_row: Some(40),
                col: None,
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(preview.location_suffix(), ":37-40");
        assert_eq!(buffer[(0, 0)].symbol(), "3");
        assert_eq!(buffer[(1, 0)].symbol(), "4");
        for row in 0..10 {
            if (3..=6).contains(&row) {
                assert_eq!(
                    buffer[(0, row)].fg,
                    if row == 3 { theme::CYAN } else { theme::AMBER }
                );
                for col in 0..60 {
                    assert_eq!(buffer[(col, row)].bg, theme::SELECTED, "cell {col},{row}");
                }
            } else {
                assert_eq!(buffer[(0, row)].fg, theme::MUTED);
                assert_eq!(buffer[(59, row)].bg, Color::Reset);
            }
        }
    }

    #[test]
    fn clips_ranges_to_the_last_actual_line_and_reports_eof() {
        let mut preview = TextPreview::new(
            Path::new("main.rs"),
            "first\nsecond\n\nfourth\n",
            FileLocation {
                row: Some(2),
                end_row: Some(99),
                col: None,
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(preview.location_suffix(), ":2-4 (range clipped at EOF)");
        for row in 0..8 {
            let background = if (1..=3).contains(&row) {
                theme::SELECTED
            } else {
                Color::Reset
            };
            assert_eq!(buffer[(39, row)].bg, background);
        }
        assert_eq!(buffer[(0, 4)].symbol(), " ");

        let beyond = TextPreview::new(
            Path::new("main.rs"),
            "first\nsecond\n",
            FileLocation {
                row: Some(10),
                end_row: Some(20),
                col: None,
            },
        );
        assert_eq!(beyond.location_suffix(), ":2 (range clipped at EOF)");
        assert_eq!(beyond.target_rows, Some(1..=1));
    }

    #[test]
    fn recognizes_shebang_and_only_highlights_through_the_viewport_once() {
        let source = format!("#!/bin/bash\n{}", "echo hi\n".repeat(1_000));
        let mut preview = TextPreview::new(Path::new("script"), &source, FileLocation::default());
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

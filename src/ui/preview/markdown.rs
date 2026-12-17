//! Markdown rendering with source line ranges for navigation and review anchors.

use std::{
    ops::{Range, RangeInclusive},
    path::Path,
};

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{super::theme, text::highlight_fence};

pub(super) struct RenderedLine {
    pub line: Line<'static>,
    pub source_rows: RangeInclusive<usize>,
}

#[derive(Default)]
struct ContentLine {
    spans: Vec<Span<'static>>,
    rows: Option<RangeInclusive<usize>>,
    style: Style,
}

impl ContentLine {
    fn mark(&mut self, rows: RangeInclusive<usize>) {
        self.rows = Some(match self.rows.take() {
            Some(old) => *old.start().min(rows.start())..=*old.end().max(rows.end()),
            None => rows,
        });
    }

    fn render(&self, width: usize, output: &mut Vec<RenderedLine>) {
        let Some(source_rows) = &self.rows else {
            return;
        };
        output.extend(
            wrap_spans(&self.spans, width)
                .into_iter()
                .map(|spans| RenderedLine {
                    line: Line::from(spans).style(self.style),
                    source_rows: source_rows.clone(),
                }),
        );
    }
}

struct TableRow {
    cells: Vec<ContentLine>,
    rows: RangeInclusive<usize>,
}

struct Table {
    columns: usize,
    rows: Vec<TableRow>,
    last_source_row: usize,
}

enum Block {
    Text(ContentLine),
    Rule(usize),
    Table(Table),
}

pub(super) struct Markdown {
    blocks: Vec<Block>,
    width: usize,
    pub lines: Vec<RenderedLine>,
    pub rendered: bool,
    pub cursor: usize,
}

pub(super) fn supports(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["md", "markdown", "mdx"]
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
        })
}

impl Markdown {
    pub fn new(source: &str, starts: &[usize]) -> Self {
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut document = Builder::default();
        // Event byte ranges map through the source line offsets before layout or
        // wrapping, so reviews selected in rendered Markdown cite the original file.
        for (event, offsets) in Parser::new_ext(source, options).into_offset_iter() {
            document.event(event, offsets, starts);
        }
        document.flush();
        let mut markdown = Self {
            blocks: document.blocks,
            width: 0,
            lines: Vec::new(),
            rendered: true,
            cursor: 0,
        };
        markdown.layout(76, starts.len(), 0);
        markdown
    }

    pub fn layout(&mut self, width: usize, source_len: usize, source_cursor: usize) -> bool {
        let width = width.max(1);
        if self.width == width {
            return false;
        }
        self.width = width;
        let mut lines = Vec::new();
        for block in &self.blocks {
            match block {
                Block::Text(line) => line.render(width, &mut lines),
                Block::Rule(row) => lines.push(RenderedLine {
                    line: Line::styled("─".repeat(width), Style::new().fg(theme::MUTED)),
                    source_rows: *row..=*row,
                }),
                Block::Table(table) => table.render(width, &mut lines),
            }
        }
        self.lines.clear();
        let mut next = 0;
        for line in lines {
            for row in next..*line.source_rows.start() {
                self.lines.push(blank(row));
            }
            next = next.max(line.source_rows.end() + 1);
            self.lines.push(line);
        }
        self.lines.extend((next..source_len).map(blank));
        self.cursor = self.first_row(source_cursor);
        true
    }

    pub fn first_row(&self, source_row: usize) -> usize {
        self.lines
            .partition_point(|line| *line.source_rows.end() < source_row)
            .min(self.lines.len() - 1)
    }

    pub fn last_row(&self, source_row: usize) -> usize {
        self.lines
            .partition_point(|line| *line.source_rows.start() <= source_row)
            .saturating_sub(1)
    }
}

fn blank(row: usize) -> RenderedLine {
    RenderedLine {
        line: Line::default(),
        source_rows: row..=row,
    }
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    line: ContentLine,
    quote_depth: usize,
    lists: Vec<Option<u64>>,
    prefix: Vec<Span<'static>>,
    styles: Vec<Style>,
    fence: Option<Fence>,
    table: Option<Table>,
    cells: Vec<ContentLine>,
}

struct Fence {
    language: String,
    next_row: usize,
    code: String,
}

fn row_at(starts: &[usize], offset: usize) -> usize {
    starts
        .partition_point(|&start| start <= offset)
        .saturating_sub(1)
}

impl Builder {
    fn style(&self) -> Style {
        let base = if self.quote_depth > 0 {
            Style::new().fg(theme::BLUE).italic()
        } else {
            Style::new()
        };
        self.styles
            .iter()
            .fold(base, |style, &next| style.patch(next))
    }

    fn flush(&mut self) {
        if self.line.rows.is_some() {
            self.blocks
                .push(Block::Text(std::mem::take(&mut self.line)));
        }
    }

    fn push(&mut self, text: &str, rows: RangeInclusive<usize>, style: Style) {
        if self.line.spans.is_empty() && self.table.is_none() {
            if self.quote_depth > 0 {
                self.line.spans.push(Span::styled(
                    "▎ ".repeat(self.quote_depth),
                    Style::new().fg(theme::BLUE),
                ));
            }
            self.line.spans.append(&mut self.prefix);
        }
        self.line.mark(rows);
        self.line.spans.push(Span::styled(
            text.replace('\t', "    ").replace('\r', ""),
            self.style().patch(style),
        ));
    }

    fn event(&mut self, event: Event<'_>, offsets: Range<usize>, starts: &[usize]) {
        let first = row_at(starts, offsets.start);
        let last = row_at(starts, offsets.end.saturating_sub(1));
        match event {
            Event::Start(tag) => self.start(tag, first),
            Event::End(tag) => self.end(tag, first..=last),
            Event::Text(text) if self.fence.is_some() => {
                self.fence.as_mut().unwrap().code.push_str(&text);
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                for (index, line) in text.split_terminator('\n').enumerate() {
                    if index > 0 {
                        self.flush();
                    }
                    self.push(
                        line,
                        (first + index).min(last)..=(first + index).min(last),
                        Style::new(),
                    );
                }
            }
            Event::Code(code) => self.push(
                &code.replace('\n', " "),
                first..=last,
                Style::new().fg(theme::CYAN).bg(theme::BAR),
            ),
            Event::SoftBreak | Event::HardBreak => {
                if self.table.is_none() {
                    self.flush();
                } else {
                    self.push(" ", first..=last, Style::new());
                }
            }
            Event::Rule => {
                self.flush();
                self.blocks.push(Block::Rule(first));
            }
            Event::TaskListMarker(done) => self.push(
                if done { "[x] " } else { "[ ] " },
                first..=last,
                Style::new().fg(if done { theme::GREEN } else { theme::MUTED }),
            ),
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, first: usize) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush();
                self.styles.push(heading(level));
            }
            Tag::Strong => self.styles.push(Style::new().bold()),
            Tag::Emphasis => self.styles.push(Style::new().italic()),
            Tag::Strikethrough => self.styles.push(Style::new().crossed_out()),
            Tag::Link { .. } | Tag::Image { .. } => {
                self.styles.push(Style::new().fg(theme::CYAN).underlined())
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote_depth += 1;
            }
            Tag::List(number) => self.lists.push(number),
            Tag::Item => {
                self.flush();
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last_mut().and_then(Option::as_mut) {
                    Some(number) => {
                        let marker = format!("{number}. ");
                        *number = number.saturating_add(1);
                        marker
                    }
                    None if depth.is_multiple_of(2) => "• ".into(),
                    None => "◦ ".into(),
                };
                self.prefix.push(Span::styled(
                    format!("{}{marker}", "  ".repeat(depth)),
                    Style::new().fg(theme::AMBER),
                ));
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let (language, next_row) = match kind {
                    CodeBlockKind::Fenced(language) => (
                        language
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_owned(),
                        first + 1,
                    ),
                    CodeBlockKind::Indented => (String::new(), first),
                };
                self.fence = Some(Fence {
                    language,
                    next_row,
                    code: String::new(),
                });
            }
            Tag::Table(columns) => {
                self.flush();
                self.table = Some(Table {
                    columns: columns.len(),
                    rows: Vec::new(),
                    last_source_row: first,
                });
            }
            Tag::TableHead => self.styles.push(Style::new().fg(theme::CYAN).bold()),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd, rows: RangeInclusive<usize>) {
        match tag {
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::Strong
            | TagEnd::Emphasis
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Image => {
                self.styles.pop();
            }
            TagEnd::Paragraph => self.flush(),
            TagEnd::Item => {
                if !self.prefix.is_empty() {
                    self.push("", *rows.start()..=*rows.start(), Style::new());
                }
                self.flush();
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote_depth -= 1;
            }
            TagEnd::CodeBlock => {
                let Some(fence) = self.fence.take() else {
                    return;
                };
                for (index, spans) in highlight_fence(&fence.language, &fence.code)
                    .into_iter()
                    .enumerate()
                {
                    let row = (fence.next_row + index).min(*rows.end());
                    let mut code = vec![Span::raw("  ")];
                    code.extend(spans);
                    self.blocks.push(Block::Text(ContentLine {
                        spans: code,
                        rows: Some(row..=row),
                        style: Style::new().bg(theme::PANEL),
                    }));
                }
            }
            TagEnd::TableCell => self.cells.push(std::mem::take(&mut self.line)),
            TagEnd::TableHead | TagEnd::TableRow => {
                if tag == TagEnd::TableHead {
                    self.styles.pop();
                }
                if let Some(table) = &mut self.table {
                    table.rows.push(TableRow {
                        cells: std::mem::take(&mut self.cells),
                        rows,
                    });
                }
            }
            TagEnd::Table => {
                if let Some(mut table) = self.table.take() {
                    table.last_source_row = *rows.end();
                    self.blocks.push(Block::Table(table));
                }
            }
            _ => {}
        }
    }
}

fn heading(level: HeadingLevel) -> Style {
    let color = match level {
        HeadingLevel::H1 => theme::CYAN,
        HeadingLevel::H2 => theme::BLUE,
        HeadingLevel::H3 => theme::GREEN,
        HeadingLevel::H4 => theme::AMBER,
        HeadingLevel::H5 => theme::RED,
        HeadingLevel::H6 => theme::TEXT,
    };
    let style = Style::new().fg(color).bold();
    if level == HeadingLevel::H1 {
        style.underlined()
    } else {
        style
    }
}

impl Table {
    fn render(&self, width: usize, output: &mut Vec<RenderedLine>) {
        if self.columns == 0 {
            return;
        }
        let gap = 3;
        let columns = self.columns;
        if width < columns + gap * (columns - 1) {
            // Stack cells when even a one-column slot per cell would not fit.
            for row in &self.rows {
                for cell in &row.cells {
                    output.extend(wrap_spans(&cell.spans, width).into_iter().map(|spans| {
                        RenderedLine {
                            line: Line::from(spans),
                            source_rows: row.rows.clone(),
                        }
                    }));
                }
            }
            return;
        }
        let budget = width - gap * (columns - 1);
        let mut widths = vec![1; columns];
        for row in &self.rows {
            for (max, cell) in widths.iter_mut().zip(&row.cells) {
                *max = (*max).max(cell.spans.iter().map(Span::width).sum());
            }
        }
        let mut remaining = budget - columns;
        let mut sizes = vec![1; columns];
        // Grow columns evenly until their content fits or the viewport is full.
        while remaining > 0 {
            let mut grew = false;
            for (size, max) in sizes.iter_mut().zip(&widths) {
                if remaining > 0 && *size < *max {
                    *size += 1;
                    remaining -= 1;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        for (index, row) in self.rows.iter().enumerate() {
            let cells: Vec<_> = row
                .cells
                .iter()
                .zip(&sizes)
                .map(|(cell, &width)| wrap_spans(&cell.spans, width))
                .collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or(1);
            for y in 0..height {
                let mut line = Vec::new();
                for (col, size) in sizes.iter().enumerate() {
                    if col > 0 {
                        line.push(Span::styled(" │ ", Style::new().fg(theme::MUTED)));
                    }
                    let spans = cells.get(col).and_then(|cell| cell.get(y));
                    let used = spans.map_or(0, |spans| spans.iter().map(Span::width).sum());
                    line.extend(spans.into_iter().flatten().cloned());
                    line.push(Span::raw(" ".repeat(size.saturating_sub(used))));
                }
                output.push(RenderedLine {
                    line: Line::from(line),
                    source_rows: row.rows.clone(),
                });
            }
            if index == 0 {
                let separator = sizes
                    .iter()
                    .map(|size| "─".repeat(*size))
                    .collect::<Vec<_>>()
                    .join("─┼─");
                let source = (row.rows.end() + 1).min(self.last_source_row);
                output.push(RenderedLine {
                    line: Line::styled(separator, Style::new().fg(theme::MUTED)),
                    source_rows: source..=source,
                });
            }
        }
    }
}

fn wrap_spans(spans: &[Span<'static>], width: usize) -> Vec<Vec<Span<'static>>> {
    let mut output = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for span in spans {
        for word in span.content.split_word_bounds() {
            let word_width = word.width();
            if used > 0 && word_width <= width && used + word_width > width {
                output.push(std::mem::take(&mut row));
                used = 0;
                if word.trim().is_empty() {
                    continue;
                }
            }
            for glyph in word.graphemes(true) {
                let (glyph, cells) = if glyph.width() > width {
                    ("�", 1)
                } else {
                    (glyph, glyph.width())
                };
                if used + cells > width {
                    output.push(std::mem::take(&mut row));
                    used = 0;
                    if glyph.trim().is_empty() {
                        continue;
                    }
                }
                match row.last_mut() {
                    Some(last) if last.style == span.style => last.content.to_mut().push_str(glyph),
                    _ => row.push(Span::styled(glyph.to_owned(), span.style)),
                }
                used += cells;
            }
        }
    }
    if !row.is_empty() || output.is_empty() {
        output.push(row);
    }
    output
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Color, Modifier};

    use super::*;

    fn parse(source: &str) -> Markdown {
        let starts = std::iter::once(0)
            .chain(
                source
                    .match_indices('\n')
                    .map(|(index, _)| index + 1)
                    .filter(|&start| start < source.len()),
            )
            .collect::<Vec<_>>();
        Markdown::new(source, &starts)
    }

    fn content(line: &RenderedLine) -> String {
        line.line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn renders_styled_blocks_and_maps_each_to_source() {
        let source = "# Heading\n\n**bold** *italic* ~~strike~~ `cmd` [link](https://example.com)\n\n- [x] done\n  - nested\n\n3. third\n\n> quote\n\n---\n\n```rust\nlet green = true;\nlet red = false;\n```\n\n| Name | Value |\n| --- | --- |\n| a | b |\n";
        let markdown = parse(source);
        let find = |needle: &str| {
            markdown
                .lines
                .iter()
                .find(|line| content(line).contains(needle))
                .unwrap()
        };
        for (text, row) in [
            ("Heading", 0),
            ("bold", 2),
            ("• [x] done", 4),
            ("◦ nested", 5),
            ("3. third", 7),
            ("▎ quote", 9),
            ("─", 11),
            ("let green", 14),
            ("let red", 15),
            ("Name", 18),
            ("┼", 19),
            ("│ b", 20),
        ] {
            assert_eq!(find(text).source_rows, row..=row, "{text}");
        }
        let heading = &find("Heading").line.spans[0];
        assert_eq!(heading.style.fg, Some(theme::CYAN));
        assert!(
            heading
                .style
                .add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
        );
        let styled = &find("bold").line.spans;
        for (token, modifier) in [
            ("bold", Modifier::BOLD),
            ("italic", Modifier::ITALIC),
            ("strike", Modifier::CROSSED_OUT),
            ("link", Modifier::UNDERLINED),
        ] {
            assert!(styled.iter().any(|span| span.content == token && span.style.add_modifier.contains(modifier)), "{token}");
        }
        assert!(
            styled
                .iter()
                .any(|span| span.content == "cmd" && span.style.bg == Some(theme::BAR))
        );
        let code = &find("let green").line;
        assert_eq!(code.style.bg, Some(theme::PANEL));
        let colors = code
            .spans
            .iter()
            .filter_map(|span| match span.style.fg {
                Some(Color::Rgb(r, g, b)) => Some((r, g, b)),
                _ => None,
            })
            .collect::<std::collections::HashSet<_>>();
        assert!(colors.len() > 1);
        assert!(
            find("Name").line.spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn retains_every_table_cell_in_a_narrow_view() {
        let mut markdown = parse("| One | Two | Three |\n| --- | --- | --- |\n| a | b | c |");
        markdown.layout(5, 3, 2);
        let body: Vec<_> = markdown
            .lines
            .iter()
            .filter(|line| line.source_rows == (2..=2))
            .map(content)
            .collect();
        assert_eq!(body, ["a", "b", "c"]);
        assert!(markdown.lines.iter().all(|line| line.line.width() <= 5));
    }

    #[test]
    fn reflows_wide_text_without_losing_the_source_row_or_glyphs() {
        let mut markdown = parse("a\n\n你好世界 hello world\nnext");
        assert!(markdown.layout(8, 4, 2));
        let first = markdown.first_row(2);
        let last = markdown.last_row(2);
        assert!(last > first);
        assert_eq!(markdown.cursor, first);
        let lines = &markdown.lines[first..=last];
        assert!(
            lines
                .iter()
                .all(|line| line.source_rows == (2..=2) && line.line.width() <= 8)
        );
        let rendered: String = lines.iter().map(content).collect();
        assert_eq!(
            rendered
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>(),
            "你好世界helloworld"
        );
        assert!(!markdown.layout(8, 4, 2));
    }
}

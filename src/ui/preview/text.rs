//! Syntax-highlighted source and rendered Markdown previews with line selections and inline review.

use std::{
    borrow::Cow,
    ops::{Range, RangeInclusive},
    path::Path,
    sync::LazyLock,
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Padding, Paragraph},
};
use syntect::{
    easy::HighlightLines,
    highlighting::{FontStyle, Theme},
    parsing::{SyntaxReference, SyntaxSet},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::refs::FileLocation;

use super::{
    super::{
        comment::{Comment, Outcome},
        mouse,
        search::{self, Search},
        theme,
    },
    markdown::{self, Markdown},
    rows::{Card, CardContent, DisplayRow, Projection, wrap_comment},
};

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

pub(in crate::ui) struct Selection {
    rows: RangeInclusive<usize>,
    comment: Option<String>,
}

impl Selection {
    pub(in crate::ui) fn range(&self) -> (usize, usize) {
        (*self.rows.start() + 1, *self.rows.end() + 1)
    }

    pub(in crate::ui) fn comment(&self) -> Option<&str> {
        self.comment.as_deref()
    }
}

struct InlineEditor {
    selection: usize,
    draft: Comment,
}

pub(super) struct TextPreview {
    text: String,
    starts: Vec<usize>,
    syntax: Option<SyntaxCache>,
    markdown: Option<Box<Markdown>>,
    location: FileLocation,
    cursor: usize,
    card_focus: Option<usize>,
    selections: Vec<Selection>,
    visual: Option<RangeInclusive<usize>>,
    editor: Option<InlineEditor>,
    card_width: u16,
    vertical: usize,
    horizontal: u16,
    page: usize,
    initial: bool,
    mouse_area: Rect,
    card_x: u16,
    drag: Option<(mouse::Drag, RangeInclusive<usize>)>,
    manual_scroll: bool,
    pub(super) search: Search,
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
        let markdown = markdown::supports(path).then(|| {
            let mut markdown = Markdown::new(&text, &starts);
            markdown.cursor = markdown.first_row(cursor);
            Box::new(markdown)
        });
        Self {
            text,
            starts,
            syntax,
            markdown,
            location,
            cursor,
            card_focus: None,
            selections: target_rows
                .into_iter()
                .map(|rows| Selection {
                    rows,
                    comment: None,
                })
                .collect(),
            visual: None,
            editor: None,
            card_width: 76,
            vertical: 0,
            horizontal: 0,
            page: 1,
            initial: true,
            mouse_area: Rect::default(),
            card_x: 0,
            drag: None,
            manual_scroll: false,
            search: Search::default(),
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

    pub(super) fn is_markdown(&self) -> bool {
        self.markdown.is_some()
    }

    fn rendered(&self) -> Option<&Markdown> {
        self.markdown
            .as_deref()
            .filter(|markdown| markdown.rendered)
    }

    fn display_cursor(&self) -> usize {
        self.rendered()
            .map_or(self.cursor, |markdown| markdown.cursor)
    }

    fn display_len(&self) -> usize {
        self.rendered()
            .map_or(self.starts.len(), |markdown| markdown.lines.len())
    }

    fn source_rows(&self, row: usize) -> RangeInclusive<usize> {
        self.rendered().map_or(row..=row, |markdown| {
            markdown.lines[row].source_rows.clone()
        })
    }

    fn move_display(&mut self, row: usize) {
        let row = row.min(self.display_len() - 1);
        if let Some(markdown) = self.markdown.as_mut().filter(|markdown| markdown.rendered) {
            markdown.cursor = row;
            self.cursor = *markdown.lines[row].source_rows.start();
        } else {
            self.cursor = row;
        }
    }

    fn move_source(&mut self, row: usize, end: bool) {
        self.cursor = row;
        if let Some(markdown) = self.markdown.as_mut().filter(|markdown| markdown.rendered) {
            markdown.cursor = if end {
                markdown.last_row(row)
            } else {
                markdown.first_row(row)
            };
        }
    }

    fn visual_rows(&self) -> Option<RangeInclusive<usize>> {
        let anchor = self.visual.as_ref()?;
        let current = self.source_rows(self.display_cursor());
        Some(*anchor.start().min(current.start())..=*anchor.end().max(current.end()))
    }

    fn selection_in(&self, rows: &RangeInclusive<usize>) -> Option<usize> {
        let index = self
            .selections
            .partition_point(|selection| selection.rows.end() < rows.start());
        self.selections
            .get(index)
            .filter(|selection| selection.rows.start() <= rows.end())
            .map(|_| index)
    }

    fn current_selection(&self) -> Option<usize> {
        self.selection_in(&(self.cursor..=self.cursor))
            .or_else(|| self.selection_in(&self.source_rows(self.display_cursor())))
    }

    fn insert_selection(&mut self, rows: RangeInclusive<usize>) -> usize {
        let start = self
            .selections
            .partition_point(|selection| selection.rows.end() < rows.start());
        let end = self
            .selections
            .partition_point(|selection| selection.rows.start() <= rows.end());
        let mut first = *rows.start();
        let mut last = *rows.end();
        let mut comments = Vec::new();
        for selection in self.selections.drain(start..end) {
            first = first.min(*selection.rows.start());
            last = last.max(*selection.rows.end());
            comments.extend(selection.comment);
        }
        self.selections.insert(
            start,
            Selection {
                rows: first..=last,
                comment: (!comments.is_empty()).then(|| comments.join("\n")),
            },
        );
        start
    }

    fn lock_visual(&mut self) -> Option<usize> {
        let rows = self.visual_rows()?;
        self.visual = None;
        Some(self.insert_selection(rows))
    }

    pub(super) fn escape(&mut self) {
        if self.search.clear() {
            return;
        }
        self.card_focus = None;
        self.drag = None;
        if self.visual.take().is_none() {
            self.clear_selections();
        }
    }

    pub(super) fn clear_selections(&mut self) -> bool {
        self.card_focus = None;
        let changed = self.visual.take().is_some() || !self.selections.is_empty();
        self.selections.clear();
        changed
    }

    pub(super) fn remove_review_selection(&mut self, range: (usize, usize)) {
        self.card_focus = None;
        self.selections
            .retain(|selection| selection.range() != range);
    }

    pub(super) fn take_review(&mut self) -> Vec<Selection> {
        std::mem::take(&mut self.selections)
    }

    pub(super) fn restore_review(&mut self, mut selections: Vec<Selection>, jump: bool) {
        let last = self.starts.len() - 1;
        selections.retain_mut(|selection| {
            let first = *selection.rows.start();
            selection.rows = first..=(*selection.rows.end()).min(last);
            first <= last
        });
        let target = if jump {
            self.selections.pop().map(|selection| selection.rows)
        } else {
            None
        };
        self.selections = selections;
        if let Some(rows) = target {
            self.insert_selection(rows);
        }
    }

    pub(super) fn selections(&self) -> &[Selection] {
        &self.selections
    }

    pub(super) fn finish_visual(&mut self) {
        self.drag = None;
        self.lock_visual();
    }

    pub(super) fn progress(&self) -> (usize, usize, usize, bool, bool) {
        (
            self.cursor + 1,
            self.starts.len(),
            self.selections.len(),
            self.visual.is_some(),
            self.rendered().is_some(),
        )
    }

    pub(super) fn has_line_selection(&self) -> bool {
        self.visual.is_some() || !self.selections.is_empty()
    }

    pub(super) fn start_comment(&mut self, path: &Path, base: Option<&Path>) -> bool {
        let Some(index) = self
            .lock_visual()
            .or_else(|| self.current_selection())
            .or_else(|| (self.selections.len() == 1).then_some(0))
        else {
            return false;
        };
        self.edit_comment(index, path, base);
        true
    }

    fn edit_comment(&mut self, index: usize, path: &Path, base: Option<&Path>) {
        let range = self.selections[index].range();
        self.move_source(range.1 - 1, true);
        self.card_focus = None;
        self.manual_scroll = false;
        let selection = &self.selections[index];
        self.editor = Some(InlineEditor {
            selection: index,
            draft: Comment::new(
                path,
                base,
                Some(range),
                selection.comment.as_deref().unwrap_or_default(),
            ),
        });
    }

    pub(super) fn editing_comment(&self) -> bool {
        self.editor.is_some()
    }

    pub(super) fn handle_comment(&mut self, key: KeyEvent) -> bool {
        let Some(editor) = self.editor.as_mut() else {
            return false;
        };
        match editor.draft.handle_key(key) {
            Outcome::Editing => false,
            Outcome::Cancelled => {
                self.editor = None;
                false
            }
            Outcome::Saved(text) => {
                self.selections[editor.selection].comment = Some(text);
                self.editor = None;
                true
            }
        }
    }

    fn jump_selection(&mut self, forward: bool) {
        let next = if let Some(index) = self.current_selection() {
            if forward {
                Some(index + 1)
            } else {
                index.checked_sub(1)
            }
        } else {
            let index = self
                .selections
                .partition_point(|selection| *selection.rows.start() < self.cursor);
            if forward {
                Some(index)
            } else {
                index.checked_sub(1)
            }
        };
        if let Some(selection) = next.and_then(|index| self.selections.get(index)) {
            self.move_source(*selection.rows.start(), false);
        }
    }

    // Keep the cursor and selections on source rows. Saved cards and the editor occupy
    // additional viewport rows without shifting the references sent to the agent.
    fn projection(&self) -> Projection {
        Projection::new(
            self.display_len(),
            self.selections
                .iter()
                .enumerate()
                .filter_map(|(index, selection)| {
                    let source_end = *selection.rows.end();
                    let after = self
                        .rendered()
                        .map_or(source_end, |markdown| markdown.last_row(source_end));
                    if self
                        .editor
                        .as_ref()
                        .is_some_and(|editor| editor.selection == index)
                    {
                        return Some((
                            after,
                            CardContent::Editor,
                            if self.page >= 5 { 4 } else { 3 },
                        ));
                    }
                    let text = selection.comment.as_deref()?;
                    let label = format!(
                        " Comment queued · {} ",
                        FileLocation {
                            row: Some(*selection.rows.start() + 1),
                            end_row: Some(source_end + 1),
                            col: None,
                        }
                    );
                    let lines =
                        wrap_comment(text, usize::from(self.card_width.saturating_sub(4).max(1)));
                    let height = lines.len() + 2;
                    Some((
                        after,
                        CardContent::Comment {
                            selection: index,
                            label,
                            lines,
                        },
                        height,
                    ))
                }),
        )
    }

    fn keep_cursor_visible(&mut self, projection: &Projection) {
        let displayed = self.display_cursor();
        let cursor = projection.content_position(displayed);
        let (first, end) = if let Some(card) = projection
            .cards
            .iter()
            .find(|card| matches!(card.content, CardContent::Editor))
        {
            let end = card.top + card.height;
            let first = if card.height < self.page {
                card.top - 1
            } else {
                card.top
            };
            (first, end)
        } else if let Some(position) = self.card_focus {
            (position, position + 1)
        } else if let Some(card) = projection.cards.iter().find(|card| card.after == displayed) {
            (cursor, (card.top + card.height).min(cursor + self.page))
        } else {
            (cursor, cursor + 1)
        };
        self.vertical = self
            .vertical
            .max(end.saturating_sub(self.page))
            .min(first)
            .min(projection.len.saturating_sub(self.page));
    }

    fn rebuild_search(&mut self) {
        if let Some(markdown) = self.markdown.as_ref().filter(|markdown| markdown.rendered) {
            self.search.rebuild(markdown.lines.iter().map(|row| {
                row.line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            }));
        } else {
            self.search.rebuild((0..self.starts.len()).map(|index| {
                expanded_text(
                    raw_line(&self.text, &self.starts, index).trim_end_matches(['\n', '\r']),
                )
            }));
        }
        self.jump_to_match();
    }

    fn jump_to_match(&mut self) {
        let Some(row) = self.search.active_row() else {
            return;
        };
        self.manual_scroll = false;
        self.card_focus = None;
        self.drag = None;
        self.move_display(row);
        if self.rendered().is_none() {
            self.horizontal = self.search.horizontal(
                &expanded_text(self.raw_line(row).trim_end_matches(['\n', '\r'])),
                self.horizontal,
                self.card_width,
            );
        }
        self.keep_cursor_visible(&self.projection());
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) {
        match self.search.handle_key(key, self.display_cursor()) {
            search::Action::Rebuild => {
                self.rebuild_search();
                return;
            }
            search::Action::Jump => {
                self.jump_to_match();
                return;
            }
            search::Action::Consumed => return,
            search::Action::Unhandled => {}
        }
        self.manual_scroll = false;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let last = self.display_len() - 1;
        let previous_focus = self.card_focus.take();
        match (key.code, control) {
            (KeyCode::Char(direction @ ('d' | 'u')), true) => {
                let projection = self.projection();
                let half_page = (self.page / 2).max(1);
                let current = previous_focus
                    .unwrap_or_else(|| projection.content_position(self.display_cursor()));
                let forward = direction == 'd';
                let target = if forward {
                    (current + half_page).min(projection.len - 1)
                } else {
                    current.saturating_sub(half_page)
                };
                match projection.row_at(target) {
                    DisplayRow::Card(index) if self.visual.is_none() => {
                        self.move_display(projection.cards[index].after);
                        self.card_focus = Some(target);
                    }
                    _ => self.move_display(projection.content_near(target, forward)),
                }
                self.vertical = if forward {
                    self.vertical + half_page
                } else {
                    self.vertical.saturating_sub(half_page)
                };
            }
            (KeyCode::Up | KeyCode::Char('k'), false) => {
                self.move_display(self.display_cursor().saturating_sub(1));
            }
            (KeyCode::Down | KeyCode::Char('j'), false) => {
                self.move_display(self.display_cursor() + 1);
            }
            (KeyCode::Left | KeyCode::Char('h'), false) => {
                self.horizontal = self.horizontal.saturating_sub(1);
            }
            (KeyCode::Right | KeyCode::Char('l'), false) => {
                self.horizontal = self.horizontal.saturating_add(1);
            }
            (KeyCode::Home | KeyCode::Char('g'), false) => {
                self.move_display(0);
                self.horizontal = 0;
            }
            (KeyCode::End | KeyCode::Char('G'), false) => self.move_display(last),
            (KeyCode::Char('x' | 'd'), false) if key.kind == KeyEventKind::Press => {
                self.visual = None;
                if let Some(index) = self.current_selection() {
                    self.selections.remove(index);
                }
            }
            (KeyCode::Char('v' | 'V'), false) if key.kind == KeyEventKind::Press => {
                if self.visual.is_some() {
                    self.lock_visual();
                } else {
                    self.visual = Some(self.source_rows(self.display_cursor()));
                }
            }
            (KeyCode::Char('m'), false) if key.kind == KeyEventKind::Press => {
                if let Some(markdown) = &mut self.markdown {
                    markdown.rendered = !markdown.rendered;
                    if markdown.rendered {
                        markdown.cursor = markdown.first_row(self.cursor);
                    }
                    let projection = self.projection();
                    self.vertical = projection
                        .content_position(self.display_cursor())
                        .saturating_sub(self.page / 3);
                    self.search.reanchor(self.display_cursor());
                    self.rebuild_search();
                }
            }
            (KeyCode::Char('['), false) => self.jump_selection(false),
            (KeyCode::Char(']'), false) => self.jump_selection(true),
            _ => {}
        }
        self.keep_cursor_visible(&self.projection());
    }

    pub(super) fn mouse(
        &mut self,
        action: mouse::Action,
        at: Position,
        path: &Path,
        base: Option<&Path>,
    ) -> bool {
        if action == mouse::Action::Release {
            let Some((drag, _)) = self.drag.take() else {
                return false;
            };
            if drag.gesture == mouse::Gesture::VerticalSelect {
                self.lock_visual();
            }
            return true;
        }
        if self.mouse_area.is_empty() || self.editing_comment() {
            return false;
        }
        let dragging = action == mouse::Action::Drag && self.drag.is_some();
        if !dragging && !self.mouse_area.contains(at) {
            return false;
        }
        let source = self.rendered().is_none();
        if let mouse::Action::ScrollHorizontal(delta) = action {
            if source {
                self.horizontal = self.horizontal.saturating_add_signed(delta);
            }
            return source;
        }
        if dragging {
            let (drag, anchor) = self.drag.as_mut().unwrap();
            match drag.update(at, source) {
                mouse::Gesture::HorizontalPan => {
                    self.horizontal = drag.horizontal_at(at);
                    return true;
                }
                mouse::Gesture::VerticalSelect => {
                    self.visual = Some(anchor.clone());
                    self.manual_scroll = false;
                }
                mouse::Gesture::Pending => return true,
            }
        }
        let projection = self.projection();
        let y = at.y.clamp(self.mouse_area.y, self.mouse_area.bottom() - 1);
        let position = self.vertical + usize::from(y - self.mouse_area.y);
        match action {
            mouse::Action::Click => {
                self.drag = None;
                self.manual_scroll = false;
                self.card_focus = None;
                if position < projection.len {
                    match projection.row_at(position) {
                        DisplayRow::Content(row) => {
                            self.move_display(row);
                            self.drag = Some((
                                mouse::Drag::new(at, self.horizontal),
                                self.source_rows(row),
                            ));
                        }
                        DisplayRow::Card(index) if at.x >= self.card_x => {
                            if let CardContent::Comment { selection, .. } =
                                projection.cards[index].content
                            {
                                self.edit_comment(selection, path, base);
                            }
                        }
                        DisplayRow::Card(_) => {}
                    }
                }
            }
            mouse::Action::Drag if dragging => {
                let position = position.min(projection.len - 1);
                self.move_display(projection.content_near(position, false));
            }
            mouse::Action::Scroll(delta) => {
                self.manual_scroll = true;
                self.card_focus = None;
                let page = self.page.max(1);
                self.vertical = self
                    .vertical
                    .saturating_add_signed(delta)
                    .min(projection.len.saturating_sub(page));
                let end = (self.vertical + page).min(projection.len) - 1;
                let cursor = projection.content_position(self.display_cursor());
                if cursor < self.vertical || cursor > end {
                    let position = cursor.clamp(self.vertical, end);
                    self.move_display(projection.content_near(position, cursor < self.vertical));
                    if matches!(projection.row_at(position), DisplayRow::Card(_)) {
                        self.card_focus = Some(position);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn cache_through(&mut self, end: usize) {
        let Some(cache) = self.syntax.as_mut() else {
            return;
        };
        for index in cache.lines.len()..end {
            let line = raw_line(&self.text, &self.starts, index);
            let spans = highlight_line(&mut cache.parser, line);
            cache.lines.push(spans);
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.mouse_area = area;
        if area.is_empty() {
            return;
        }
        self.page = area.height.into();
        let digits = self.starts.len().to_string().len();
        let number_width = if self.rendered().is_some() {
            u16::from(area.width > 2)
        } else {
            (digits as u16 + 2).min(area.width / 2)
        };
        let [numbers, code] =
            Layout::horizontal([Constraint::Length(number_width), Constraint::Min(0)]).areas(area);
        self.card_x = code.x;
        if self.card_width != code.width {
            self.card_focus = None;
            self.card_width = code.width;
        }
        if let Some(markdown) = self.markdown.as_mut().filter(|markdown| markdown.rendered)
            && markdown.layout(usize::from(code.width), self.starts.len(), self.cursor)
        {
            self.card_focus = None;
            self.search.reanchor(self.display_cursor());
            self.rebuild_search();
        }
        let target_start = self
            .location
            .row
            .map(|row| row.saturating_sub(1).min(self.starts.len() - 1));
        if self.initial {
            self.initial = false;
            if let Some(row) = target_start {
                let context = if self.location.end_row.is_some() {
                    3
                } else {
                    self.page / 2
                };
                self.vertical = self.display_cursor().saturating_sub(context);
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
        let projection = self.projection();
        if self.manual_scroll {
            self.vertical = self.vertical.min(projection.len.saturating_sub(self.page));
        } else {
            self.keep_cursor_visible(&projection);
        }
        let end = (self.vertical + self.page).min(projection.len);
        if self.rendered().is_none() {
            self.cache_through(projection.content_near(end - 1, false) + 1);
        }
        let visual = self.visual_rows();
        let mut position = self.vertical;
        while position < end {
            let y = area.y + (position - self.vertical) as u16;
            match projection.row_at(position) {
                DisplayRow::Content(index) => {
                    let source = self.source_rows(index);
                    let selected = self.selection_in(&source).is_some()
                        || visual.as_ref().is_some_and(|rows| {
                            rows.start() <= source.end() && rows.end() >= source.start()
                        });
                    let row = Rect::new(area.x, y, area.width, 1);
                    if let Some(markdown) = self.rendered() {
                        let mut line = markdown.lines[index].line.clone();
                        let highlight = if index == markdown.cursor {
                            Some(theme::LINE_CURSOR)
                        } else if selected {
                            Some(theme::LINE_SELECTION)
                        } else {
                            None
                        };
                        if let Some(color) = highlight {
                            line.style = line.style.bg(color);
                            for span in &mut line.spans {
                                span.style = span.style.bg(color);
                            }
                        }
                        frame.buffer_mut().set_style(row, line.style);
                        self.search.highlight(index, &mut line);
                        frame.render_widget(line, Rect::new(code.x, y, code.width, 1));
                    } else {
                        let column = self
                            .location
                            .col
                            .filter(|_| selected && Some(index) == target_start);
                        self.draw_code_row(
                            frame,
                            row,
                            (numbers.width, digits),
                            index,
                            selected,
                            column,
                        );
                    }
                    position += 1;
                }
                DisplayRow::Card(index) => {
                    let card = &projection.cards[index];
                    let card_end = end.min(card.top + card.height);
                    let rect = Rect::new(code.x, y, code.width, (card_end - position) as u16);
                    match &card.content {
                        CardContent::Comment { label, lines, .. } => {
                            draw_saved_comment(frame, rect, card, position, label, lines);
                        }
                        CardContent::Editor => {
                            if let Some(editor) = &self.editor {
                                editor.draft.draw(frame, rect);
                            }
                        }
                    }
                    position = card_end;
                }
            }
        }
    }

    fn draw_code_row(
        &self,
        frame: &mut Frame,
        row: Rect,
        gutter: (u16, usize),
        index: usize,
        selected: bool,
        column: Option<usize>,
    ) {
        let (number_width, digits) = gutter;
        let cursor = index == self.cursor;
        let row_style = if cursor {
            Style::new().bg(theme::LINE_CURSOR)
        } else if selected {
            Style::new().bg(theme::LINE_SELECTION)
        } else {
            Style::new()
        };
        frame.buffer_mut().set_style(row, row_style);
        let label_style = if cursor {
            theme::CURSOR_NUMBER
        } else if selected {
            row_style.fg(theme::AMBER)
        } else {
            row_style.fg(theme::MUTED)
        };
        let label = Line::styled(format!("{:>digits$}", index + 1), label_style);
        frame.render_widget(
            label,
            Rect {
                width: number_width.min(digits as u16),
                ..row
            },
        );
        let code = Rect::new(row.x + number_width, row.y, row.width - number_width, 1);
        let text = self.raw_line(index).trim_end_matches(['\n', '\r']);
        let styles = self
            .syntax
            .as_ref()
            .map(|cache| cache.lines[index].as_slice())
            .unwrap_or_default();
        let target = column.map(|col| {
            let (start, token) = text
                .grapheme_indices(true)
                .nth(col.saturating_sub(1))
                .unwrap_or((text.len(), ""));
            start..start + token.len()
        });
        let mut line = render_line(text, styles, target, row_style);
        self.search.highlight(index, &mut line);
        frame.render_widget(Paragraph::new(line).scroll((0, self.horizontal)), code);
    }
}

fn draw_saved_comment(
    frame: &mut Frame,
    area: Rect,
    card: &Card,
    position: usize,
    label: &str,
    lines: &[String],
) {
    if area.is_empty() {
        return;
    }
    let top = position == card.top;
    let bottom = position + usize::from(area.height) == card.top + card.height;
    let mut borders = Borders::LEFT | Borders::RIGHT;
    borders.set(Borders::TOP, top);
    borders.set(Borders::BOTTOM, bottom);
    let mut block = Block::new()
        .borders(borders)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::BLUE))
        .padding(Padding::horizontal(1));
    if top {
        block = block.title(Line::styled(label, Style::new().fg(theme::BLUE).bold()));
    }
    let inner = block.inner(area);
    let first_line = position.saturating_sub(card.top + 1);
    let lines: Vec<_> = lines
        .iter()
        .skip(first_line)
        .take(usize::from(inner.height))
        .map(|text| Line::raw(text.as_str()))
        .collect();
    theme::paint(frame, area, theme::PANEL);
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn raw_line<'a>(text: &'a str, starts: &[usize], index: usize) -> &'a str {
    &text[starts[index]..starts.get(index + 1).copied().unwrap_or(text.len())]
}

fn highlight_line(parser: &mut HighlightLines<'_>, line: &str) -> Vec<SyntaxSpan> {
    // Keep a single minified or generated line from monopolizing the parser.
    if line.len() > 16 * 1024 {
        return Vec::new();
    }
    parser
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
}

pub(super) fn highlight_fence(language: &str, code: &str) -> Vec<Vec<Span<'static>>> {
    let mut parser = SYNTAXES
        .find_syntax_by_token(language)
        .or_else(|| syntax_for(Path::new(&format!("code.{language}")), code))
        .map(|syntax| HighlightLines::new(syntax, &THEME));
    code.split_inclusive('\n')
        .map(|line| {
            let styles = parser
                .as_mut()
                .map(|parser| highlight_line(parser, line))
                .unwrap_or_default();
            render_line(
                line.trim_end_matches(['\n', '\r']),
                &styles,
                None,
                Style::new(),
            )
            .spans
            .into_iter()
            .map(|span| Span::styled(span.content.into_owned(), span.style))
            .collect()
        })
        .collect()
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
    let target_style = Style::new().fg(theme::AMBER).bold().underlined();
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
    Span::styled(expanded_text(text), style)
}

fn expanded_text(text: &str) -> Cow<'_, str> {
    if text.contains(['\t', '\r']) {
        Cow::Owned(text.replace('\t', "    ").replace('\r', " "))
    } else {
        Cow::Borrowed(text)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn ranges(preview: &TextPreview) -> Vec<(usize, usize)> {
        preview.selections().iter().map(Selection::range).collect()
    }

    #[test]
    fn source_mouse_distinguishes_horizontal_pan_from_line_selection() {
        use crossterm::event::{MouseButton::Left, MouseEventKind::*};

        let path = Path::new("code.rs");
        let mut preview = TextPreview::new(
            path,
            "abcdefghijklmnopqrstuvwxyz\nsecond line\nthird line",
            FileLocation::default(),
        );
        let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();

        let mouse = |preview: &mut TextPreview, kind, column, row| {
            let (action, at) = mouse::Action::from_event(crossterm::event::MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
            .unwrap();
            preview.mouse(action, at, path, None)
        };
        mouse(&mut preview, ScrollRight, 10, 0);
        assert_eq!(preview.horizontal, 4);
        mouse(&mut preview, ScrollLeft, 10, 0);
        mouse(&mut preview, ScrollLeft, 10, 0);
        assert_eq!(preview.horizontal, 0);
        mouse(&mut preview, ScrollRight, 10, 0);

        mouse(&mut preview, Down(Left), 10, 0);
        mouse(&mut preview, Drag(Left), 9, 0);
        assert_eq!(preview.horizontal, 4);
        mouse(&mut preview, Drag(Left), 7, 0);
        assert_eq!(preview.horizontal, 7);
        mouse(&mut preview, Drag(Left), 11, 1);
        assert_eq!(preview.horizontal, 3);
        assert!(preview.visual.is_none() && preview.selections.is_empty());
        mouse(&mut preview, Up(Left), 11, 1);
        assert!(preview.drag.is_none());
        assert!(!mouse(&mut preview, Drag(Left), 5, 0));
        assert_eq!(preview.horizontal, 3);

        mouse(&mut preview, Down(Left), 10, 0);
        mouse(&mut preview, Drag(Left), 8, 2);
        assert_eq!(preview.visual_rows(), Some(0..=2));
        mouse(&mut preview, Drag(Left), 4, 0);
        assert_eq!(preview.visual_rows(), Some(0..=0));
        mouse(&mut preview, Drag(Left), 8, 2);
        mouse(&mut preview, Up(Left), 8, 2);
        assert!(preview.drag.is_none() && preview.visual.is_none());
        assert_eq!(ranges(&preview), [(1, 3)]);
        assert_eq!(preview.horizontal, 3);
    }

    #[test]
    fn markdown_wrapped_rows_select_and_navigate_by_source_range() {
        let mut preview = TextPreview::new(
            Path::new("notes.mdx"),
            "alpha beta gamma delta epsilon\n\n# Heading\n\nTail",
            FileLocation::default(),
        );
        let mut terminal = Terminal::new(TestBackend::new(19, 10)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let press = |preview: &mut TextPreview, ch| {
            preview.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        };
        for ch in ['v', 'j', 'v'] {
            press(&mut preview, ch);
        }
        assert!(preview.display_cursor() > 0);
        assert_eq!(preview.cursor, 0);
        assert_eq!(ranges(&preview), [(1, 1)]);

        for ch in ['G', 'v', 'v', '['] {
            press(&mut preview, ch);
        }
        assert_eq!(preview.cursor, 0);
        assert_eq!(ranges(&preview), [(1, 1), (5, 5)]);
        press(&mut preview, ']');
        assert_eq!(preview.cursor, 4);
        press(&mut preview, 'd');
        assert_eq!(ranges(&preview), [(1, 1)]);
    }

    #[test]
    fn renders_distinct_token_colors_for_native_syntaxes_and_aliases() {
        for (name, source) in [
            (
                "Cargo.toml",
                "[package]\nname = \"herdr-lens\"\ncount = 12 # comment",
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
                "const ready = true; module.exports = { ready, name: 'herdr-lens' }; // comment",
            ),
            (
                "app.mjs",
                "export const ready = true; export const name = 'herdr-lens'; // comment",
            ),
            ("app.cts", "export const ready: boolean = true; // comment"),
            (
                "app.mts",
                "export const name: string = 'herdr-lens'; // comment",
            ),
            (
                "settings.jsonc",
                "{\n  \"name\": \"herdr-lens\", // comment\n  \"ready\": true\n}",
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
        assert_eq!(gutter.fg, theme::BASE);
        assert_eq!(gutter.bg, theme::CYAN);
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
    fn locks_single_rows_removes_selections_and_adjusts_visual_ranges() {
        let mut preview = TextPreview::new(
            Path::new("file.txt"),
            "one\ntwo\nthree\nfour\nfive",
            FileLocation::default(),
        );
        let input = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut terminal = Terminal::new(TestBackend::new(30, 5)).unwrap();
        preview.handle_key(input(KeyCode::Down));
        preview.handle_key(input(KeyCode::Char('v')));
        assert_eq!(preview.visual_rows(), Some(1..=1));
        preview.handle_key(input(KeyCode::Char('v')));
        assert_eq!(ranges(&preview), vec![(2, 2)]);
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(2, 1)].symbol(), " ");
        assert_eq!(buffer[(0, 1)].fg, theme::BASE);
        assert_eq!(buffer[(0, 1)].bg, theme::CYAN);
        assert_eq!(buffer[(29, 1)].bg, theme::LINE_CURSOR);
        preview.handle_key(input(KeyCode::Char('x')));
        assert!(preview.selections.is_empty());

        preview.handle_key(input(KeyCode::Char('v')));
        preview.handle_key(input(KeyCode::Char('G')));
        assert_eq!(preview.visual_rows(), Some(1..=4));
        preview.handle_key(input(KeyCode::Char('k')));
        assert_eq!(preview.visual_rows(), Some(1..=3));
        preview.handle_key(input(KeyCode::Char('g')));
        assert_eq!(preview.visual_rows(), Some(0..=1));
        preview.handle_key(input(KeyCode::Char('V')));
        preview.handle_key(input(KeyCode::Char('G')));
        assert_eq!(ranges(&preview), vec![(1, 2)]);
        preview.escape();
        assert!(ranges(&preview).is_empty());
        preview.escape();
        assert!(ranges(&preview).is_empty());
        preview.handle_key(input(KeyCode::Char('v')));
        preview.handle_key(input(KeyCode::Char('v')));
        assert_eq!(ranges(&preview), vec![(5, 5)]);
    }

    #[test]
    fn keeps_separate_ranges_sorted_merges_overlaps_and_jumps_between_them() {
        let path = Path::new("file.txt");
        let source = "one\ntwo\nthree\nfour\nfive\nsix\nseven";
        let mut preview = TextPreview::new(path, source, FileLocation::default());
        let press = |preview: &mut TextPreview, ch| {
            preview.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        };

        for ch in ['G', 'v', 'k', 'v', 'g', 'v', 'v'] {
            press(&mut preview, ch);
        }
        assert_eq!(ranges(&preview), vec![(1, 1), (6, 7)]);
        press(&mut preview, ']');
        assert_eq!(preview.cursor, 5);
        assert_eq!(ranges(&preview), vec![(1, 1), (6, 7)]);
        press(&mut preview, '[');
        assert_eq!(preview.cursor, 0);
        press(&mut preview, 'j');
        assert_eq!(ranges(&preview), vec![(1, 1), (6, 7)]);
        assert!(!preview.start_comment(path, None));

        for ch in ['v', 'G'] {
            press(&mut preview, ch);
        }
        preview.escape();
        assert!(preview.visual.is_none());
        assert_eq!(preview.selections.len(), 2);
        for ch in ['k', 'v', 'g', 'v'] {
            press(&mut preview, ch);
        }
        assert_eq!(ranges(&preview), vec![(1, 7)]);
        press(&mut preview, 'd');
        assert!(preview.selections.is_empty());
    }

    #[test]
    fn brings_editor_and_anchor_into_view_and_pages_through_saved_comment_at_eof() {
        let path = Path::new("file.txt");
        let source = "prefix\n".repeat(19) + "last";
        let mut preview = TextPreview::new(
            path,
            &source,
            FileLocation {
                row: Some(17),
                end_row: Some(20),
                col: None,
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(34, 6)).unwrap();
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        assert!(preview.start_comment(path, None));
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let anchor = (0..6)
            .find(|&row| buffer[(0, row)].symbol() == "2")
            .unwrap();
        assert_eq!(buffer[(4, anchor + 1)].symbol(), "╭");
        assert_eq!(buffer[(4, anchor + 4)].symbol(), "╰");

        let body = "界".repeat(72) + "tail";
        for ch in body.chars() {
            assert!(!preview.handle_comment(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)));
        }
        assert!(preview.handle_comment(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(preview.selections()[0].comment(), Some(body.as_str()));
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let page = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        for _ in 0..4 {
            preview.handle_key(page('d'));
        }
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        assert_eq!(preview.cursor, 19);
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("tail"));
        preview.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(preview.cursor, 18);
        assert!(preview.card_focus.is_none());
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
        assert!(buffer.content().iter().any(|cell| cell.symbol() == "b"
            && cell.fg == theme::AMBER
            && cell.bg == theme::LINE_CURSOR
            && cell.modifier.contains(Modifier::UNDERLINED)));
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
                let cursor = row == 3;
                assert_eq!(
                    buffer[(0, row)].fg,
                    if cursor { theme::BASE } else { theme::AMBER }
                );
                assert_eq!(
                    buffer[(0, row)].bg,
                    if cursor {
                        theme::CYAN
                    } else {
                        theme::LINE_SELECTION
                    }
                );
                assert_eq!(buffer[(2, row)].symbol(), " ");
                assert_eq!(buffer[(3, row)].symbol(), " ");
                for col in 2..60 {
                    assert_eq!(
                        buffer[(col, row)].bg,
                        if cursor {
                            theme::LINE_CURSOR
                        } else {
                            theme::LINE_SELECTION
                        },
                        "cell {col},{row}"
                    );
                }
            } else {
                assert_eq!(buffer[(0, row)].fg, theme::MUTED);
                assert_eq!(buffer[(59, row)].bg, Color::Reset);
            }
        }

        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        preview.handle_key(down);
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 3)].fg, theme::AMBER);
        assert_eq!(buffer[(59, 3)].bg, theme::LINE_SELECTION);
        assert_eq!(buffer[(0, 4)].fg, theme::BASE);
        assert!(buffer[(0, 4)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(59, 4)].bg, theme::LINE_CURSOR);

        for _ in 0..3 {
            preview.handle_key(down);
        }
        terminal
            .draw(|frame| preview.draw(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 7)].fg, theme::BASE);
        assert_eq!(buffer[(0, 7)].bg, theme::CYAN);
        assert!(buffer[(0, 7)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(59, 7)].bg, theme::LINE_CURSOR);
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
            let background = match row {
                1 => theme::LINE_CURSOR,
                2..=3 => theme::LINE_SELECTION,
                _ => Color::Reset,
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
        assert_eq!(beyond.selections[0].rows, 1..=1);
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

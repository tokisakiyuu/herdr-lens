use std::{io, path::PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};

use unicode_width::UnicodeWidthStr;

use crate::{
    context::SessionContext,
    copy_target,
    git::{self, Change, Content, Diff, Group, LineKind, Stats},
    refs::FileLocation,
};

use super::{
    display_text,
    mouse::{self, ListHit},
    preview::{Picture, Preview},
    theme,
};

enum Detail {
    Patch(Diff),
    Image(Preview),
    Message(String),
}

pub(super) struct GitView {
    root: Option<PathBuf>,
    changes: Vec<Change>,
    list_rows: Vec<usize>,
    list: ListState,
    scan_error: Option<String>,
    detail: Option<Detail>,
    scroll: DiffScroll,
    fullscreen: bool,
    narrow: bool,
    notice: Option<String>,
    list_hit: ListHit,
    detail_area: Rect,
    display_rows: Vec<Option<usize>>,
    display_list: ListState,
}

impl GitView {
    pub fn new(context: &SessionContext) -> Self {
        let mut view = Self {
            root: context.git_root.clone(),
            changes: Vec::new(),
            list_rows: Vec::new(),
            list: ListState::default(),
            scan_error: None,
            detail: None,
            scroll: DiffScroll::default(),
            fullscreen: false,
            narrow: false,
            notice: None,
            list_hit: ListHit::default(),
            detail_area: Rect::default(),
            display_rows: Vec::new(),
            display_list: ListState::default(),
        };
        view.refresh(context);
        view
    }

    pub fn refresh(&mut self, context: &SessionContext) {
        let previous = (self.root == context.git_root)
            .then(|| {
                self.selected()
                    .map(|change| (change.group, change.path.clone()))
            })
            .flatten();
        self.list_hit.follow();
        self.root.clone_from(&context.git_root);
        self.scan_error = None;
        self.notice = None;
        self.changes = match self.root.as_deref().map(git::changes).transpose() {
            Ok(changes) => changes.unwrap_or_default(),
            Err(error) => {
                self.scan_error = Some(error.to_string());
                Vec::new()
            }
        };
        let mut group = None;
        let mut headers = 0;
        self.list_rows = self
            .changes
            .iter()
            .enumerate()
            .map(|(index, change)| {
                if group != Some(change.group) {
                    headers += 1;
                    group = Some(change.group);
                }
                index + headers
            })
            .collect();
        let selected = previous
            .and_then(|(group, path)| {
                self.changes
                    .iter()
                    .position(|change| (change.group, &change.path) == (group, &path))
            })
            .or_else(|| (!self.changes.is_empty()).then_some(0));
        self.list
            .select(selected.map(|index| self.list_rows[index]));
        if selected.is_none() {
            self.fullscreen = false;
        }
        self.load_detail();
    }

    pub fn leave(&mut self) {
        self.fullscreen = false;
        self.scroll.drag = None;
        self.notice = None;
    }

    fn selected_index(&self) -> Option<usize> {
        self.list
            .selected()
            .and_then(|row| self.list_rows.binary_search(&row).ok())
    }

    fn selected(&self) -> Option<&Change> {
        self.selected_index().map(|index| &self.changes[index])
    }

    fn full_path(&self) -> Option<PathBuf> {
        Some(self.root.as_ref()?.join(&self.selected()?.path))
    }

    fn load_detail(&mut self) {
        self.scroll = DiffScroll::default();
        self.detail = self
            .root
            .as_deref()
            .zip(self.selected())
            .map(|(root, change)| match git::content(root, change) {
                Ok(Content::Patch(diff)) => Detail::Patch(diff),
                Ok(Content::Image) => {
                    match Preview::open(&root.join(&change.path), FileLocation::default()) {
                        Ok(preview) => Detail::Image(preview),
                        Err(error) => Detail::Message(error.to_string()),
                    }
                }
                Ok(Content::Message(message)) => Detail::Message(message.into()),
                Err(error) => Detail::Message(error.to_string()),
            });
    }

    pub fn mouse(&mut self, action: mouse::Action, at: Position) {
        if action == mouse::Action::Release {
            self.scroll.drag = None;
            return;
        }
        if action == mouse::Action::Drag
            && let Some(drag) = &mut self.scroll.drag
        {
            if drag.update(at, true) == mouse::Gesture::HorizontalPan {
                self.scroll.left = drag.horizontal_at(at);
            }
            return;
        }
        if action == mouse::Action::Click {
            self.scroll.drag = None;
        }
        if let Some(row) = self.list_hit.row(at) {
            match action {
                mouse::Action::Click => {
                    if let Some(Some(row)) = self.display_rows.get(row).copied() {
                        if self.list.selected() != Some(row) {
                            self.notice = None;
                            self.list.select(Some(row));
                            self.load_detail();
                        }
                        if self.narrow && self.detail.is_some() {
                            self.fullscreen = true;
                        }
                    }
                }
                mouse::Action::Scroll(delta) => {
                    self.list_hit.scroll(delta, self.display_rows.len())
                }
                _ => {}
            }
        } else if self.detail_area.contains(at) {
            match action {
                mouse::Action::Click if self.detail.is_some() => {
                    self.fullscreen = true;
                    if matches!(&self.detail, Some(Detail::Patch(_))) {
                        self.scroll.drag = Some(mouse::Drag::new(at, self.scroll.left));
                    }
                }
                mouse::Action::ScrollHorizontal(delta)
                    if matches!(&self.detail, Some(Detail::Patch(_))) =>
                {
                    self.scroll.left = self.scroll.left.saturating_add_signed(delta);
                }
                mouse::Action::Scroll(delta) => {
                    if let Some(Detail::Patch(diff)) = &self.detail {
                        let max = diff.lines.len().saturating_sub(self.scroll.page.max(1));
                        self.scroll.top = self.scroll.top.saturating_add_signed(delta).min(max);
                    }
                }
                _ => {}
            }
        }
    }

    fn step(&mut self, forward: bool) {
        self.list_hit.follow();
        if let Some(index) = self.selected_index() {
            let next = if forward {
                (index + 1).min(self.changes.len() - 1)
            } else {
                index.saturating_sub(1)
            };
            if next != index {
                self.list.select(Some(self.list_rows[next]));
                self.load_detail();
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        self.notice = None;
        match key.code {
            KeyCode::Esc if self.fullscreen => self.leave(),
            KeyCode::Esc => return false,
            KeyCode::Char('r') if key.kind == KeyEventKind::Press => return false,
            KeyCode::Enter | KeyCode::Char('z')
                if key.kind == KeyEventKind::Press && self.detail.is_some() =>
            {
                self.fullscreen = !self.fullscreen;
                self.scroll.drag = None;
            }
            KeyCode::Char('y') if key.kind == KeyEventKind::Press => {
                if let Some(path) = self.full_path() {
                    self.notice = Some(
                        match copy_target(path.as_os_str().as_encoded_bytes(), io::stdout().lock())
                        {
                            Ok(()) => "Sent file path to terminal clipboard.".into(),
                            Err(error) => format!("Copy failed: {error}"),
                        },
                    );
                }
            }
            KeyCode::Up | KeyCode::Char('k') if !self.fullscreen => self.step(false),
            KeyCode::Down | KeyCode::Char('j') if !self.fullscreen => self.step(true),
            _ => {
                if let Some(Detail::Patch(diff)) = &self.detail {
                    match key.code {
                        KeyCode::Char('[') => self.scroll.jump(diff, false),
                        KeyCode::Char(']') => self.scroll.jump(diff, true),
                        _ if self.fullscreen => self.scroll.handle_key(key, diff.lines.len()),
                        _ => {}
                    }
                }
            }
        }
        true
    }

    pub fn file_to_open(&self) -> Option<(PathBuf, FileLocation)> {
        let path = self.full_path()?;
        let row = match &self.detail {
            Some(Detail::Patch(diff)) => self.scroll.target_row(diff),
            _ => None,
        };
        Some((
            path,
            FileLocation {
                row,
                ..FileLocation::default()
            },
        ))
    }

    pub fn picture(&self) -> Option<&Picture> {
        match &self.detail {
            Some(Detail::Image(preview)) => preview.picture(),
            _ => None,
        }
    }

    pub fn status_line(&self, width: usize) -> String {
        self.selected().map_or_else(String::new, |change| {
            let path = display_text(&change.path.to_string_lossy());
            let suffix = format!(" · {} changes", self.changes.len());
            let width = width.saturating_sub(1);
            let budget = width.saturating_sub(suffix.width()).max(width.min(12));
            format!(" {}{suffix}", theme::elide_left(&path, budget))
        })
    }

    pub fn status(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) -> Option<Rect> {
        self.narrow = area.width < theme::NARROW_WIDTH;
        self.list_hit.area = Rect::default();
        self.detail_area = Rect::default();
        if self.changes.is_empty() {
            let message = if let Some(error) = &self.scan_error {
                display_text(error)
            } else if self.root.is_none() {
                "Not a Git repository".into()
            } else {
                "Working tree clean".into()
            };
            let body = theme::section(frame, area, "Git", theme::BASE);
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), body);
            return None;
        }
        let detail = if self.fullscreen {
            area
        } else if self.narrow {
            self.draw_list(frame, area);
            return None;
        } else {
            let [list, detail] =
                Layout::horizontal([Constraint::Percentage(40), Constraint::Min(24)]).areas(area);
            self.draw_list(frame, list);
            detail
        };
        self.detail_area = detail;
        self.draw_detail(frame, detail)
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let panel = area;
        let area = theme::section(frame, panel, "Changes", theme::PANEL);
        let mut items = Vec::with_capacity(self.changes.len() + 3);
        let mut group = None;
        self.display_rows.clear();
        let mut selected_row = None;
        for (change, &row) in self.changes.iter().zip(&self.list_rows) {
            if group != Some(change.group) {
                let title = match change.group {
                    Group::Staged => "Staged",
                    Group::Unstaged => "Unstaged",
                    Group::Untracked => "Untracked",
                };
                items.push(ListItem::new(Line::styled(
                    title,
                    Style::new().fg(theme::CYAN).bold(),
                )));
                self.display_rows.push(None);
                group = Some(change.group);
            }
            let stats = match change.stats {
                Stats::Lines { added, removed } => vec![
                    Span::styled(format!(" +{added}"), Style::new().fg(theme::GREEN)),
                    Span::styled(format!("/-{removed} "), Style::new().fg(theme::RED)),
                ],
                Stats::Binary => vec![Span::styled(" bin ", Style::new().fg(theme::MUTED))],
                Stats::Unknown => vec![Span::raw(" ")],
            };
            let badge = match change.group {
                Group::Staged => theme::GREEN,
                Group::Unstaged => theme::AMBER,
                Group::Untracked => theme::CYAN,
            };
            let mut spans = vec![Span::styled(
                change.badge.to_string(),
                Style::new().fg(badge).bold(),
            )];
            spans.extend(stats);
            let mut name = display_text(&change.path.to_string_lossy());
            if let Some(original) = &change.original {
                name.push_str(" ← ");
                name.push_str(&display_text(&original.to_string_lossy()));
            }
            let selected = self.list.selected() == Some(row);
            if selected {
                selected_row = Some(items.len());
            }
            let wrapped = if self.narrow {
                let prefix = spans.iter().map(Span::width).sum::<usize>();
                let width = usize::from(area.width).saturating_sub(prefix + 2).max(1);
                theme::wrap_text(&name, width, usize::MAX)
            } else {
                vec![name]
            };
            let mut lines = wrapped.into_iter();
            spans.push(Span::raw(lines.next().unwrap_or_default()));
            items.push(ListItem::new(Line::from(spans)));
            self.display_rows.push(Some(row));
            for line in lines {
                let style = if selected {
                    theme::SELECTION
                } else {
                    Style::new()
                };
                items.push(ListItem::new(Line::styled(line, style)));
                self.display_rows.push(Some(row));
            }
        }
        let count = items.len();
        *self.display_list.selected_mut() = selected_row;
        self.list_hit.draw(
            frame,
            List::new(items)
                .highlight_symbol("▎ ")
                .highlight_style(theme::SELECTION),
            area,
            count,
            &mut self.display_list,
        );
        if self.narrow {
            self.list_hit.area.x = panel.x;
            self.list_hit.area.width = panel.width;
        }
    }

    fn draw_detail(&mut self, frame: &mut Frame, area: Rect) -> Option<Rect> {
        if area.is_empty() {
            return None;
        }
        let title = self
            .selected()
            .map(|change| display_text(&change.path.to_string_lossy()))
            .unwrap_or_else(|| "Diff".into());
        match &mut self.detail {
            Some(Detail::Image(preview)) => preview.draw(frame, area, self.fullscreen),
            Some(Detail::Patch(diff)) => {
                let body = theme::section(frame, area, &title, theme::BASE);
                self.scroll.draw(frame, body, diff);
                None
            }
            Some(Detail::Message(message)) => {
                let body = theme::section(frame, area, &title, theme::BASE);
                frame.render_widget(
                    Paragraph::new(display_text(message)).wrap(Wrap { trim: true }),
                    body,
                );
                None
            }
            None => None,
        }
    }
}

#[derive(Default)]
struct DiffScroll {
    top: usize,
    left: u16,
    page: usize,
    drag: Option<mouse::Drag>,
}

impl DiffScroll {
    fn handle_key(&mut self, key: KeyEvent, count: usize) {
        let last = count.saturating_sub(1);
        let half = (self.page / 2).max(1);
        match (key.code, key.modifiers.contains(KeyModifiers::CONTROL)) {
            (KeyCode::Char('d'), true) => self.top = (self.top + half).min(last),
            (KeyCode::Char('u'), true) => self.top = self.top.saturating_sub(half),
            (KeyCode::Up | KeyCode::Char('k'), false) => self.top = self.top.saturating_sub(1),
            (KeyCode::Down | KeyCode::Char('j'), false) => self.top = (self.top + 1).min(last),
            (KeyCode::Left | KeyCode::Char('h'), false) => self.left = self.left.saturating_sub(1),
            (KeyCode::Right | KeyCode::Char('l'), false) => self.left = self.left.saturating_add(1),
            (KeyCode::Home | KeyCode::Char('g'), false) => {
                self.top = 0;
                self.left = 0;
            }
            (KeyCode::End | KeyCode::Char('G'), false) => {
                self.top = count.saturating_sub(self.page.max(1))
            }
            _ => {}
        }
    }

    fn jump(&mut self, diff: &Diff, forward: bool) {
        let index = if forward {
            Some(
                diff.hunks
                    .partition_point(|hunk| hunk.lines.start <= self.top),
            )
        } else {
            diff.hunks
                .partition_point(|hunk| hunk.lines.start < self.top)
                .checked_sub(1)
        };
        if let Some(hunk) = index.and_then(|index| diff.hunks.get(index)) {
            self.top = hunk.lines.start;
            self.left = 0;
        }
    }

    fn target_row(&self, diff: &Diff) -> Option<usize> {
        let index = diff
            .hunks
            .partition_point(|hunk| hunk.lines.end <= self.top);
        let hunk = diff.hunks.get(index)?;
        (hunk.lines.start < self.top + self.page.max(1)).then_some(hunk.new_start.max(1))
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect, diff: &Diff) {
        if area.is_empty() {
            return;
        }
        self.page = area.height.into();
        let gutter_width = 14.min(area.width / 2);
        let digits = usize::from(gutter_width.saturating_sub(2) / 2);
        let [gutter, code] =
            Layout::horizontal([Constraint::Length(gutter_width), Constraint::Min(0)]).areas(area);
        let mut numbers = Vec::new();
        let mut lines = Vec::new();
        for line in diff.lines.iter().skip(self.top).take(self.page) {
            let color = match line.kind {
                LineKind::Added => theme::GREEN,
                LineKind::Removed => theme::RED,
                LineKind::Hunk => theme::CYAN,
                LineKind::Metadata => theme::MUTED,
                LineKind::Context => theme::TEXT,
            };
            let number = |value: Option<usize>| value.map(|n| n.to_string()).unwrap_or_default();
            numbers.push(Line::styled(
                format!(
                    "{:>digits$} {:>digits$} ",
                    number(line.old),
                    number(line.new)
                ),
                Style::new().fg(theme::MUTED),
            ));
            let text = display_text(&line.text.trim_end_matches('\r').replace('\t', "    "));
            lines.push(Line::styled(text, Style::new().fg(color)));
        }
        frame.render_widget(Paragraph::new(numbers), gutter);
        frame.render_widget(Paragraph::new(lines).scroll((0, self.left)), code);
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, process::Command};

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn git(root: &Path, args: &[&str]) {
        let result = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Rimuru",
                "-c",
                "user.email=rimuru@example.org",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn screen(terminal: &Terminal<TestBackend>, text: &str) -> bool {
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .any(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .contains(text)
            })
    }

    #[test]
    fn diff_mouse_scrolls_horizontally_and_releases_pan_outside_the_panel() {
        use crossterm::event::{MouseButton::Left, MouseEventKind::*};

        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        fs::write(
            directory.path().join("code.rs"),
            "abcdefghijklmnopqrstuvwxyz\n",
        )
        .unwrap();
        let mut view = GitView::new(&SessionContext {
            git_root: Some(directory.path().into()),
            ..SessionContext::default()
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal
            .draw(|frame| {
                view.draw(frame, frame.area());
            })
            .unwrap();

        let mouse = |view: &mut GitView, kind, column, row| {
            let (action, at) = mouse::Action::from_event(crossterm::event::MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
            .unwrap();
            view.mouse(action, at);
        };
        mouse(&mut view, ScrollRight, 75, 4);
        assert_eq!(view.scroll.left, 4);
        mouse(&mut view, ScrollLeft, 75, 4);
        assert_eq!(view.scroll.left, 0);
        mouse(&mut view, ScrollRight, 75, 4);
        mouse(&mut view, Down(Left), 75, 4);
        mouse(&mut view, Drag(Left), 72, 4);
        assert_eq!(view.scroll.left, 7);
        mouse(&mut view, Drag(Left), 77, 5);
        assert_eq!(view.scroll.left, 2);
        mouse(&mut view, Up(Left), 4, 11);
        assert!(view.scroll.drag.is_none());
        mouse(&mut view, Drag(Left), 68, 4);
        assert_eq!(view.scroll.left, 2);

        mouse(&mut view, Down(Left), 75, 4);
        mouse(&mut view, Drag(Left), 75, 5);
        mouse(&mut view, Drag(Left), 68, 4);
        assert_eq!(view.scroll.left, 2);
    }

    #[test]
    fn renders_non_repo_and_clean_repo_messages() {
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        let mut view = GitView::new(&SessionContext::default());
        terminal
            .draw(|frame| {
                view.draw(frame, frame.area());
            })
            .unwrap();
        assert!(screen(&terminal, "Not a Git repository"));

        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        let context = SessionContext {
            git_root: Some(directory.path().into()),
            ..SessionContext::default()
        };
        view.refresh(&context);
        terminal
            .draw(|frame| {
                view.draw(frame, frame.area());
            })
            .unwrap();
        assert!(screen(&terminal, "Working tree clean"));
    }

    #[test]
    fn navigates_groups_and_hunks_and_opens_file_at_hunk_line() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let file = root.join("two hunks.rs");
        let original = (1..=40)
            .map(|n| format!("// line {n}\n"))
            .collect::<String>();
        fs::write(&file, &original).unwrap();
        git(root, &["init", "-q"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "initial"]);
        fs::write(
            &file,
            original
                .replace("// line 2\n", "fn first() {}\n")
                .replace("// line 36\n", "fn second() {}\n"),
        )
        .unwrap();
        fs::write(root.join("staged"), "stage\n").unwrap();
        git(root, &["add", "staged"]);
        fs::write(root.join("untracked"), "new\n").unwrap();
        let context = SessionContext {
            git_root: Some(root.into()),
            ..SessionContext::default()
        };
        let mut view = GitView::new(&context);
        let mut terminal = Terminal::new(TestBackend::new(110, 12)).unwrap();
        terminal
            .draw(|frame| {
                view.draw(frame, frame.area());
            })
            .unwrap();
        for text in ["Staged", "Unstaged", "Untracked", "+1/-0", "staged"] {
            assert!(screen(&terminal, text), "{text}");
        }
        view.handle_key(key(KeyCode::Char('j')));
        assert_eq!(view.selected().unwrap().group, Group::Unstaged);
        terminal
            .draw(|frame| {
                view.draw(frame, frame.area());
            })
            .unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|cell| cell.symbol() == "+" && cell.fg == theme::GREEN)
        );
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|cell| cell.symbol() == "-" && cell.fg == theme::RED)
        );
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|cell| cell.symbol() == "@" && cell.fg == theme::CYAN)
        );
        assert!(screen(&terminal, "2 +fn first() {}"));

        view.handle_key(key(KeyCode::Enter));
        view.handle_key(key(KeyCode::Char(']')));
        let first = view.scroll.top;
        view.handle_key(key(KeyCode::Char(']')));
        let second = view.scroll.top;
        assert!(second > first);
        view.handle_key(key(KeyCode::Char('[')));
        assert_eq!(view.scroll.top, first);
        view.handle_key(key(KeyCode::Char(']')));
        let (path, location) = view.file_to_open().unwrap();
        assert_eq!(path, file);
        assert_eq!(location.row, Some(33));
        view.handle_key(key(KeyCode::Esc));
        assert!(!view.fullscreen);
        view.handle_key(key(KeyCode::Down));
        assert_eq!(view.selected().unwrap().group, Group::Untracked);
        fs::write(root.join("untracked"), "new\nsecond\n").unwrap();
        view.refresh(&context);
        assert_eq!(
            view.selected().unwrap().stats,
            Stats::Lines {
                added: 2,
                removed: 0
            }
        );
    }
}

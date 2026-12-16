use std::{
    io,
    path::{Path, PathBuf},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ignore::WalkBuilder;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::Line,
    widgets::{List, ListState, Paragraph},
};

use crate::{context::SessionContext, copy_target, refs::FileLocation};

use super::{
    display_text,
    preview::{Picture, Preview, SCROLL_KEYS},
    theme,
};

struct FileEntry {
    relative: PathBuf,
    display: String,
    searchable: String,
}

impl FileEntry {
    fn new(relative: PathBuf) -> Self {
        let display = display_text(&relative.to_string_lossy());
        let searchable = relative.to_string_lossy().to_lowercase();
        Self {
            relative,
            display,
            searchable,
        }
    }
}

fn collect_files(root: &Path, show_all: bool) -> (Vec<FileEntry>, usize) {
    let mut entries = Vec::new();
    let mut errors = 0;
    for item in WalkBuilder::new(root)
        .require_git(false)
        .standard_filters(!show_all)
        .build()
    {
        let entry = match item {
            Ok(entry) => entry,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        if entry.error().is_some() {
            errors += 1;
        }
        let path = entry.path();
        if entry
            .file_type()
            .is_some_and(|kind| kind.is_file() || (kind.is_symlink() && path.is_file()))
            && let Ok(relative) = path.strip_prefix(root)
        {
            entries.push(FileEntry::new(relative.to_owned()));
        }
    }
    entries.sort_unstable_by(|a, b| a.relative.cmp(&b.relative));
    (entries, errors)
}

fn matching(entries: &[FileEntry], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let terms: Vec<_> = query.split_whitespace().collect();
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| terms.iter().all(|term| entry.searchable.contains(term)))
        .map(|(index, _)| index)
        .collect()
}

pub(super) struct Files {
    root: Option<PathBuf>,
    entries: Vec<FileEntry>,
    visible: Vec<usize>,
    list: ListState,
    query: String,
    search_before_edit: Option<String>,
    show_all: bool,
    scan_errors: usize,
    fullscreen: bool,
    preview_path: Option<PathBuf>,
    preview_location: FileLocation,
    preview: Option<Preview>,
    preview_error: Option<String>,
    notice: Option<String>,
}

impl Files {
    pub fn new(context: &SessionContext) -> Self {
        Self {
            root: project_root(context),
            entries: Vec::new(),
            visible: Vec::new(),
            list: ListState::default(),
            query: String::new(),
            search_before_edit: None,
            show_all: false,
            scan_errors: 0,
            fullscreen: false,
            preview_path: None,
            preview_location: FileLocation::default(),
            preview: None,
            preview_error: None,
            notice: None,
        }
    }

    pub fn set_context(&mut self, context: &SessionContext) {
        let root = project_root(context);
        if self.root != root {
            self.root = root;
            self.refresh();
        }
    }

    pub fn refresh(&mut self) {
        let previous = self.selected_relative().map(Path::to_owned);
        self.scan();
        self.select_filtered(previous.as_deref());
        let path = if self.fullscreen {
            self.preview_path.clone()
        } else {
            self.selected_path()
        };
        let location = if self.fullscreen {
            self.preview_location
        } else {
            FileLocation::default()
        };
        self.load_preview(path, location);
    }

    fn scan(&mut self) {
        (self.entries, self.scan_errors) = self
            .root
            .as_deref()
            .map(|root| collect_files(root, self.show_all))
            .unwrap_or_default();
    }

    pub fn open_file(&mut self, mut path: PathBuf, location: FileLocation) {
        self.search_before_edit = None;
        self.notice = None;
        if let Some(relative) = self.relative_path(&path).filter(|_| path.is_file()) {
            let listed = |files: &Self| {
                files
                    .entries
                    .binary_search_by(|entry| entry.relative.cmp(&relative))
                    .is_ok()
            };
            if !listed(self) {
                self.scan();
                if !listed(self) && !self.show_all {
                    self.show_all = true;
                    self.scan();
                }
            }
            self.select_filtered(Some(&relative));
            if self.selected_relative() != Some(&relative) && listed(self) {
                self.query.clear();
                self.select_filtered(Some(&relative));
            }
            if self.selected_relative() == Some(&relative) {
                path = self.selected_path().unwrap();
            }
        }
        self.fullscreen = true;
        self.load_preview(Some(path), location);
    }

    fn relative_path(&self, path: &Path) -> Option<PathBuf> {
        let root = self.root.as_deref()?;
        if let Ok(relative) = path.strip_prefix(root)
            && !relative
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Some(relative.to_owned());
        }
        path.canonicalize()
            .ok()?
            .strip_prefix(root.canonicalize().ok()?)
            .ok()
            .map(Path::to_owned)
    }

    fn selected_relative(&self) -> Option<&Path> {
        self.list
            .selected()
            .and_then(|position| self.visible.get(position))
            .map(|&index| self.entries[index].relative.as_path())
    }

    fn apply_filter(&mut self) {
        let selected = self.selected_relative().map(Path::to_owned);
        self.select_filtered(selected.as_deref());
        self.update_preview();
    }

    fn select_filtered(&mut self, selected: Option<&Path>) {
        self.visible = matching(&self.entries, &self.query);
        let index = selected.and_then(|selected| {
            self.visible
                .iter()
                .position(|&index| self.entries[index].relative == selected)
        });
        self.list
            .select(index.or_else(|| (!self.visible.is_empty()).then_some(0)));
    }

    fn selected_path(&self) -> Option<PathBuf> {
        self.selected_relative()
            .zip(self.root.as_ref())
            .map(|(rel, root)| root.join(rel))
    }

    fn update_preview(&mut self) {
        let path = self.selected_path();
        if self.preview_path != path {
            self.load_preview(path, FileLocation::default());
        }
    }

    fn load_preview(&mut self, path: Option<PathBuf>, location: FileLocation) {
        self.preview = None;
        self.preview_error = None;
        if let Some(path) = &path {
            if path.is_dir() {
                self.preview_error = Some(format!("Directory: {}", path.display()));
            } else {
                match Preview::open(path, location) {
                    Ok(preview) => self.preview = Some(preview),
                    Err(error) => {
                        self.preview_error = Some(format!("{error} · {}", path.display()))
                    }
                }
            }
        }
        self.preview_path = path;
        self.preview_location = location;
    }

    fn step(&mut self, forward: bool) {
        if let Some(position) = self.list.selected() {
            let next = if forward {
                (position + 1).min(self.visible.len() - 1)
            } else {
                position.saturating_sub(1)
            };
            self.list.select(Some(next));
            self.update_preview();
        }
    }

    pub fn editing_search(&self) -> bool {
        self.search_before_edit.is_some()
    }

    pub fn leave(&mut self) {
        if self.fullscreen {
            self.fullscreen = false;
            self.update_preview();
        }
        self.notice = None;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        self.notice = None;
        if self.editing_search() {
            match key.code {
                KeyCode::Esc => {
                    self.query = self.search_before_edit.take().unwrap();
                    self.apply_filter();
                }
                KeyCode::Enter => self.search_before_edit = None,
                KeyCode::Backspace => {
                    self.query.pop();
                    self.apply_filter();
                }
                KeyCode::Up => self.step(false),
                KeyCode::Down => self.step(true),
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.query.push(ch);
                    self.apply_filter();
                }
                _ => {}
            }
            return true;
        }

        if key.code == KeyCode::Char('y') && key.kind == KeyEventKind::Press {
            if let Some(path) = &self.preview_path {
                self.notice = Some(
                    match copy_target(path.as_os_str().as_encoded_bytes(), io::stdout().lock()) {
                        Ok(()) => "Sent file path to terminal clipboard.".into(),
                        Err(error) => format!("Copy failed: {error}"),
                    },
                );
            }
            return true;
        }
        if key.code == KeyCode::Char('r') && key.kind == KeyEventKind::Press {
            self.refresh();
            return true;
        }

        if self.fullscreen {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q' | 'z') | KeyCode::Enter => self.leave(),
                _ => {
                    if let Some(preview) = &mut self.preview {
                        preview.handle_key(key);
                    }
                }
            }
            return true;
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.step(false),
            KeyCode::Down | KeyCode::Char('j') => self.step(true),
            KeyCode::Char('/') => self.search_before_edit = Some(self.query.clone()),
            KeyCode::Char('.') if key.kind == KeyEventKind::Press => {
                self.show_all = !self.show_all;
                self.refresh();
            }
            KeyCode::Enter | KeyCode::Char('z')
                if key.kind == KeyEventKind::Press && self.preview_path.is_some() =>
            {
                self.fullscreen = true;
            }
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.apply_filter();
            }
            KeyCode::Char('q') | KeyCode::Esc => return false,
            _ => {}
        }
        true
    }

    pub fn status(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn hint(&self) -> String {
        if self.fullscreen {
            format!("{SCROLL_KEYS} · y copy path · q/Esc back")
        } else if self.editing_search() {
            "Enter confirm · Esc cancel · ↑↓ select".into()
        } else {
            "j/k select · / search · . hidden/ignored · Enter/z expand · y copy · r refresh".into()
        }
    }

    pub fn picture(&self) -> Option<&Picture> {
        self.preview.as_ref().and_then(Preview::picture)
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) -> Option<Rect> {
        if self.fullscreen {
            return self.draw_preview(frame, area, true);
        }
        let [list, preview] = if area.width < 34 {
            [area, Rect::default()]
        } else {
            Layout::horizontal([Constraint::Percentage(36), Constraint::Min(18)]).areas(area)
        };
        let count = if self.query.is_empty() {
            self.entries.len().to_string()
        } else {
            format!("{}/{}", self.visible.len(), self.entries.len())
        };
        let visibility = if self.show_all { " · all files" } else { "" };
        let scan = if self.scan_errors > 0 {
            format!(" · {} scan errors", self.scan_errors)
        } else {
            String::new()
        };
        let title = format!("Files ({count}){visibility}{scan}");
        let inner = theme::section(frame, list, &title, theme::PANEL);

        let search_rows = u16::from(self.editing_search() || !self.query.is_empty());
        let [search, items] =
            Layout::vertical([Constraint::Length(search_rows), Constraint::Min(0)]).areas(inner);
        if search_rows > 0 {
            frame.render_widget(Line::raw(format!("/{}", display_text(&self.query))), search);
        }

        if self.visible.is_empty() {
            let message = if self.root.is_none() {
                "No working directory."
            } else if self.query.is_empty() {
                "No files."
            } else {
                "No matching files."
            };
            frame.render_widget(Line::raw(message), items);
        } else {
            // Build only the visible rows. ListState still tracks a global selection.
            let capacity = usize::from(items.height);
            if capacity > 0 {
                let selected = self.list.selected().unwrap_or_default();
                let offset = self
                    .list
                    .offset()
                    .min(selected)
                    .max((selected + 1).saturating_sub(capacity));
                *self.list.offset_mut() = offset;
                let files = self
                    .visible
                    .iter()
                    .skip(offset)
                    .take(capacity)
                    .map(|&index| Line::raw(self.entries[index].display.as_str()))
                    .collect::<Vec<_>>();
                let mut state = ListState::default().with_selected(Some(selected - offset));
                frame.render_stateful_widget(
                    List::new(files)
                        .highlight_symbol("▎ ")
                        .highlight_style(theme::SELECTION),
                    items,
                    &mut state,
                );
            }
        }

        self.draw_preview(frame, preview, false)
    }

    fn draw_preview(&mut self, frame: &mut Frame, area: Rect, focused: bool) -> Option<Rect> {
        if area.is_empty() {
            return None;
        }
        if let Some(preview) = &mut self.preview {
            return preview.draw(frame, area, focused);
        }
        let text = self
            .preview_error
            .as_deref()
            .unwrap_or("Select a file to preview.");
        let body = theme::section(frame, area, "Preview", theme::BASE);
        frame.render_widget(
            Paragraph::new(display_text(text)).wrap(ratatui::widgets::Wrap { trim: true }),
            body,
        );
        None
    }
}

fn project_root(context: &SessionContext) -> Option<PathBuf> {
    context
        .git_root
        .as_deref()
        .or_else(|| context.working_dir())
        .map(Path::to_owned)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn honors_ignore_rules_and_hidden_paths_until_toggled() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join(".gitignore"), "ignored.rs\n").unwrap();
        for path in ["src/lib.rs", "ignored.rs", ".hidden"] {
            fs::write(root.join(path), "").unwrap();
        }
        let (files, errors) = collect_files(root, false);
        assert_eq!(errors, 0);
        assert_eq!(
            files
                .iter()
                .map(|entry| entry.display.as_str())
                .collect::<Vec<_>>(),
            ["src/lib.rs"]
        );
        let (all, _) = collect_files(root, true);
        assert_eq!(
            all.iter()
                .map(|entry| entry.display.as_str())
                .collect::<Vec<_>>(),
            [".gitignore", ".hidden", "ignored.rs", "src/lib.rs"]
        );
    }

    #[test]
    fn searches_case_insensitive_substrings_in_project_relative_paths() {
        let files: Vec<_> = ["README.md", "src/main.rs", "src/Mail.rs", "tests/main.rs"]
            .into_iter()
            .map(|path| FileEntry::new(path.into()))
            .collect();
        assert_eq!(matching(&files, "  MAIN SRC "), [1]);
        assert_eq!(matching(&files, "mAi"), [1, 2, 3]);
        assert!(matching(&files, "docs").is_empty());
        assert_eq!(matching(&files, ""), [0, 1, 2, 3]);
    }

    #[test]
    fn prefers_git_root_and_preserves_confirmed_filter_when_cancelling_an_edit() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("main.rs"), "").unwrap();
        fs::write(root.join("README.md"), "").unwrap();
        let context = SessionContext {
            git_root: Some(root.to_owned()),
            foreground_cwd: Some(root.join("src")),
            ..SessionContext::default()
        };
        let mut files = Files::new(&context);
        files.refresh();
        assert_eq!(files.entries.len(), 2);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for code in [KeyCode::Char('/'), KeyCode::Char('m'), KeyCode::Enter] {
            files.handle_key(key(code));
        }
        files.handle_key(key(KeyCode::Char('/')));
        files.handle_key(key(KeyCode::Char('x')));
        assert!(files.visible.is_empty());
        files.handle_key(key(KeyCode::Esc));
        assert_eq!(files.query, "m");
        assert_eq!(files.visible.len(), 2);
        files.handle_key(key(KeyCode::Esc));
        assert!(files.query.is_empty());
    }
}

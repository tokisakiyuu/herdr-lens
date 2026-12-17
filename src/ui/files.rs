//! Filterable project tree, file previews, and the per-file review queue.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io,
    path::{Path, PathBuf},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ignore::WalkBuilder;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{List, ListState, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::{context::SessionContext, copy_target, refs::FileLocation};

use super::{
    comment, display_text, menu,
    mouse::{self, ListHit},
    preview::{Picture, Preview, Selection},
    review::Item,
    theme,
};

struct Node {
    relative: PathBuf,
    name: String,
    searchable: String,
    directory: bool,
    parent: Option<usize>,
    depth: usize,
    children: Vec<usize>,
}

#[derive(Default)]
struct FileTree {
    nodes: Vec<Node>,
    roots: Vec<usize>,
    by_path: HashMap<PathBuf, usize>,
    file_count: usize,
    errors: usize,
}

impl FileTree {
    fn scan(root: &Path, show_all: bool) -> Self {
        let mut tree = Self::default();
        for item in WalkBuilder::new(root)
            .require_git(false)
            .standard_filters(!show_all)
            .build()
        {
            let entry = match item {
                Ok(entry) => entry,
                Err(_) => {
                    tree.errors += 1;
                    continue;
                }
            };
            if entry.error().is_some() {
                tree.errors += 1;
            }
            if entry.depth() == 0 {
                continue;
            }
            let Some(kind) = entry.file_type() else {
                continue;
            };
            let directory = kind.is_dir();
            let path = entry.path();
            if !(directory || kind.is_file() || (kind.is_symlink() && path.is_file())) {
                continue;
            }
            if let Ok(relative) = path.strip_prefix(root) {
                tree.insert(relative, directory, entry.depth() - 1);
            }
        }
        let nodes = &tree.nodes;
        let sort = |children: &mut Vec<usize>| {
            children.sort_unstable_by(|&a, &b| {
                let a = &nodes[a];
                let b = &nodes[b];
                (!a.directory, a.relative.file_name()).cmp(&(!b.directory, b.relative.file_name()))
            });
        };
        // Keep the scan's parent-before-child order for search ancestor propagation.
        let mut children: Vec<_> = tree.nodes.iter().map(|_| Vec::new()).collect();
        for (index, node) in nodes.iter().enumerate() {
            if let Some(parent) = node.parent {
                children[parent].push(index);
            } else {
                tree.roots.push(index);
            }
        }
        sort(&mut tree.roots);
        children.iter_mut().for_each(sort);
        for (node, children) in tree.nodes.iter_mut().zip(children) {
            node.children = children;
        }
        tree
    }

    fn insert(&mut self, relative: &Path, directory: bool, depth: usize) {
        let parent = relative
            .parent()
            .and_then(|path| self.by_path.get(path).copied());
        let node = Node {
            relative: relative.to_owned(),
            name: display_text(
                &relative
                    .file_name()
                    .unwrap_or(relative.as_os_str())
                    .to_string_lossy(),
            ),
            searchable: relative.to_string_lossy().to_lowercase(),
            directory,
            parent,
            depth,
            children: Vec::new(),
        };
        self.by_path.insert(node.relative.clone(), self.nodes.len());
        self.nodes.push(node);
        self.file_count += usize::from(!directory);
    }

    fn visible(&self, expanded: &HashSet<PathBuf>, query: &str) -> Vec<usize> {
        let query = query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let included = if terms.is_empty() {
            None
        } else {
            let mut included = vec![false; self.nodes.len()];
            for (index, node) in self.nodes.iter().enumerate().rev() {
                if included[index] || terms.iter().all(|term| node.searchable.contains(term)) {
                    included[index] = true;
                    if let Some(parent) = node.parent {
                        included[parent] = true;
                    }
                }
            }
            Some(included)
        };
        let mut visible = Vec::new();
        let mut stack: Vec<_> = self.roots.iter().rev().copied().collect();
        while let Some(index) = stack.pop() {
            if included.as_ref().is_some_and(|included| !included[index]) {
                continue;
            }
            let node = &self.nodes[index];
            visible.push(index);
            if included.is_some() || expanded.contains(&node.relative) {
                stack.extend(node.children.iter().rev().copied());
            }
        }
        visible
    }
}

#[derive(Default)]
struct FileReview {
    selections: Vec<Selection>,
    cited: bool,
    comment: Option<String>,
}

impl FileReview {
    fn has_file_item(&self) -> bool {
        self.cited || self.comment.is_some()
    }
}

pub(super) struct Files {
    root: Option<PathBuf>,
    tree: FileTree,
    expanded: HashSet<PathBuf>,
    initialized: bool,
    visible: Vec<usize>,
    list: ListState,
    query: String,
    search_before_edit: Option<String>,
    show_all: bool,
    fullscreen: bool,
    narrow: bool,
    preview_path: Option<PathBuf>,
    preview_location: FileLocation,
    preview: Option<Preview>,
    preview_error: Option<String>,
    reviews: BTreeMap<PathBuf, FileReview>,
    file_editor: Option<comment::Comment>,
    notice: Option<String>,
    list_hit: ListHit,
    preview_area: Rect,
    file_comment_area: Rect,
}

impl Files {
    pub fn new(context: &SessionContext) -> Self {
        Self {
            root: project_root(context),
            tree: FileTree::default(),
            expanded: HashSet::new(),
            initialized: false,
            visible: Vec::new(),
            list: ListState::default(),
            query: String::new(),
            search_before_edit: None,
            show_all: false,
            fullscreen: false,
            narrow: false,
            preview_path: None,
            preview_location: FileLocation::default(),
            preview: None,
            preview_error: None,
            reviews: BTreeMap::new(),
            file_editor: None,
            notice: None,
            list_hit: ListHit::default(),
            preview_area: Rect::default(),
            file_comment_area: Rect::default(),
        }
    }

    pub fn set_context(&mut self, context: &SessionContext) {
        let root = project_root(context);
        if self.root != root {
            self.root = root;
            self.expanded.clear();
            self.initialized = false;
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
        self.load_preview(path, location, false);
    }

    fn scan(&mut self) {
        self.tree = self
            .root
            .as_deref()
            .map(|root| FileTree::scan(root, self.show_all))
            .unwrap_or_default();
        if !self.initialized {
            self.expanded.extend(
                self.tree
                    .nodes
                    .iter()
                    .filter(|node| {
                        node.directory && (self.tree.file_count <= 150 || node.depth == 0)
                    })
                    .map(|node| node.relative.clone()),
            );
            self.initialized = true;
        }
    }

    pub fn open_file(&mut self, mut path: PathBuf, location: FileLocation) {
        self.search_before_edit = None;
        self.notice = None;
        if let Some(relative) = self.relative_path(&path).filter(|_| path.is_file()) {
            if !self.tree.by_path.contains_key(&relative) {
                self.scan();
                if !self.tree.by_path.contains_key(&relative) && !self.show_all {
                    self.show_all = true;
                    self.scan();
                }
            }
            if let Some(&index) = self.tree.by_path.get(&relative) {
                let mut parent = self.tree.nodes[index].parent;
                while let Some(index) = parent {
                    let node = &self.tree.nodes[index];
                    self.expanded.insert(node.relative.clone());
                    parent = node.parent;
                }
                self.select_filtered(Some(&relative));
                if self.selected_relative() != Some(&relative) {
                    self.query.clear();
                    self.select_filtered(Some(&relative));
                }
                if let Some(selected) = self.selected_path() {
                    path = selected;
                }
            } else {
                self.select_filtered(None);
            }
        }
        self.fullscreen = true;
        self.load_preview(Some(path), location, true);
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

    fn selected_node(&self) -> Option<&Node> {
        let index = *self.visible.get(self.list.selected()?)?;
        self.tree.nodes.get(index)
    }

    fn selected_relative(&self) -> Option<&Path> {
        self.selected_node().map(|node| node.relative.as_path())
    }

    fn apply_filter(&mut self) {
        let selected = self.selected_relative().map(Path::to_owned);
        self.select_filtered(selected.as_deref());
        self.update_preview();
    }

    fn select_filtered(&mut self, selected: Option<&Path>) {
        self.list_hit.follow();
        self.visible = self.tree.visible(&self.expanded, &self.query);
        let index = selected.and_then(|selected| {
            selected.ancestors().find_map(|path| {
                let index = self.tree.by_path.get(path)?;
                self.visible.iter().position(|visible| visible == index)
            })
        });
        self.list
            .select(index.or_else(|| (!self.visible.is_empty()).then_some(0)));
    }

    fn toggle_directory(&mut self, open_child: bool) {
        let Some(node) = self.selected_node().filter(|node| node.directory) else {
            return;
        };
        if self.is_expanded(node)
            && open_child
            && let Some(next) = self
                .list
                .selected()
                .and_then(|index| self.visible.get(index + 1))
            && self.tree.nodes[*next].parent == self.tree.by_path.get(&node.relative).copied()
        {
            self.step(true);
            return;
        }
        if self.query.trim().is_empty() {
            let path = node.relative.clone();
            if !self.expanded.remove(&path) {
                self.expanded.insert(path);
            }
            self.apply_filter();
        }
    }

    fn left(&mut self) {
        let Some(node) = self.selected_node() else {
            return;
        };
        if node.directory && self.query.trim().is_empty() && self.expanded.contains(&node.relative)
        {
            self.toggle_directory(false);
        } else if let Some(parent) = node.parent
            && let Some(index) = self.visible.iter().position(|&index| index == parent)
        {
            self.list_hit.follow();
            self.list.select(Some(index));
            self.update_preview();
        }
    }

    fn is_expanded(&self, node: &Node) -> bool {
        !self.query.trim().is_empty() || self.expanded.contains(&node.relative)
    }

    fn selected_path(&self) -> Option<PathBuf> {
        self.selected_relative()
            .zip(self.root.as_ref())
            .map(|(rel, root)| root.join(rel))
    }

    fn update_preview(&mut self) {
        let path = self.selected_path();
        if self.preview_path != path {
            self.load_preview(path, FileLocation::default(), false);
        }
    }

    fn load_preview(&mut self, path: Option<PathBuf>, location: FileLocation, jump: bool) {
        if let Some(old_path) = &self.preview_path
            && let Some(selections) = self
                .preview
                .take()
                .and_then(|mut preview| preview.take_review())
        {
            let review = self.reviews.entry(old_path.clone()).or_default();
            if selections.is_empty() && !review.has_file_item() {
                self.reviews.remove(old_path);
            } else {
                review.selections = selections;
            }
        }
        self.preview = None;
        self.preview_error = None;
        if let Some(path) = &path {
            if path.is_dir() {
                self.preview_error = Some(format!("Directory: {}", path.display()));
            } else {
                match Preview::open(path, location) {
                    Ok(mut preview) => {
                        if preview.is_text() {
                            let review = self.reviews.entry(path.clone()).or_default();
                            preview.restore_review(std::mem::take(&mut review.selections), jump);
                        }
                        self.preview = Some(preview);
                    }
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
        self.list_hit.follow();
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

    pub fn editing_preview_search(&self) -> bool {
        self.preview_search().is_some_and(|search| search.editing)
    }

    fn preview_search(&self) -> Option<&super::search::Search> {
        if self.fullscreen {
            self.preview.as_ref().and_then(Preview::search)
        } else {
            None
        }
    }

    pub fn editing_comment(&self) -> bool {
        self.fullscreen
            && (self.file_editor.is_some()
                || self.preview.as_ref().is_some_and(Preview::editing_comment))
    }

    fn line_items<'a>(&'a self, path: &Path, review: &'a FileReview) -> &'a [Selection] {
        if self.preview_path.as_deref() == Some(path)
            && let Some(selections) = self.preview.as_ref().and_then(Preview::selections)
        {
            return selections;
        }
        &review.selections
    }

    pub fn review_items(&self) -> impl Iterator<Item = Item<'_>> {
        self.reviews.iter().flat_map(|(path, review)| {
            let whole = review.has_file_item().then(|| Item {
                path,
                range: None,
                comment: review.comment.as_deref(),
            });
            whole
                .into_iter()
                .chain(self.line_items(path, review).iter().map(|selection| Item {
                    path,
                    range: Some(selection.range()),
                    comment: selection.comment(),
                }))
        })
    }

    pub fn queued_count(&self) -> usize {
        self.review_items().count()
    }

    pub fn finish_review_selection(&mut self) {
        if let Some(preview) = &mut self.preview {
            preview.finish_selection();
        }
    }

    pub fn review_text(&mut self, base: Option<&Path>) -> String {
        self.finish_review_selection();
        self.review_items()
            .map(|item| comment::format_review_item(item.path, base, item.range, item.comment))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn remove_review_item(&mut self, index: usize) {
        let Some(item) = self.review_items().nth(index) else {
            return;
        };
        let path = item.path.to_owned();
        let range = item.range;
        let review = self.reviews.get_mut(&path).unwrap();
        if let Some(range) = range {
            if self.preview_path.as_deref() == Some(path.as_path())
                && let Some(preview) = &mut self.preview
                && preview.is_text()
            {
                preview.remove_review_selection(range);
            } else {
                review
                    .selections
                    .retain(|selection| selection.range() != range);
            }
        } else {
            review.cited = false;
            review.comment = None;
        }
    }

    pub fn handle_review_key(&mut self, key: KeyEvent, base: Option<&Path>) -> bool {
        if let Some(editor) = &mut self.file_editor {
            match editor.handle_key(key) {
                comment::Outcome::Editing => {}
                comment::Outcome::Cancelled => self.file_editor = None,
                comment::Outcome::Saved(text) => {
                    if let Some(path) = &self.preview_path {
                        self.reviews.entry(path.clone()).or_default().comment = Some(text);
                    }
                    self.file_editor = None;
                    self.notice = Some("Comment queued.".into());
                }
            }
            return true;
        }
        if self.editing_comment() {
            if self
                .preview
                .as_mut()
                .is_some_and(|preview| preview.handle_comment(key))
            {
                self.notice = Some("Comment queued.".into());
            }
            return true;
        }
        if !matches!(key.code, KeyCode::Char('a' | 'c'))
            || self.editing_search()
            || key.kind != KeyEventKind::Press
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return false;
        }
        let Some(path) = self.preview_path.as_deref().filter(|path| path.is_file()) else {
            self.notice = Some("Select a file first.".into());
            return true;
        };
        let line_review = self.preview.as_mut().filter(|_| self.fullscreen);
        self.notice = if key.code == KeyCode::Char('c') {
            if let Some(preview) = line_review
                && let Some(started) = preview.start_line_comment(path, base)
            {
                (!started).then(|| "Choose a selection with [ / ].".into())
            } else {
                self.edit_file_comment(base);
                None
            }
        } else if line_review.is_some_and(Preview::finish_selection) {
            Some("Selections are queued. Press S to send all reviews.".into())
        } else {
            let review = self.reviews.entry(path.to_owned()).or_default();
            review.cited = !review.cited;
            Some(if review.cited {
                "File reference queued.".into()
            } else if review.comment.is_some() {
                "File reference removed. The file comment is still queued.".into()
            } else {
                "File reference removed.".into()
            })
        };
        true
    }

    fn edit_file_comment(&mut self, base: Option<&Path>) {
        if let Some(path) = &self.preview_path {
            let previous = self
                .reviews
                .get(path)
                .and_then(|review| review.comment.as_deref())
                .unwrap_or_default();
            self.file_editor = Some(comment::Comment::new(path, base, None, previous));
            self.fullscreen = true;
        }
    }

    pub fn mouse(&mut self, action: mouse::Action, at: Position, base: Option<&Path>) {
        if self.editing_comment() {
            return;
        }
        if !self.editing_search()
            && let Some(path) = &self.preview_path
            && let Some(preview) = &mut self.preview
            && (self.preview_area.contains(at)
                || matches!(action, mouse::Action::Drag | mouse::Action::Release))
            && preview.mouse(action, at, path, base)
        {
            self.notice = None;
            return;
        }
        if action == mouse::Action::Click
            && self.file_comment_area.contains(at)
            && !self.editing_search()
        {
            self.notice = None;
            self.edit_file_comment(base);
            return;
        }
        let Some(row) = self.list_hit.row(at) else {
            return;
        };
        match action {
            mouse::Action::Click if row < self.visible.len() => {
                self.notice = None;
                let selected = self.list.selected() == Some(row);
                self.list.select(Some(row));
                self.update_preview();
                if self.selected_node().is_some_and(|node| node.directory) {
                    self.toggle_directory(false);
                } else if self.narrow || (selected && !self.editing_search()) {
                    self.search_before_edit = None;
                    self.fullscreen = true;
                }
            }
            mouse::Action::Scroll(delta) => self.list_hit.scroll(delta, self.visible.len()),
            _ => {}
        }
    }

    pub fn leave(&mut self) {
        if self.fullscreen {
            self.fullscreen = false;
            if let Some(preview) = &mut self.preview {
                preview.finish_selection();
            }
            self.update_preview();
        }
        self.notice = None;
    }

    pub fn toggle_file_tree(&mut self) {
        if self.fullscreen {
            self.leave();
        } else if self.preview.is_some() {
            self.notice = None;
            self.fullscreen = true;
        }
    }

    pub fn find_files(&mut self) {
        self.leave();
        self.search_before_edit = Some(self.query.clone());
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if self.editing_preview_search() {
            self.preview.as_mut().unwrap().handle_key(key);
            return;
        }
        if self.editing_search() {
            self.notice = None;
            match key.code {
                KeyCode::Esc if key.kind == KeyEventKind::Press => {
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
            return;
        }

        if key.code == KeyCode::Esc {
            if key.kind == KeyEventKind::Press {
                if !self.fullscreen && !self.query.is_empty() {
                    self.query.clear();
                    self.apply_filter();
                } else if let Some(preview) = &mut self.preview {
                    preview.escape();
                }
            }
            return;
        }

        self.notice = None;
        if key.kind == KeyEventKind::Press
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            match key.code {
                KeyCode::Char('e') => {
                    self.toggle_file_tree();
                    return;
                }
                KeyCode::Char('f') => {
                    self.find_files();
                    return;
                }
                KeyCode::Char('X') => {
                    self.clear_selections();
                    return;
                }
                _ => {}
            }
        }

        if key.code == KeyCode::Char('y') && key.kind == KeyEventKind::Press {
            if let Some(path) = &self.preview_path {
                self.notice = Some(
                    match copy_target(path.as_os_str().as_encoded_bytes(), io::stdout().lock()) {
                        Ok(()) => "Sent path to terminal clipboard.".into(),
                        Err(error) => format!("Copy failed: {error}"),
                    },
                );
            }
            return;
        }
        if key.code == KeyCode::Char('r') && key.kind == KeyEventKind::Press {
            self.refresh();
            return;
        }

        if self.fullscreen {
            if let Some(preview) = &mut self.preview {
                preview.handle_key(key);
            }
            return;
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.step(false),
            KeyCode::Down | KeyCode::Char('j') => self.step(true),
            KeyCode::Char('/') => self.find_files(),
            KeyCode::Char('.') if key.kind == KeyEventKind::Press => {
                self.show_all = !self.show_all;
                self.refresh();
            }
            KeyCode::Enter if self.selected_node().is_some_and(|node| node.directory) => {
                self.toggle_directory(false);
            }
            KeyCode::Right | KeyCode::Char('l') => self.toggle_directory(true),
            KeyCode::Left | KeyCode::Char('h') => self.left(),
            KeyCode::Enter
                if key.kind == KeyEventKind::Press
                    && self.selected_node().is_some_and(|node| !node.directory) =>
            {
                self.fullscreen = true;
            }
            _ => {}
        }
    }

    pub fn status(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn menu_context(&self) -> menu::Context {
        let file = self.preview_path.as_deref().is_some_and(Path::is_file);
        if self.fullscreen {
            let progress = self.preview.as_ref().and_then(Preview::text_progress);
            let search = self.preview_search();
            menu::Context::FilesPreview {
                text: progress.is_some(),
                markdown: self.preview.as_ref().is_some_and(Preview::is_markdown),
                file,
                selections: progress.map_or(0, |(_, _, selections, _, _)| selections),
                visual: progress.is_some_and(|(_, _, _, visual, _)| visual),
                searching: search.is_some_and(super::search::Search::is_active),
                matches: search.is_some_and(super::search::Search::has_matches),
            }
        } else {
            menu::Context::FilesTree {
                selected: self.selected_node().is_some(),
                directory: self.selected_node().is_some_and(|node| node.directory),
                file,
                preview: self.preview.is_some(),
            }
        }
    }

    #[cfg(test)]
    pub fn expanded_preview_is_text(&self) -> Option<bool> {
        self.fullscreen
            .then(|| self.preview.as_ref().is_some_and(Preview::is_text))
    }

    fn clear_selections(&mut self) {
        if self.preview.as_mut().is_some_and(Preview::clear_selections) {
            self.notice = Some("File selections cleared.".into());
        }
    }

    pub fn status_line(&self, width: usize) -> (Line<'static>, Option<u16>) {
        if let Some((status, cursor)) = self
            .preview_search()
            .and_then(|search| search.status(width))
        {
            return (Line::styled(status, Style::new().fg(theme::AMBER)), cursor);
        }
        if !self.fullscreen {
            let total = self.tree.file_count;
            if self.editing_search() || !self.query.is_empty() {
                let count = self.visible_file_count();
                return (Line::raw(format!(" {count}/{total} files")), None);
            }
            let text = if let Some(path) = self.selected_relative() {
                let suffix = format!(" · {total} files");
                let path = display_text(&path.to_string_lossy());
                format!(
                    " {}{suffix}",
                    trim_status_path(&path, width, suffix.width())
                )
            } else {
                format!(" {total} files")
            };
            return (Line::raw(text), None);
        }

        let mut spans = Vec::new();
        let progress = self.preview.as_ref().and_then(Preview::text_progress);
        if self.editing_comment() {
            spans.push(Span::styled(
                " COMMENT ",
                Style::new().fg(theme::CYAN).bold(),
            ));
        } else if progress.is_some_and(|(_, _, _, visual, _)| visual) {
            spans.push(Span::styled(
                " VISUAL ",
                Style::new().fg(theme::AMBER).bold(),
            ));
        }
        if progress.is_some_and(|(_, _, _, _, rendered)| rendered) {
            spans.push(Span::styled(" MD ", Style::new().fg(theme::BLUE).bold()));
        }
        let tail = if let Some((line, total, selections, _, _)) = progress {
            if selections > 0 {
                format!(" · Ln {line}/{total} · {selections} sel")
            } else {
                format!(" · Ln {line}/{total}")
            }
        } else {
            self.picture().map_or_else(String::new, |picture| {
                format!(" · {}", picture.information())
            })
        };
        if let Some(path) = &self.preview_path {
            let relative = self
                .root
                .as_ref()
                .and_then(|root| path.strip_prefix(root).ok())
                .unwrap_or(path.as_path());
            let path = display_text(&relative.to_string_lossy());
            let used = spans.iter().map(Span::width).sum::<usize>() + tail.width();
            spans.push(Span::raw(format!(
                " {}",
                trim_status_path(&path, width, used)
            )));
        }
        spans.push(Span::raw(tail));
        (Line::from(spans), None)
    }

    fn visible_file_count(&self) -> usize {
        self.visible
            .iter()
            .filter(|&&index| !self.tree.nodes[index].directory)
            .count()
    }

    pub fn picture(&self) -> Option<&Picture> {
        self.preview.as_ref().and_then(Preview::picture)
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) -> Option<Rect> {
        self.narrow = area.width < theme::NARROW_WIDTH;
        self.list_hit.area = Rect::default();
        self.preview_area = Rect::default();
        self.file_comment_area = Rect::default();
        if self.fullscreen {
            return self.draw_preview(frame, area, true);
        }
        let [list, preview] = if self.narrow {
            [area, Rect::default()]
        } else {
            Layout::horizontal([Constraint::Percentage(36), Constraint::Min(18)]).areas(area)
        };
        let total = self.tree.file_count;
        let count = if self.query.trim().is_empty() {
            total.to_string()
        } else {
            format!("{}/{total}", self.visible_file_count())
        };
        let visibility = if self.show_all { " · all files" } else { "" };
        let errors = self.tree.errors;
        let scan = if errors > 0 {
            format!(" · {errors} scan errors")
        } else {
            String::new()
        };
        let title = format!("Files ({count}){visibility}{scan}");
        let inner = theme::section(frame, list, &title, theme::PANEL);

        let editing = self.editing_search();
        let search_rows = u16::from(editing || !self.query.is_empty());
        let [search, items] =
            Layout::vertical([Constraint::Length(search_rows), Constraint::Min(0)]).areas(inner);
        if !search.is_empty() {
            let reserved = 1 + usize::from(editing);
            let query = theme::elide_left(
                &display_text(&self.query),
                usize::from(search.width).saturating_sub(reserved),
            );
            let prompt = Line::raw(format!("/{query}"));
            if editing {
                let column = (prompt.width() as u16).min(search.width - 1);
                frame.set_cursor_position(Position::new(search.x + column, search.y));
            }
            frame.render_widget(prompt, search);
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
                let offset = self.list_hit.offset(items, self.visible.len(), &self.list);
                *self.list.offset_mut() = offset;
                let files = self
                    .visible
                    .iter()
                    .skip(offset)
                    .take(capacity)
                    .map(|&index| {
                        let node = &self.tree.nodes[index];
                        let color = if node.directory {
                            theme::BLUE
                        } else {
                            theme::TEXT
                        };
                        let queued = !node.directory
                            && self.root.as_ref().is_some_and(|root| {
                                let path = root.join(&node.relative);
                                self.reviews.get(&path).is_some_and(|review| {
                                    review.has_file_item()
                                        || !self.line_items(&path, review).is_empty()
                                })
                            });
                        let icon = if queued {
                            "● "
                        } else if !node.directory {
                            "  "
                        } else if self.is_expanded(node) {
                            "▾ "
                        } else {
                            "▸ "
                        };
                        let icon_color = if queued { theme::AMBER } else { color };
                        Line::from(vec![
                            Span::raw("  ".repeat(node.depth)),
                            Span::styled(icon, Style::new().fg(icon_color)),
                            Span::styled(node.name.as_str(), Style::new().fg(color)),
                        ])
                    })
                    .collect::<Vec<_>>();
                let local = selected.checked_sub(offset).filter(|&row| row < capacity);
                let mut state = ListState::default().with_selected(local);
                frame.render_stateful_widget(
                    List::new(files)
                        .highlight_symbol("▎ ")
                        .highlight_style(theme::SELECTION),
                    items,
                    &mut state,
                );
            }
        }

        if self.narrow {
            self.list_hit.area.x = list.x;
            self.list_hit.area.width = list.width;
            None
        } else {
            self.draw_preview(frame, preview, false)
        }
    }

    fn draw_preview(&mut self, frame: &mut Frame, mut area: Rect, focused: bool) -> Option<Rect> {
        if let Some(editor) = &self.file_editor {
            let [card, body] =
                Layout::vertical([Constraint::Length(4), Constraint::Min(0)]).areas(area);
            editor.draw(frame, card);
            area = body;
        } else if let Some(path) = &self.preview_path
            && let Some(text) = self
                .reviews
                .get(path)
                .and_then(|review| review.comment.as_deref())
        {
            let label = comment::reference_label(path, self.root.as_deref(), None);
            let body = comment::draw_file_comment(frame, area, &label, text);
            self.file_comment_area = Rect {
                height: body.y - area.y,
                ..area
            };
            area = body;
        }
        if area.is_empty() {
            return None;
        }
        if let Some(preview) = &mut self.preview {
            self.preview_area = area;
            return preview.draw(frame, area, focused);
        }
        if !focused
            && let Some(directory) = self.selected_node().filter(|node| node.directory)
            && let Some(path) = self.selected_path()
        {
            let dirs = directory
                .children
                .iter()
                .filter(|&&index| self.tree.nodes[index].directory)
                .count();
            let files = directory.children.len() - dirs;
            let body = theme::section(frame, area, "Directory", theme::BASE);
            frame.render_widget(
                Paragraph::new(format!(
                    "{}\nDirectories {dirs} · Files {files}",
                    display_text(&path.to_string_lossy())
                ))
                .wrap(ratatui::widgets::Wrap { trim: true }),
                body,
            );
            return None;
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

fn trim_status_path(path: &str, width: usize, other: usize) -> String {
    let available = width.saturating_sub(1);
    let budget = available.saturating_sub(other).max(available.min(12));
    theme::elide_left(path, budget)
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

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn browse(root: &Path) -> Files {
        let mut files = Files::new(&SessionContext {
            git_root: Some(root.to_owned()),
            foreground_cwd: Some(root.join("other")),
            ..SessionContext::default()
        });
        files.refresh();
        files
    }

    fn visible(files: &Files) -> Vec<&str> {
        files
            .visible
            .iter()
            .map(|&index| files.tree.nodes[index].relative.to_str().unwrap())
            .collect()
    }

    fn press(files: &mut Files, key: KeyCode) {
        files.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
    }

    #[test]
    fn sorts_directories_before_files_at_each_level() {
        let temp = tempfile::tempdir().unwrap();
        for path in [
            "a.txt", "z.txt", "b/a.txt", "b/z/y", "b/z/b", "b/d/z", "c/t",
        ] {
            write(temp.path(), path, "");
        }
        fs::create_dir(temp.path().join("empty")).unwrap();
        let files = browse(temp.path());
        assert_eq!(
            visible(&files),
            [
                "b", "b/d", "b/d/z", "b/z", "b/z/b", "b/z/y", "b/a.txt", "c", "c/t", "empty",
                "a.txt", "z.txt"
            ]
        );
        assert_eq!(files.tree.file_count, 7);
    }

    #[test]
    fn toggles_folders_and_moves_to_their_parent() {
        let temp = tempfile::tempdir().unwrap();
        write(temp.path(), "dir/nested/note.txt", "note");
        write(temp.path(), "top.txt", "top");
        let mut files = browse(temp.path());
        press(&mut files, KeyCode::Enter);
        assert_eq!(visible(&files), ["dir", "top.txt"]);
        press(&mut files, KeyCode::Right);
        assert_eq!(
            visible(&files),
            ["dir", "dir/nested", "dir/nested/note.txt", "top.txt"]
        );
        press(&mut files, KeyCode::Char('l'));
        assert_eq!(files.selected_relative(), Some(Path::new("dir/nested")));
        press(&mut files, KeyCode::Right);
        assert_eq!(
            files.selected_relative(),
            Some(Path::new("dir/nested/note.txt"))
        );
        assert!(files.preview.is_some());
        press(&mut files, KeyCode::Char('h'));
        assert_eq!(files.selected_relative(), Some(Path::new("dir/nested")));
        assert!(files.preview.is_none());
        press(&mut files, KeyCode::Left);
        assert_eq!(visible(&files), ["dir", "dir/nested", "top.txt"]);
        press(&mut files, KeyCode::Left);
        assert_eq!(files.selected_relative(), Some(Path::new("dir")));
        press(&mut files, KeyCode::Down);
        assert_eq!(files.selected_relative(), Some(Path::new("dir/nested")));
        press(&mut files, KeyCode::Enter);
        assert!(visible(&files).contains(&"dir/nested/note.txt"));
    }

    #[test]
    fn searches_matching_branches_without_changing_expanded_folders() {
        let temp = tempfile::tempdir().unwrap();
        for path in [
            "src/deep/main.rs",
            "src/deep/other.rs",
            "src/test.rs",
            "tests/main.rs",
        ] {
            write(temp.path(), path, "");
        }
        let mut files = browse(temp.path());
        press(&mut files, KeyCode::Enter);
        let expanded = files.expanded.clone();
        assert_eq!(visible(&files), ["src", "tests", "tests/main.rs"]);
        press(&mut files, KeyCode::Char('/'));
        for ch in "maIN SRC".chars() {
            press(&mut files, KeyCode::Char(ch));
        }
        assert_eq!(visible(&files), ["src", "src/deep", "src/deep/main.rs"]);
        press(&mut files, KeyCode::Enter);
        press(&mut files, KeyCode::Char('/'));
        press(&mut files, KeyCode::Char('x'));
        assert!(files.visible.is_empty());
        press(&mut files, KeyCode::Esc);
        assert_eq!(visible(&files), ["src", "src/deep", "src/deep/main.rs"]);
        press(&mut files, KeyCode::Esc);
        assert_eq!(visible(&files), ["src", "tests", "tests/main.rs"]);
        assert_eq!(files.expanded, expanded);
    }

    #[test]
    fn opens_a_hidden_file_and_expands_its_ancestors_across_refresh() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, ".gitignore", ".hidden/\n");
        write(root, "src/deep/.hidden/note.rs", "fn example() {}\n");
        write(root, "README.md", "readme");
        let mut files = browse(root);
        assert!(!visible(&files).contains(&"src/deep/.hidden"));
        press(&mut files, KeyCode::Enter);
        press(&mut files, KeyCode::Char('/'));
        for ch in "readme".chars() {
            press(&mut files, KeyCode::Char(ch));
        }
        press(&mut files, KeyCode::Enter);
        let location = FileLocation {
            row: Some(1),
            ..FileLocation::default()
        };
        files.open_file(root.join("src/deep/.hidden/note.rs"), location);
        assert!(files.fullscreen && files.show_all && files.query.is_empty());
        assert!(files.preview.is_some());
        let expanded = files.expanded.clone();
        for path in ["src", "src/deep", "src/deep/.hidden"] {
            assert!(expanded.contains(Path::new(path)));
        }
        press(&mut files, KeyCode::Char('r'));
        assert_eq!(files.preview_location, location);
        assert_eq!(files.expanded, expanded);
        press(&mut files, KeyCode::Esc);
        assert!(files.fullscreen);
        press(&mut files, KeyCode::Esc);
        assert!(files.fullscreen);
        press(&mut files, KeyCode::Char('e'));
        assert_eq!(
            files.selected_relative(),
            Some(Path::new("src/deep/.hidden/note.rs"))
        );
        press(&mut files, KeyCode::Char('.'));
        assert!(!visible(&files).contains(&"src/deep/.hidden"));
        assert_eq!(files.selected_relative(), Some(Path::new("src/deep")));
    }

    #[test]
    fn initially_expands_only_top_level_folders_for_large_projects() {
        let temp = tempfile::tempdir().unwrap();
        for i in 0..151 {
            write(temp.path(), &format!("src/nested/file{i}.rs"), "");
        }
        let mut files = browse(temp.path());
        assert_eq!(visible(&files), ["src", "src/nested"]);
        press(&mut files, KeyCode::Right);
        assert_eq!(files.selected_relative(), Some(Path::new("src/nested")));
        press(&mut files, KeyCode::Enter);
        assert_eq!(files.visible.len(), 153);
    }

    #[test]
    fn directory_overview_replaces_an_image_preview() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("assets");
        fs::create_dir(&folder).unwrap();
        let image = folder.join("icon.png");
        image::DynamicImage::new_rgba8(2, 2).save(&image).unwrap();
        let mut files = browse(temp.path());
        files.open_file(image, FileLocation::default());
        press(&mut files, KeyCode::Char('e'));
        let mut terminal = Terminal::new(TestBackend::new(100, 15)).unwrap();
        terminal
            .draw(|frame| {
                assert!(files.draw(frame, frame.area()).is_some());
            })
            .unwrap();
        press(&mut files, KeyCode::Left);
        assert!(files.picture().is_none());
        terminal
            .draw(|frame| {
                assert!(files.draw(frame, frame.area()).is_none());
            })
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(rendered.contains("Directories 0 · Files 1"));
    }
}

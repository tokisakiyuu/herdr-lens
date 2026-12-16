use std::{
    io,
    path::Path,
    process::{Command, Stdio},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, List, ListItem, ListState},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    PaneCapture, Result, copy_target,
    refs::{self, Kind, Reference, Target},
    snapshot::Snapshot,
};

use super::{
    display_text,
    preview::{Picture, Preview, SCROLL_KEYS},
};

pub struct References {
    occurrences: Vec<Reference>,
    entries: Vec<(usize, usize)>,
    list: ListState,
    cursor: Position,
    origin: Position,
    show_list: bool,
    list_focused: bool,
    preview: Option<Preview>,
}

impl References {
    pub fn new(capture: &PaneCapture) -> Self {
        let occurrences = refs::extract(&capture.snapshot, &capture.context);
        let mut sorted: Vec<_> = (0..occurrences.len()).collect();
        sorted.sort_by_key(|&index| {
            let target = &occurrences[index].target;
            (target.kind(), target)
        });
        sorted.dedup_by(|left, right| occurrences[*left].target == occurrences[*right].target);
        let mut previous = None;
        let mut headings = 0;
        let entries = sorted
            .into_iter()
            .enumerate()
            .map(|(index, occurrence)| {
                let kind = occurrences[occurrence].target.kind();
                if previous != Some(kind) {
                    previous = Some(kind);
                    headings += 1;
                }
                (occurrence, index + headings)
            })
            .collect();
        let mut view = Self {
            occurrences,
            entries,
            list: ListState::default(),
            cursor: Position::ORIGIN,
            origin: Position::ORIGIN,
            show_list: true,
            list_focused: false,
            preview: None,
        };
        if !view.occurrences.is_empty() {
            view.jump_to(0);
        }
        view
    }

    pub fn refresh(&mut self, capture: &PaneCapture) {
        let selected = self.current().map(|reference| &reference.target);
        let mut next = Self::new(capture);
        next.show_list = self.show_list;
        next.list_focused = self.list_focused;
        if let Some(index) = selected.and_then(|target| {
            next.occurrences
                .iter()
                .position(|reference| &reference.target == target)
        }) {
            next.jump_to(index);
        }
        *self = next;
    }

    pub fn handle_preview(&mut self, key: KeyEvent) -> bool {
        let Some(preview) = self.preview.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.preview = None,
            _ => preview.handle_key(key),
        }
        true
    }

    pub fn close_preview(&mut self) {
        self.preview = None;
    }

    pub fn picture(&self) -> Option<&Picture> {
        self.preview.as_ref().and_then(Preview::picture)
    }

    pub fn draw_preview(&mut self, frame: &mut Frame, area: Rect) -> Option<Rect> {
        self.preview
            .as_mut()
            .and_then(|preview| preview.draw_popup(frame, area))
    }

    pub fn hint(&self) -> String {
        if self.preview.is_some() {
            return format!("{SCROLL_KEYS} · q/Esc back");
        }
        "Tab/⇧Tab jump · f focus · v list · hjkl move · y copy · ↵ open · r refresh · q quit".into()
    }

    pub fn selection_message(&self) -> Option<String> {
        self.current()
            .map(|reference| reference.target.to_string())
            .or_else(|| {
                self.occurrences
                    .is_empty()
                    .then(|| "No references in the visible snapshot.".into())
            })
    }

    pub fn handle_key(&mut self, key: KeyEvent, size: (u16, u16)) -> Option<String> {
        match key.code {
            KeyCode::Char('v') => {
                self.show_list = !self.show_list;
                if !self.show_list {
                    self.list_focused = false;
                }
            }
            KeyCode::Char('f') if self.show_list => {
                self.list_focused = !self.list_focused;
                if self.list_focused && self.current().is_none() {
                    self.step_list(false);
                }
            }
            KeyCode::Tab | KeyCode::BackTab => {
                let backward =
                    key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                if self.list_focused {
                    self.step_list(backward);
                } else {
                    self.step_snapshot(backward);
                }
            }
            KeyCode::Up | KeyCode::Char('k') if self.list_focused => self.step_list(true),
            KeyCode::Down | KeyCode::Char('j') if self.list_focused => self.step_list(false),
            KeyCode::Char('y') | KeyCode::Enter if key.kind == KeyEventKind::Press => {
                let Some(target) = self.current().map(|reference| reference.target.clone()) else {
                    return Some("Move to a reference first.".into());
                };
                if key.code == KeyCode::Char('y') {
                    return Some(
                        match copy_target(&target.to_string(), io::stdout().lock()) {
                            Ok(()) => "Sent target to terminal clipboard.".into(),
                            Err(error) => format!("Copy failed: {error}"),
                        },
                    );
                }
                match target {
                    Target::Url(url) => {
                        return Some(match open_url(&url) {
                            Ok(()) => format!("Opened {url}"),
                            Err(error) => format!("Open failed: {error}"),
                        });
                    }
                    Target::File { path, row, col } => match Preview::open(&path, row, col) {
                        Ok(preview) => self.preview = Some(preview),
                        Err(error) => return Some(format!("{error} · {}", path.display())),
                    },
                }
            }
            _ => self.move_cursor(key.code, size),
        }
        None
    }

    fn move_cursor(&mut self, key: KeyCode, (width, height): (u16, u16)) {
        if self.list_focused {
            return;
        }
        match key {
            KeyCode::Left | KeyCode::Char('h') => self.cursor.x = self.cursor.x.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => {
                self.cursor.x = self.cursor.x.saturating_add(1).min(width - 1)
            }
            KeyCode::Up | KeyCode::Char('k') => self.cursor.y = self.cursor.y.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor.y = self.cursor.y.saturating_add(1).min(height - 1)
            }
            _ => return,
        }
        self.sync_list();
    }

    fn current(&self) -> Option<&Reference> {
        let index = self.occurrences.partition_point(|reference| {
            (reference.y, reference.columns.start) <= (self.cursor.y, self.cursor.x)
        });
        index.checked_sub(1).and_then(|i| {
            let reference = &self.occurrences[i];
            (reference.y == self.cursor.y && reference.columns.contains(&self.cursor.x))
                .then_some(reference)
        })
    }

    fn sync_list(&mut self) {
        let index = self.current().and_then(|reference| {
            let target = &reference.target;
            self.entries
                .binary_search_by_key(&(target.kind(), target), |&(index, _)| {
                    let target = &self.occurrences[index].target;
                    (target.kind(), target)
                })
                .ok()
        });
        if let Some(index) = index {
            self.list.select(Some(self.entries[index].1));
        } else {
            *self.list.selected_mut() = None;
        }
    }

    fn jump_to(&mut self, index: usize) {
        let reference = &self.occurrences[index];
        self.cursor = Position::new(reference.columns.start, reference.y);
        self.sync_list();
    }

    fn step_snapshot(&mut self, backward: bool) {
        let len = self.occurrences.len();
        if len == 0 {
            return;
        }
        let index = self.occurrences.partition_point(|reference| {
            if backward {
                (reference.y, reference.columns.end - 1) < (self.cursor.y, self.cursor.x)
            } else {
                (reference.y, reference.columns.start) <= (self.cursor.y, self.cursor.x)
            }
        });
        self.jump_to(if backward {
            index.checked_sub(1).unwrap_or(len - 1)
        } else {
            index % len
        });
    }

    fn step_list(&mut self, backward: bool) {
        let len = self.entries.len();
        if len == 0 {
            return;
        }
        let selected = self.list.selected().and_then(|selected| {
            self.entries
                .binary_search_by_key(&selected, |&(_, row)| row)
                .ok()
        });
        let index = match selected {
            Some(index) if backward => index.checked_sub(1).unwrap_or(len - 1),
            Some(index) => (index + 1) % len,
            None if backward => len - 1,
            None => 0,
        };
        self.jump_to(self.entries[index].0);
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, capture: &PaneCapture) {
        let snapshot = &capture.snapshot;
        let base = capture
            .context
            .working_dir()
            .or(capture.context.git_root.as_deref());
        if self.show_list && area.width >= 32 {
            let [left, right] =
                Layout::horizontal([Constraint::Min(14), Constraint::Percentage(38)]).areas(area);
            self.draw_snapshot(frame, left, snapshot);
            self.draw_list(frame, right, base);
        } else if self.show_list && self.list_focused {
            self.draw_list(frame, area, base);
        } else {
            self.draw_snapshot(frame, area, snapshot);
        }
    }

    fn draw_snapshot(&mut self, frame: &mut Frame, area: Rect, snapshot: &Snapshot) {
        let block = pane_border("Snapshot", !self.list_focused || !self.show_list);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.is_empty() {
            return;
        }
        self.origin.x = self
            .origin
            .x
            .min(self.cursor.x)
            .max(self.cursor.x.saturating_sub(inner.width - 1));
        self.origin.y = self
            .origin
            .y
            .min(self.cursor.y)
            .max(self.cursor.y.saturating_sub(inner.height - 1));
        let (width, height) = snapshot.size();
        let mut references = self.occurrences.iter().peekable();
        let buffer = frame.buffer_mut();
        for y in 0..inner.height.min(height - self.origin.y) {
            for x in 0..inner.width.min(width - self.origin.x) {
                let (source_x, source_y) = (self.origin.x + x, self.origin.y + y);
                let cell = snapshot.cell(source_x, source_y);
                if cell.continuation && x != 0 {
                    continue;
                }
                let symbol = if cell.text.is_empty() {
                    " "
                } else {
                    &cell.text
                };
                let size = symbol.width() as u16;
                if size > inner.width - x {
                    continue;
                }
                while references.peek().is_some_and(|reference| {
                    (reference.y, reference.columns.end) <= (source_y, source_x)
                }) {
                    references.next();
                }
                let mut style = references
                    .peek()
                    .filter(|reference| {
                        reference.y == source_y && reference.columns.contains(&source_x)
                    })
                    .map(|reference| reference_style(reference.target.kind()))
                    .unwrap_or_default();
                if self.cursor.y == source_y && (source_x..source_x + size).contains(&self.cursor.x)
                {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                buffer[(inner.x + x, inner.y + y)]
                    .set_symbol(symbol)
                    .set_style(style);
            }
        }
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect, base: Option<&Path>) {
        let mut items = Vec::new();
        let mut group = None;
        for &(index, _) in &self.entries {
            let target = &self.occurrences[index].target;
            let kind = target.kind();
            if group != Some(kind) {
                let name = match kind {
                    Kind::Url => "URLs",
                    Kind::Location => "File locations",
                    Kind::File => "Files",
                };
                items.push(ListItem::new(Line::styled(
                    name,
                    reference_style(kind).bold(),
                )));
                group = Some(kind);
            }
            let label = base.map_or_else(|| target.to_string(), |base| target.label(base));
            items.push(ListItem::new(display_text(&label)));
        }
        frame.render_stateful_widget(
            List::new(items)
                .block(pane_border("References", self.list_focused))
                .highlight_symbol("› ")
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
            area,
            &mut self.list,
        );
    }
}

fn pane_border(title: &str, focused: bool) -> Block<'_> {
    Block::bordered()
        .title(title)
        .border_style(Style::new().fg(if focused {
            Color::Cyan
        } else {
            Color::DarkGray
        }))
}

fn reference_style(kind: Kind) -> Style {
    Style::new()
        .fg(match kind {
            Kind::Url => Color::Cyan,
            Kind::Location => Color::Yellow,
            Kind::File => Color::Green,
        })
        .add_modifier(Modifier::UNDERLINED)
}

fn open_url(url: &str) -> Result<()> {
    let supported = url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    });
    if !supported {
        return Err("Browser actions support HTTP and HTTPS URLs.".into());
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let status = Command::new(program)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with {status}").into())
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;

    use crate::{context::SessionContext, snapshot::parse_frame};

    use super::*;

    #[test]
    fn keeps_duplicate_occurrences_navigable_and_syncs_unique_list_entries() {
        let snapshot = parse_frame(
            80,
            2,
            "https://z.example https://a.example https://z.example ./file.rs:2",
        )
        .unwrap();
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot,
        };
        let mut view = References::new(&capture);
        let size = capture.snapshot.size();
        assert_eq!(view.occurrences.len(), 4);
        assert_eq!(view.entries.len(), 3);
        assert_eq!(view.list.selected(), Some(2));

        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        view.handle_key(key(KeyCode::Tab), size);
        assert_eq!(
            view.selection_message().as_deref(),
            Some("https://a.example")
        );
        view.handle_key(key(KeyCode::Tab), size);
        assert_eq!(view.cursor.x, 36);
        assert_eq!(view.list.selected(), Some(2));
        view.handle_key(key(KeyCode::BackTab), size);
        assert_eq!(view.cursor.x, 18);

        view.handle_key(key(KeyCode::Char('f')), size);
        view.handle_key(key(KeyCode::Down), size);
        assert_eq!(view.cursor.x, 0);
        view.handle_key(key(KeyCode::Down), size);
        assert_eq!(view.selection_message().as_deref(), Some("./file.rs:2"));
        view.handle_key(key(KeyCode::Char('v')), size);
        view.handle_key(key(KeyCode::Right), size);
        assert_eq!(view.cursor.x, 55);
    }
}

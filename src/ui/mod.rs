//! Overlay event loop, shared keyboard and mouse routing, and view composition.

mod comment;
mod files;
mod git;
mod menu;
mod mouse;
mod preview;
mod references;
mod review;
mod search;
mod theme;

use std::{io, path::PathBuf, sync::mpsc, thread, time::Duration};

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers,
    },
    execute,
};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
};

use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{Overlay, PaneCapture, refs::FileLocation, snapshot};

use self::{
    files::Files,
    git::GitView,
    menu::Menu,
    preview::{KittyOutput, Picture},
    references::{Action, References},
    review::ReviewList,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Tab {
    #[default]
    Refs,
    Git,
    Files,
}

struct MouseCapture;

impl Drop for MouseCapture {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableMouseCapture);
    }
}

#[derive(Clone, Copy)]
enum ChromeAction {
    Key(KeyCode),
    ReviewQueue,
}

#[derive(Default)]
struct Chrome {
    areas: Vec<Rect>,
    buttons: Vec<(Rect, ChromeAction)>,
}

impl Chrome {
    fn record(
        &mut self,
        area: Rect,
        line: &Line<'_>,
        actions: impl IntoIterator<Item = ChromeAction>,
    ) {
        self.areas.push(area);
        let mut x = area.x;
        for (span, action) in line.spans.iter().zip(actions) {
            let width = span.width().min(usize::from(area.right() - x)) as u16;
            self.buttons
                .push((Rect::new(x, area.y, width, area.height), action));
            x += width;
        }
    }

    fn action_at(&self, at: Position) -> Option<ChromeAction> {
        self.buttons
            .iter()
            .find_map(|(area, action)| area.contains(at).then_some(*action))
    }
}

const TAB_BUTTONS: [ChromeAction; 3] = [
    ChromeAction::Key(KeyCode::Char('1')),
    ChromeAction::Key(KeyCode::Char('2')),
    ChromeAction::Key(KeyCode::Char('3')),
];

pub struct App {
    overlay: Overlay,
    tab: Tab,
    refs: References,
    files: Option<Files>,
    git: Option<GitView>,
    status: Option<String>,
    review: Option<ReviewList>,
    menu: Option<Menu>,
    chrome: Chrome,
}

impl App {
    pub fn new(overlay: Overlay) -> Self {
        let refs = References::new(&overlay.capture);
        let startup = overlay.tab;
        let mut app = Self {
            overlay,
            tab: Tab::Refs,
            refs,
            files: None,
            git: None,
            status: None,
            review: None,
            menu: None,
            chrome: Chrome::default(),
        };
        app.switch_tab(startup);
        app
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let _mouse_capture = MouseCapture;
        execute!(io::stdout(), EnableMouseCapture)?;
        let mut graphics = KittyOutput::new(io::stdout());
        let result = self.run_loop(terminal, &mut graphics);
        let cleanup = graphics.clear();
        result.and(cleanup)
    }

    fn run_loop(
        &mut self,
        terminal: &mut DefaultTerminal,
        graphics: &mut KittyOutput<io::Stdout>,
    ) -> io::Result<()> {
        let mut pending = self.start_osc8_capture();
        let mut interacted = false;
        'render: loop {
            if self.menu.is_some() || self.review.is_some() {
                graphics.clear()?;
            }
            let mut image_area = None;
            terminal.draw(|frame| image_area = self.draw(frame))?;
            let picture = image_area.and_then(|area| self.picture().map(|picture| (picture, area)));
            graphics.show(picture)?;

            loop {
                if !self.overlay.enrich_osc8 {
                    pending = None;
                }
                if let Some(receive) = &pending {
                    match receive.try_recv() {
                        Ok(frame) => {
                            pending = None;
                            self.enrich_osc8(frame, interacted);
                            continue 'render;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            pending = None;
                            self.overlay.enrich_osc8 = false;
                            continue 'render;
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                    if !event::poll(Duration::from_millis(16))? {
                        continue;
                    }
                } else if self.tab == Tab::Refs
                    && self.review.is_none()
                    && self.status.is_some()
                    && !event::poll(Duration::from_secs(3))?
                {
                    self.status = None;
                    continue 'render;
                }

                match event::read()? {
                    Event::Resize(..) => {
                        graphics.resize()?;
                        continue 'render;
                    }
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        interacted = true;
                        if !self.handle_key(key) {
                            return Ok(());
                        }
                        continue 'render;
                    }
                    Event::Mouse(mouse) => {
                        if let Some((action, at)) = mouse::Action::from_event(mouse) {
                            interacted = true;
                            if !self.handle_mouse(action, at, comment::send_to_pane) {
                                return Ok(());
                            }
                            continue 'render;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn handle_mouse(
        &mut self,
        action: mouse::Action,
        at: Position,
        send: impl FnOnce(&str, &str) -> crate::Result<()>,
    ) -> bool {
        use mouse::Action::{Click, Scroll};
        let key_event = |key| KeyEvent::new(key, KeyModifiers::NONE);
        if let Some(menu) = &mut self.menu {
            match action {
                Click => {
                    if let Some(key) = menu.key_at(at) {
                        self.menu = None;
                        return self.handle_key_with(key_event(key), send);
                    }
                    if !menu.area.contains(at) {
                        self.menu = None;
                    }
                }
                Scroll(delta) if menu.area.contains(at) => menu.scroll(delta),
                _ => {}
            }
            return true;
        }
        if let Some(review) = &mut self.review {
            match action {
                Click if !review.area.contains(at) => self.review = None,
                Click => {
                    if let Some(index) = review.item_at(at) {
                        self.jump_to_review(index);
                    }
                }
                Scroll(delta) if review.area.contains(at) => {
                    review
                        .move_selection(delta, self.files.as_ref().map_or(0, Files::queued_count));
                }
                _ => {}
            }
            return true;
        }
        if self.preview_search_editing() {
            return true;
        }
        let files_editing = self.tab == Tab::Files
            && self
                .files
                .as_ref()
                .is_some_and(|files| files.editing_search() || files.editing_comment());
        if self.chrome.areas.iter().any(|area| area.contains(at))
            && !matches!(action, mouse::Action::Drag | mouse::Action::Release)
        {
            if action == Click
                && !files_editing
                && let Some(button) = self.chrome.action_at(at)
            {
                match button {
                    ChromeAction::Key(key) => return self.handle_key_with(key_event(key), send),
                    ChromeAction::ReviewQueue => self.open_review(),
                }
            }
            return true;
        }
        match self.tab {
            Tab::Refs => {
                if action == Click && !self.refs.tooltip_contains(at) {
                    self.status = None;
                }
                let action = self.refs.mouse(action, at);
                self.apply_reference_action(action);
            }
            Tab::Git => {
                if action == Click {
                    self.status = None;
                }
                let git = self.git.as_mut().unwrap();
                if git.mouse(action, at)
                    && let Some((path, location)) = git.file_to_open()
                {
                    self.open_file(path, location);
                }
            }
            Tab::Files => {
                let context = &self.overlay.capture.context;
                let base = context
                    .git_root
                    .as_deref()
                    .or_else(|| context.working_dir());
                self.files.as_mut().unwrap().mouse(action, at, base);
            }
        }
        true
    }

    // terminal session observe supplies OSC 8 targets that the initial ANSI read omits.
    // Run it off-thread so the overlay can draw and accept input on the first frame.
    fn start_osc8_capture(&self) -> Option<mpsc::Receiver<snapshot::Snapshot>> {
        if !self.overlay.enrich_osc8 {
            return None;
        }
        let binary = self.overlay.binary.clone();
        let pane = self.overlay.capture.context.pane_id.clone();
        let size = self.overlay.capture.snapshot.size();
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            if let Ok(frame) = snapshot::capture(&binary, &pane, Some(size)) {
                let _ = send.send(frame);
            }
        });
        Some(receive)
    }

    fn enrich_osc8(&mut self, frame: snapshot::Snapshot, interacted: bool) {
        self.overlay.enrich_osc8 = false;
        if frame.size() == self.overlay.capture.snapshot.size() {
            self.overlay.capture.snapshot = frame;
            self.refs.enrich(&self.overlay.capture, interacted);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> bool {
        self.handle_key_with(key, comment::send_to_pane)
    }

    fn preview_search_editing(&self) -> bool {
        match self.tab {
            Tab::Files => self
                .files
                .as_ref()
                .is_some_and(Files::editing_preview_search),
            Tab::Git => self.git.as_ref().is_some_and(GitView::editing_search),
            Tab::Refs => false,
        }
    }

    fn handle_key_with(
        &mut self,
        key: KeyEvent,
        send: impl FnOnce(&str, &str) -> crate::Result<()>,
    ) -> bool {
        if self.preview_search_editing() {
            self.status = None;
            match self.tab {
                Tab::Files => self.files.as_mut().unwrap().handle_key(key),
                Tab::Git => {
                    self.git.as_mut().unwrap().handle_key(key);
                }
                Tab::Refs => {}
            }
            return true;
        }
        if self.tab == Tab::Files && self.files.as_ref().is_some_and(Files::editing_search) {
            self.files.as_mut().unwrap().handle_key(key);
            return true;
        }
        let context = &self.overlay.capture.context;
        let base = context
            .git_root
            .as_deref()
            .or_else(|| context.working_dir());
        if self.tab == Tab::Files && self.files.as_ref().is_some_and(Files::editing_comment) {
            self.files.as_mut().unwrap().handle_review_key(key, base);
            return true;
        }
        if key.kind == KeyEventKind::Release
            || key.code == KeyCode::Char(' ')
            || (key.code == KeyCode::Esc && key.kind != KeyEventKind::Press)
        {
            return true;
        }
        if key.code == KeyCode::Char('?') {
            if key.kind == KeyEventKind::Press {
                self.menu = self.menu.is_none().then(Menu::default);
            }
            return true;
        }
        if let Some(menu) = &mut self.menu {
            match key.code {
                KeyCode::Esc => {
                    self.menu = None;
                    return true;
                }
                KeyCode::Up | KeyCode::Down => {
                    menu.scroll(if key.code == KeyCode::Up { -1 } else { 1 });
                    return true;
                }
                _ => self.menu = None,
            }
        }
        if key.code == KeyCode::Char('q') && key.modifiers.is_empty() {
            return key.kind != KeyEventKind::Press;
        }
        let send_review = key.kind == KeyEventKind::Press
            && !key
                .modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
            && (key.code == KeyCode::Char('S')
                || (key.code == KeyCode::Char('s')
                    && key.modifiers.contains(KeyModifiers::CONTROL)));
        if send_review {
            let text = self
                .files
                .as_mut()
                .map_or_else(String::new, |files| files.review_text(base));
            if text.is_empty() {
                self.status = Some(
                    "Nothing queued to send (select lines, press a to cite, or c to comment)."
                        .into(),
                );
            } else {
                match send(&context.pane_id, &text) {
                    Ok(()) => return false,
                    Err(error) => self.status = Some(format!("Could not insert review: {error}")),
                }
            }
            return true;
        }
        let requested_tab = match key.code {
            KeyCode::Char('1') => Some(Tab::Refs),
            KeyCode::Char('2') => Some(Tab::Git),
            KeyCode::Char('3') => Some(Tab::Files),
            _ => None,
        };
        if let Some(tab) = requested_tab {
            self.review = None;
            self.switch_tab(tab);
            return true;
        }
        if key.code == KeyCode::Char('p') && key.modifiers.is_empty() {
            if key.kind == KeyEventKind::Press && self.review.is_none() {
                self.open_review();
            }
            return true;
        }
        if key.code == KeyCode::Char('r') && key.kind == KeyEventKind::Press {
            self.review = None;
        }
        if let Some(review) = &mut self.review {
            let count = self.files.as_ref().map_or(0, Files::queued_count);
            match key.code {
                KeyCode::Esc if key.kind == KeyEventKind::Press => self.review = None,
                KeyCode::Enter if key.kind == KeyEventKind::Press => {
                    let index = review.selected;
                    self.jump_to_review(index);
                }
                KeyCode::Char('x' | 'd') if key.kind == KeyEventKind::Press && count > 0 => {
                    let files = self.files.as_mut().unwrap();
                    files.remove_review_item(review.selected);
                    let remaining = files.queued_count();
                    review.move_selection(0, remaining);
                    if remaining == 0 {
                        self.review = None;
                    }
                    self.status = None;
                }
                KeyCode::Up | KeyCode::Char('k') => review.move_selection(-1, count),
                KeyCode::Down | KeyCode::Char('j') => review.move_selection(1, count),
                _ => {}
            }
            return true;
        }
        if self.tab == Tab::Files && self.files.as_mut().unwrap().handle_review_key(key, base) {
            self.status = None;
            return true;
        }
        if key.code != KeyCode::Esc {
            self.status = None;
        }
        if self.tab == Tab::Files {
            self.files.as_mut().unwrap().handle_key(key);
            return true;
        }
        if self.tab == Tab::Git {
            let git = self.git.as_mut().unwrap();
            if key.kind == KeyEventKind::Press
                && (key.code == KeyCode::Char('o')
                    || (key.code == KeyCode::Enter && git.enter_opens_file()))
            {
                if let Some((path, location)) = git.file_to_open() {
                    self.open_file(path, location);
                }
                return true;
            }
            if git.handle_key(key) {
                return true;
            }
        }
        match key.code {
            KeyCode::Char('r') if key.kind == KeyEventKind::Press => self.refresh(),
            _ if self.tab == Tab::Refs => {
                let action = self.refs.handle_key(key);
                self.apply_reference_action(action);
            }
            _ => {}
        }
        true
    }

    fn apply_reference_action(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Notice(message) => self.status = Some(message),
            Action::OpenFile { path, location } => self.open_file(path, location),
        }
    }

    fn open_review(&mut self) {
        if let Some(files) = &mut self.files {
            files.finish_review_selection();
        }
        self.status = None;
        self.review = Some(ReviewList::default());
    }

    fn jump_to_review(&mut self, index: usize) {
        let Some(item) = self
            .files
            .as_ref()
            .and_then(|files| files.review_items().nth(index))
        else {
            return;
        };
        let path = item.path.to_owned();
        let location = item
            .range
            .map_or_else(FileLocation::default, |(start, end)| FileLocation {
                row: Some(start),
                end_row: (end > start).then_some(end),
                col: None,
            });
        self.review = None;
        self.open_file(path, location);
    }

    fn open_file(&mut self, path: PathBuf, location: FileLocation) {
        self.switch_tab(Tab::Files);
        self.files.as_mut().unwrap().open_file(path, location);
    }

    fn switch_tab(&mut self, tab: Tab) {
        if tab == self.tab {
            return;
        }
        if let Some(files) = &mut self.files {
            files.leave();
        }
        if matches!(tab, Tab::Files) && self.files.is_none() {
            let mut files = Files::new(&self.overlay.capture.context);
            files.refresh();
            self.files = Some(files);
        }
        if let Some(git) = &mut self.git {
            git.leave();
        }
        if matches!(tab, Tab::Git) && self.git.is_none() {
            self.git = Some(GitView::new(&self.overlay.capture.context));
        }
        self.status = None;
        self.tab = tab;
    }

    fn picture(&self) -> Option<&Picture> {
        match self.tab {
            Tab::Refs => None,
            Tab::Files => self.files.as_ref().and_then(Files::picture),
            Tab::Git => self.git.as_ref().and_then(GitView::picture),
        }
    }

    fn refresh(&mut self) {
        self.overlay.enrich_osc8 = false;
        match PaneCapture::fetch(
            &self.overlay.binary,
            &self.overlay.capture.context.pane_id,
            Some(self.overlay.capture.snapshot.size()),
        ) {
            Ok(capture) => {
                self.refs.refresh(&capture);
                if let Some(files) = &mut self.files {
                    files.set_context(&capture.context);
                }
                self.overlay.capture = capture;
                self.status = Some("Refreshed source pane.".into());
            }
            Err(error) => self.status = Some(format!("Session refresh failed: {error}")),
        }
        if let Some(git) = &mut self.git {
            git.refresh(&self.overlay.capture.context);
        }
    }

    fn draw(&mut self, frame: &mut Frame) -> Option<Rect> {
        self.chrome.areas.clear();
        self.chrome.buttons.clear();
        let area = frame.area();
        let image_area = if self.tab == Tab::Refs {
            if area.is_empty() {
                return None;
            }
            self.refs.focus_initial(area);
            let hud_y = if self.refs.cursor().is_none_or(|position| position.y < 2) {
                area.bottom() - 1
            } else {
                area.y
            };
            self.refs.draw(frame, area, &self.overlay.capture, hud_y);
            if !self.overlay.enrich_osc8 {
                self.refs.draw_empty_state(frame, area);
            }
            self.draw_hud(frame, area, hud_y);
            None
        } else {
            self.draw_workspace(frame, area)
        };
        let image_area = if let Some(review) = &mut self.review {
            let context = &self.overlay.capture.context;
            let base = context
                .git_root
                .as_deref()
                .or_else(|| context.working_dir());
            let items: Vec<_> = self.files.iter().flat_map(Files::review_items).collect();
            review.draw(frame, &items, base, self.status.as_deref());
            None
        } else {
            image_area
        };
        if let Some(menu) = &mut self.menu {
            let context = if self.review.is_some() {
                menu::Context::Review
            } else {
                match self.tab {
                    Tab::Refs => self.refs.menu_context(),
                    Tab::Git => self.git.as_ref().unwrap().menu_context(),
                    Tab::Files => self.files.as_ref().unwrap().menu_context(),
                }
            };
            let queued = self.files.as_ref().map_or(0, Files::queued_count);
            menu.draw(frame, context, queued);
            return None;
        }
        image_area
    }

    fn tab_spans(&self, width: u16) -> Vec<Span<'static>> {
        let labels = match width {
            24.. => [" 1 Refs ", " 2 Git ", " 3 Files "],
            20.. => ["1 Refs ", "2 Git ", "3 Files"],
            12.. => [" 1R ", " 2G ", " 3F "],
            6.. => ["1R", "2G", "3F"],
            _ => ["1", "2", "3"],
        };
        [Tab::Refs, Tab::Git, Tab::Files]
            .into_iter()
            .zip(labels)
            .map(|(tab, label)| {
                let style = if tab == self.tab {
                    Style::new().fg(theme::CYAN).bg(theme::SELECTED).bold()
                } else {
                    Style::new().fg(theme::TEXT)
                };
                Span::styled(label, style)
            })
            .collect()
    }

    fn draw_hud(&mut self, frame: &mut Frame, area: Rect, y: u16) {
        let mut actions = TAB_BUTTONS.to_vec();
        let hint = menu_hint(area.width);
        let available = usize::from(area.width).saturating_sub(hint.width());
        let review = self
            .files
            .as_ref()
            .map(Files::queued_count)
            .filter(|&count| count > 0)
            .map(review_badge)
            .filter(|badge| badge.width() + 12 <= available);
        let tab_width = available - review.as_ref().map_or(0, Span::width);
        let mut spans = self.tab_spans(tab_width as u16);
        if tab_width < 3 {
            spans.truncate(tab_width);
            actions.truncate(tab_width);
        }
        if let Some(review) = review {
            spans.push(review);
            actions.push(ChromeAction::ReviewQueue);
        }
        spans.push(hint);
        actions.push(ChromeAction::Key(KeyCode::Char('?')));
        let line = Line::from(spans);
        let width = line.width().min(usize::from(area.width)) as u16;
        let hud = Rect::new(area.right() - width, y, width, 1);
        theme::paint(frame, hud, theme::BAR);
        self.chrome.record(hud, &line, actions);
        frame.render_widget(line, hud);
        if let Some(status) = &self.status {
            let status = display_text(status);
            let width = (status.width() + 2).min(usize::from(area.width)) as u16;
            let adjacent = if y == area.y {
                y.saturating_add(1)
            } else {
                y - 1
            };
            let position = if width < hud.x - area.x {
                Some((hud.x - width - 1, y))
            } else if area.height > 1 {
                Some((area.right() - width, adjacent))
            } else {
                None
            };
            if let Some((x, y)) = position {
                let y = if self.refs.drawer_contains(Position::new(x, y)) {
                    area.y
                } else {
                    y
                };
                let notice = Rect::new(x, y, width, 1);
                self.chrome.areas.push(notice);
                theme::paint(frame, notice, theme::BAR);
                frame.render_widget(
                    Line::styled(format!(" {status} "), Style::new().fg(theme::CYAN)),
                    notice,
                );
            }
        }
    }

    fn draw_workspace(&mut self, frame: &mut Frame, area: Rect) -> Option<Rect> {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        theme::paint(frame, area, theme::BASE);
        theme::paint(frame, header, theme::BAR);
        let mut spans = self.tab_spans(header.width);
        if let Some(branch) = &self.overlay.capture.context.git_branch {
            let prefix = " · ";
            let width = usize::from(header.width)
                .saturating_sub(spans.iter().map(Span::width).sum::<usize>() + prefix.width());
            if width >= 2 && !branch.is_empty() {
                let branch = display_text(branch);
                let branch = if branch.width() > width {
                    let mut left = width - 1;
                    let head: String = branch
                        .graphemes(true)
                        .take_while(|glyph| {
                            if let Some(remaining) = left.checked_sub(glyph.width()) {
                                left = remaining;
                                true
                            } else {
                                false
                            }
                        })
                        .collect();
                    format!("{head}…")
                } else {
                    branch
                };
                spans.push(Span::raw(format!("{prefix}{branch}")));
            }
        }
        let line = Line::from(spans);
        self.chrome.record(header, &line, TAB_BUTTONS);
        frame.render_widget(line, header);

        theme::paint(frame, footer, theme::BAR);
        let count = self.files.as_ref().map_or(0, Files::queued_count);
        let hint = menu_hint(footer.width);
        let review = review_badge(count);
        let right = if count > 0 && hint.width() + review.width() <= usize::from(footer.width) {
            Line::from(vec![review, hint])
        } else {
            Line::from(hint)
        };
        let right_width = right.width().min(usize::from(footer.width)) as u16;
        let split = footer.width - right_width;
        let left_width = split.saturating_sub(1);
        let ((left, cursor), image_area) = if self.tab == Tab::Files {
            let files = self.files.as_mut().unwrap();
            let image_area = files.draw(frame, body);
            let left = match self.status.as_deref().or(files.status()) {
                Some(notice) => (status_notice(notice), None),
                None => files.status_line(usize::from(left_width)),
            };
            (left, image_area)
        } else {
            let git = self.git.as_mut().unwrap();
            let image_area = git.draw(frame, body);
            let left = match self.status.as_deref().or(git.status()) {
                Some(notice) => (status_notice(notice), None),
                None => git.status_line(usize::from(left_width)),
            };
            (left, image_area)
        };
        frame.render_widget(
            left,
            Rect {
                width: left_width,
                ..footer
            },
        );
        if let Some(column) = cursor.filter(|_| footer.height > 0) {
            frame.set_cursor_position(Position::new(footer.x + column, footer.y));
        }
        let right_area = Rect::new(footer.x + split, footer.y, right_width, footer.height);
        let actions = [
            ChromeAction::ReviewQueue,
            ChromeAction::Key(KeyCode::Char('?')),
        ];
        self.chrome.areas.push(footer);
        self.chrome.record(
            right_area,
            &right,
            actions.into_iter().skip(2 - right.spans.len()),
        );
        frame.render_widget(right, right_area);
        image_area
    }
}

fn status_notice(notice: &str) -> Line<'static> {
    Line::styled(
        format!(" {}", display_text(notice)),
        Style::new().fg(theme::CYAN),
    )
}

fn menu_hint(width: u16) -> Span<'static> {
    Span::styled(
        if width >= 3 { " ? " } else { "?" },
        Style::new().fg(theme::BLUE).bold(),
    )
}

fn review_badge(count: usize) -> Span<'static> {
    Span::styled(
        format!(" Review {count} "),
        Style::new().fg(theme::AMBER).bold(),
    )
}

fn display_text(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use crossterm::event::{KeyEvent, KeyModifiers};
    use ratatui::{
        Terminal,
        backend::TestBackend,
        style::{Color, Modifier},
    };

    use crate::{context::SessionContext, snapshot::parse_frame};

    use super::*;

    fn refs_app(text: &str, root: &Path) -> App {
        refs_app_with_height(text, root, 10)
    }

    fn refs_app_with_height(text: &str, root: &Path, height: u16) -> App {
        App::new(Overlay {
            binary: "herdr".into(),
            capture: PaneCapture {
                context: SessionContext {
                    cwd: Some(root.to_owned()),
                    ..SessionContext::default()
                },
                snapshot: parse_frame(240, height, text).unwrap(),
            },
            tab: Tab::Refs,
            enrich_osc8: false,
        })
    }

    fn press(app: &mut App, code: KeyCode) {
        assert!(app.handle_key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    fn screen(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(100)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn opens_ignored_file_uri_in_files_at_its_location_and_restores_the_list() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join(".my file.rs");
        fs::write(&target, "first\nabcde\nthird\n").unwrap();
        fs::write(root.path().join("other.rs"), "other").unwrap();
        fs::write(root.path().join(".gitignore"), ".my file.rs\n").unwrap();
        let uri = format!("file://localhost{}:2:3", target.display()).replace(' ', "%20");
        let mut app = refs_app(
            &format!("\x1b]8;;{uri}\x07Open file\x1b]8;;\x07"),
            root.path(),
        );
        for key in [
            KeyCode::Char('3'),
            KeyCode::Char('/'),
            KeyCode::Enter,
            KeyCode::Char('1'),
            KeyCode::Enter,
        ] {
            press(&mut app, key);
        }
        assert_eq!(app.tab, Tab::Files);
        assert!(screen(&mut app).contains(".my file.rs:2:3"));
        press(&mut app, KeyCode::Char('r'));
        assert!(screen(&mut app).contains(".my file.rs:2:3"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('e'));
        let listing = screen(&mut app);
        assert!(listing.contains("▎   .my file.rs"), "{listing}");
        assert!(listing.contains("all files"));
        assert!(!listing.contains("No matching files"));
    }

    #[test]
    fn carries_an_osc8_range_into_files_and_preserves_it_on_refresh() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("range.rs");
        fs::write(&path, "fn line() {}\n".repeat(42)).unwrap();
        let uri = format!(
            "\x1b]8;;file://{}#L37-L40\x07range\x1b]8;;\x07",
            path.display()
        );
        let mut app = refs_app(&uri, root.path());
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tab, Tab::Files);
        assert!(screen(&mut app).contains("range.rs:37-40"));

        fs::write(&path, "fn line() {}\n".repeat(39)).unwrap();
        press(&mut app, KeyCode::Char('r'));
        assert!(screen(&mut app).contains("range.rs:37-39 (range clipped at EOF)"));
    }

    #[test]
    fn opens_external_files_images_and_directories_from_refs() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let external_config = outside
            .path()
            .join("external-project-with-a-long-directory-name");
        fs::create_dir(&external_config).unwrap();
        let code = external_config.join("external.rs");
        let image = outside.path().join("image.png");
        fs::write(&code, "first\nsecond\nthird\n").unwrap();
        fs::write(root.path().join("local.rs"), "local preview").unwrap();
        image::DynamicImage::new_rgba8(3, 2).save(&image).unwrap();
        let mut app = refs_app(
            &format!(
                "{}:2\r\nfile://{}\r\nfile://{}/",
                code.display(),
                image.display(),
                outside.path().display()
            ),
            root.path(),
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tab, Tab::Files);
        assert!(screen(&mut app).contains("external.rs:2"));
        let absolute = code.canonicalize().unwrap();
        let absolute = absolute.to_string_lossy();
        let width = (absolute.width() + 40).max(100) as u16;
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let footer: String = (0..width).map(|x| buffer[(x, 19)].symbol()).collect();
        assert!(
            footer.starts_with(&format!(" {absolute} · Ln 2/3")),
            "{footer}"
        );

        let narrowed = phone_draw(&mut app, &mut phone());
        let footer = narrowed.lines().last().unwrap();
        assert!(
            footer.starts_with(" …") && footer.contains("external.rs · Ln 2/3"),
            "{footer}"
        );
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(&mut app).contains("local preview"));
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tab, Tab::Files);
        assert!(app.picture().is_some());
        assert!(screen(&mut app).contains("3 × 2"));
        press(&mut app, KeyCode::Esc);
        assert!(app.picture().is_some());
        press(&mut app, KeyCode::Char('e'));
        assert!(app.picture().is_none());
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tab, Tab::Files);
        assert!(screen(&mut app).contains("Directory:"));
    }

    #[test]
    fn git_open_moves_to_the_file_tree_at_the_diff_location() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::write(root.join("src/deep/code.rs"), "fn example() {}\n").unwrap();
        for args in [&["init", "-q"][..], &["add", "src/deep/code.rs"][..]] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        let mut app = refs_app("", root);
        app.overlay.capture.context.git_root = Some(root.to_owned());
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Enter);
        assert!(!screen(&mut app).contains("code.rs"));
        press(&mut app, KeyCode::Char('2'));
        assert!(screen(&mut app).contains("Staged"));
        press(&mut app, KeyCode::Char('e'));
        assert!(!screen(&mut app).contains("Staged"));
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(app.tab, Tab::Files);
        assert!(screen(&mut app).contains("code.rs:1"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(&mut app).contains("▎       code.rs"));
    }

    fn save_comment(app: &mut App, text: &str) {
        press(app, KeyCode::Char('c'));
        for ch in text.chars() {
            press(app, KeyCode::Char(ch));
        }
        assert!(
            app.handle_key_with(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), |_, _| {
                panic!("saving a comment must not contact the agent")
            })
        );
    }

    fn send_key(ch: char, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), modifiers)
    }

    #[test]
    fn files_escape_cancels_comment_visual_and_selection_without_leaving_preview() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("code.rs"), "first\nsecond\nthird").unwrap();
        let mut app = refs_app("code.rs:2", root.path());
        press(&mut app, KeyCode::Enter);
        screen(&mut app);

        press(&mut app, KeyCode::Char('c'));
        assert!(app.files.as_ref().unwrap().editing_comment());
        press(&mut app, KeyCode::Esc);
        assert!(!app.files.as_ref().unwrap().editing_comment());
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);

        press(&mut app, KeyCode::Char('v'));
        assert!(screen(&mut app).contains(" VISUAL "));
        press(&mut app, KeyCode::Esc);
        assert!(!screen(&mut app).contains(" VISUAL "));
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);

        for _ in 0..3 {
            press(&mut app, KeyCode::Esc);
            let files = app.files.as_ref().unwrap();
            assert_eq!(files.queued_count(), 0);
            assert_eq!(files.expanded_preview_is_text(), Some(true));
        }
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(&mut app).contains("Files (1)"));
        press(&mut app, KeyCode::Esc);
        assert!(screen(&mut app).contains("Files (1)"));
    }

    #[test]
    fn refs_escape_dismisses_menu_queue_and_drawer_one_at_a_time() {
        let root = tempfile::tempdir().unwrap();
        let mut app = refs_app("https://example.test", root.path());
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('f'));
        assert!(screen(&mut app).contains("References"));
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('?'));

        press(&mut app, KeyCode::Esc);
        assert!(app.menu.is_none() && app.review.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.review.is_none());
        assert!(screen(&mut app).contains("References"));

        let selected = app.refs.cursor();
        for _ in 0..3 {
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.tab, Tab::Refs);
            assert_eq!(app.refs.cursor(), selected);
            assert!(!screen(&mut app).contains("References"));
        }
    }

    #[test]
    fn workspace_status_shows_branch_modes_and_right_aligned_review_count() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        fs::write(root.path().join("src/code.rs"), "first\nsecond\nthird").unwrap();
        let mut app = refs_app("src/code.rs:2", root.path());
        app.overlay.capture.context.agent = Some("agy".into());
        app.overlay.capture.context.agent_status = Some("idle".into());
        app.overlay.capture.context.git_branch = Some("main".into());
        press(&mut app, KeyCode::Enter);

        let status = screen(&mut app);
        let header = status.lines().next().unwrap();
        assert_eq!(header.trim(), "1 Refs  2 Git  3 Files  · main");
        let footer = status.lines().last().unwrap();
        assert!(footer.starts_with(" src/code.rs · Ln 2/3 · 1 sel"));
        assert!(footer.ends_with(" Review 1  ? "));
        assert!(!footer.contains("Esc") && !footer.contains("j/k") && !footer.contains("? help"));
        assert!(!footer.contains("q quit"));

        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Down);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let footer: String = buffer.content()[1900..]
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(footer.starts_with(" VISUAL  src/code.rs · Ln 3/3 · 1 sel"));
        let review_column = footer.chars().position(|ch| ch == 'R').unwrap() as u16;
        assert_eq!(buffer[(review_column, 19)].fg, theme::AMBER);
        assert_eq!(buffer[(1, 19)].fg, theme::AMBER);
        assert_eq!(buffer[(60, 19)].bg, theme::BAR);

        press(&mut app, KeyCode::Char('c'));
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let footer: String = buffer.content()[1900..]
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(footer.starts_with(" COMMENT  src/code.rs · Ln 3/3 · 1 sel"));
        assert_eq!(buffer[(1, 19)].fg, theme::CYAN);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('a'));
        let notice = screen(&mut app);
        let footer = notice.lines().last().unwrap();
        assert!(footer.starts_with(" Selections are queued") && footer.ends_with(" Review 1  ? "));
        press(&mut app, KeyCode::Char('2'));
        let git = screen(&mut app);
        let footer = git.lines().last().unwrap();
        assert!(footer.ends_with(" Review 1  ? "));
        assert!(!footer.contains("q quit"));
        assert!(!git.lines().next().unwrap().contains("Review"));
    }

    #[test]
    fn git_footer_shows_the_commit_subject_with_priority_for_review_and_feedback() {
        let root = tempfile::tempdir().unwrap();
        let subject = "Describe the complete commit subject in the footer across the screen";
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(root.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-q"]);
        fs::write(root.path().join("code.rs"), "fn main() {}\n").unwrap();
        let make_app = || {
            let mut app = refs_app("", root.path());
            app.overlay.capture.context.git_root = Some(root.path().to_owned());
            app
        };
        let mut empty = make_app();
        press(&mut empty, KeyCode::Char('2'));
        assert_eq!(screen(&mut empty).lines().last().unwrap().trim(), "?");

        fs::write(root.path().join("work.rs"), "before\n").unwrap();
        run(&["add", "code.rs", "work.rs"]);
        run(&[
            "-c",
            "user.name=Herdr Lens",
            "-c",
            "user.email=herdr-lens@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            subject,
        ]);
        fs::write(root.path().join("code.rs"), "fn staged() {}\n").unwrap();
        run(&["add", "code.rs"]);
        fs::write(root.path().join("work.rs"), "modified\n").unwrap();
        fs::write(root.path().join("scratch.rs"), "untracked\n").unwrap();
        let mut app = make_app();
        for key in ['3', 'a', '2', 'k'] {
            press(&mut app, KeyCode::Char(key));
        }
        for _ in 0..6 {
            assert_eq!(
                screen(&mut app).lines().last().unwrap().trim(),
                "Review 1  ?"
            );
            press(&mut app, KeyCode::Down);
        }
        let wide = screen(&mut app);
        let footer = wide.lines().last().unwrap();
        assert!(footer.starts_with(&format!(" {subject}")));
        assert!(footer.ends_with(" Review 1  ? "));
        assert!(!footer.contains("code.rs") && !footer.contains(" changes"));
        assert!(wide.lines().filter(|line| line.contains(subject)).count() == 1);

        press(&mut app, KeyCode::Right);
        let file = screen(&mut app);
        assert!(
            file.lines()
                .last()
                .unwrap()
                .starts_with(&format!(" {subject}"))
        );
        press(&mut app, KeyCode::Char('e'));
        let expanded = screen(&mut app);
        assert!(!expanded.contains("▾ Commit"));
        assert!(
            expanded
                .lines()
                .last()
                .unwrap()
                .starts_with(&format!(" {subject}"))
        );

        let mut narrow = phone();
        let narrow_screen = phone_draw(&mut app, &mut narrow);
        let footer = narrow_screen.lines().last().unwrap();
        assert!(footer.starts_with(" Describe the complete commit"));
        assert!(footer.contains('…') && footer.ends_with(" Review 1  ? "));

        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Up);
        app.status = Some("Refreshed source pane.".into());
        let feedback = phone_draw(&mut app, &mut narrow);
        let footer = feedback.lines().last().unwrap();
        assert!(footer.starts_with(" Refreshed source pane."));
        assert!(footer.ends_with(" Review 1  ? "));
    }

    #[test]
    fn native_cursor_follows_search_input_in_files_tree_preview_and_git_diff() {
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new("git")
            .current_dir(root.path())
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let path = root.path().join("README.md");
        fs::write(&path, "# 中文 search\n").unwrap();
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.git_root = Some(root.path().to_owned());
        let mut terminal = phone();

        press(&mut app, KeyCode::Char('3'));
        for ch in "/中文".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        let tree = phone_draw(&mut app, &mut terminal);
        assert!(tree.lines().nth(2).unwrap().starts_with(" /中 文"));
        assert!(tree.lines().last().unwrap().starts_with(" 0/1 files"));
        assert_eq!(tree.matches("/中 文").count(), 1);
        assert_eq!(terminal.get_cursor_position().unwrap(), Position::new(6, 2));
        for _ in 0..30 {
            press(&mut app, KeyCode::Char('界'));
        }
        let tree = phone_draw(&mut app, &mut terminal);
        assert!(tree.lines().nth(2).unwrap().starts_with(" /…"));
        assert_eq!(tree.matches("/…").count(), 1);
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(47, 2)
        );
        press(&mut app, KeyCode::Esc);

        app.open_file(path, FileLocation::default());
        for markdown in [true, false] {
            if !markdown {
                press(&mut app, KeyCode::Char('m'));
            }
            for ch in "/中文".chars() {
                press(&mut app, KeyCode::Char(ch));
            }
            phone_draw(&mut app, &mut terminal);
            assert_eq!(
                terminal.get_cursor_position().unwrap(),
                Position::new(6, 31)
            );
            press(&mut app, KeyCode::Esc);
        }

        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Enter);
        phone_draw(&mut app, &mut terminal);
        for ch in "/中文".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        phone_draw(&mut app, &mut terminal);
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(6, 31)
        );
        for _ in 0..30 {
            press(&mut app, KeyCode::Char('界'));
        }
        let clipped = phone_draw(&mut app, &mut terminal);
        assert!(clipped.lines().last().unwrap().starts_with(" /…"));
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!(cursor, Position::new(39, 31));
        assert_eq!(
            terminal.backend().buffer()[(cursor.x + 1, cursor.y)].symbol(),
            "·"
        );

        press(&mut app, KeyCode::Enter);
        terminal.set_cursor_position(Position::new(1, 1)).unwrap();
        assert!(phone_draw(&mut app, &mut terminal).contains(" · 0/0"));
        assert_eq!(terminal.get_cursor_position().unwrap(), Position::new(1, 1));
    }

    #[test]
    fn expanded_source_search_captures_text_jumps_and_clears_before_review_selections() {
        let root = tempfile::tempdir().unwrap();
        let source = format!(
            "// foo Foo\n// foo\n{}\t{} Foo\n",
            "\n".repeat(50),
            "x".repeat(110)
        );
        let path = root.path().join("code.rs");
        fs::write(&path, source).unwrap();
        let mut app = refs_app("", root.path());
        app.open_file(
            path,
            FileLocation {
                row: Some(1),
                ..FileLocation::default()
            },
        );
        let mut terminal = phone();
        phone_draw(&mut app, &mut terminal);
        for ch in "/q ?123".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        let rendered = phone_draw(&mut app, &mut terminal);
        assert!(rendered.contains("/q ?123 · 0/0"), "{rendered}");
        assert_eq!(app.tab, Tab::Files);
        assert!(app.menu.is_none() && app.files.as_ref().unwrap().editing_preview_search());
        press(&mut app, KeyCode::Backspace);
        assert!(phone_draw(&mut app, &mut terminal).contains("/q ?12 · 0/0"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);
        assert!(!phone_draw(&mut app, &mut terminal).contains("/q"));

        for ch in "/foo".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert!(phone_draw(&mut app, &mut terminal).contains("/foo · 1/4"));
        let buffer = terminal.backend().buffer();
        assert!(
            buffer.content().iter().any(|cell| cell.symbol() == "f"
                && cell.bg == theme::AMBER
                && cell.fg == theme::BASE)
        );
        assert!(
            buffer
                .content()
                .iter()
                .any(|cell| cell.symbol() == "F" && cell.bg == Color::Rgb(78, 66, 38))
        );
        press(&mut app, KeyCode::Enter);
        assert!(!app.files.as_ref().unwrap().editing_preview_search());
        press(&mut app, KeyCode::Char('n'));
        assert!(phone_draw(&mut app, &mut terminal).contains("/foo · 2/4"));
        for ch in ['N', 'N'] {
            press(&mut app, KeyCode::Char(ch));
        }
        let last = phone_draw(&mut app, &mut terminal);
        assert!(
            last.contains("/foo · 4/4") && last.contains("Foo"),
            "{last}"
        );
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|cell| cell.symbol() == "F" && cell.bg == theme::AMBER)
        );
        press(&mut app, KeyCode::Char('n'));
        assert!(phone_draw(&mut app, &mut terminal).contains("/foo · 1/4"));

        press(&mut app, KeyCode::Char('?'));
        assert!(screen(&mut app).contains("Next / prev match"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);
        assert!(!phone_draw(&mut app, &mut terminal).contains("/foo"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 0);
        assert_eq!(
            app.files.as_ref().unwrap().expanded_preview_is_text(),
            Some(true)
        );
    }

    #[test]
    fn markdown_search_rebuilds_matches_when_switching_between_rendered_text_and_source() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("README.md");
        fs::write(&path, "# Alpha **beta**\n\nAlpha *beta*\n").unwrap();
        let mut app = refs_app("", root.path());
        app.open_file(path, FileLocation::default());
        screen(&mut app);
        for ch in "/alpha beta".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Enter);
        let mut terminal = phone();
        let first = phone_draw(&mut app, &mut terminal);
        assert!(first.contains("/alpha beta · 1/2"), "{first}");
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|cell| cell.symbol() == "A" && cell.bg == theme::AMBER)
        );
        press(&mut app, KeyCode::Char('n'));
        assert!(screen(&mut app).contains("/alpha beta · 2/2"));
        press(&mut app, KeyCode::Char('N'));
        assert!(screen(&mut app).contains("/alpha beta · 1/2"));
        press(&mut app, KeyCode::Char('m'));
        assert!(screen(&mut app).contains("/alpha beta · 0/0"));
        press(&mut app, KeyCode::Char('m'));
        assert!(screen(&mut app).contains("/alpha beta · 1/2"));
    }

    #[test]
    fn expanded_git_diff_search_owns_input_and_keeps_diff_open_after_escape() {
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new("git")
            .current_dir(root.path())
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(output.status.success());
        fs::write(
            root.path().join("code.rs"),
            "first Foo\nsecond foo\nthird FOO\n",
        )
        .unwrap();
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.git_root = Some(root.path().to_owned());
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Enter);
        screen(&mut app);
        for ch in "/q ?123".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert!(screen(&mut app).contains("/q ?123 · 0/0"));
        assert_eq!(app.tab, Tab::Git);
        assert!(app.menu.is_none());
        press(&mut app, KeyCode::Esc);
        for ch in "/foo".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert!(screen(&mut app).contains("/foo · 1/3"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tab, Tab::Git);
        assert!(!app.git.as_ref().unwrap().editing_search());
        press(&mut app, KeyCode::Char('N'));
        let mut terminal = phone();
        let last = phone_draw(&mut app, &mut terminal);
        assert!(last.contains("/foo · 3/3"), "{last}");
        let buffer = terminal.backend().buffer();
        assert!(
            buffer
                .content()
                .iter()
                .any(|cell| cell.symbol() == "F" && cell.bg == theme::AMBER)
        );
        assert!(
            buffer
                .content()
                .iter()
                .any(|cell| cell.symbol() == "f" && cell.bg == Color::Rgb(78, 66, 38))
        );
        press(&mut app, KeyCode::Char('n'));
        assert!(phone_draw(&mut app, &mut terminal).contains("/foo · 1/3"));
        press(&mut app, KeyCode::Esc);
        let cleared = phone_draw(&mut app, &mut terminal);
        assert!(
            !cleared.contains("/foo") && !cleared.contains("Changes"),
            "{cleared}"
        );
    }

    #[test]
    fn files_status_shows_tree_filter_and_image_metadata() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("code.rs"), "").unwrap();
        image::DynamicImage::new_rgba8(4, 2)
            .save(root.path().join("pic.png"))
            .unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        let tree = screen(&mut app);
        let footer = tree.lines().last().unwrap();
        assert!(footer.starts_with(" code.rs · 2 files") && footer.ends_with(" ? "));
        assert!(!footer.contains("Review") && !footer.contains("q quit"));
        for ch in "/pic".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert!(
            screen(&mut app)
                .lines()
                .last()
                .unwrap()
                .starts_with(" 1/2 files")
        );
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        let image = screen(&mut app);
        let footer = image.lines().last().unwrap();
        assert!(footer.starts_with(" pic.png · 4 × 2  ·  PNG"), "{footer}");
        assert!(footer.contains(" B"));
    }

    #[test]
    fn inline_review_captures_input_and_queues_comments_between_code_lines() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("code.rs"),
            "first\nsecond\nthird\nfourth\nfifth",
        )
        .unwrap();
        let mut app = refs_app("code.rs:2-3", root.path());
        press(&mut app, KeyCode::Enter);
        assert!(screen(&mut app).contains("Review 1"));
        press(&mut app, KeyCode::Char('a'));
        assert!(screen(&mut app).contains("Selections are queued"));

        press(&mut app, KeyCode::Char('c'));
        let mut terminal = phone();
        let editing = phone_draw(&mut app, &mut terminal);
        let start = terminal.get_cursor_position().unwrap();
        let rows: Vec<_> = editing.lines().collect();
        let anchor = rows
            .iter()
            .position(|line| line.contains("3  third"))
            .unwrap();
        assert!(
            rows[anchor + 1].contains("Comment · [code.rs:2-3]"),
            "{editing}"
        );
        assert!(rows[anchor + 5].contains("4  fourth"), "{editing}");
        assert_eq!(usize::from(start.y), anchor + 2);
        press(&mut app, KeyCode::Char('舍'));
        phone_draw(&mut app, &mut terminal);
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(start.x + 2, start.y)
        );
        press(&mut app, KeyCode::Left);
        phone_draw(&mut app, &mut terminal);
        assert_eq!(terminal.get_cursor_position().unwrap(), start);
        press(&mut app, KeyCode::Esc);
        assert!(!app.files.as_ref().unwrap().editing_comment());

        save_comment(&mut app, "123q?r S 检查");
        assert_eq!(app.tab, Tab::Files);
        assert!(app.menu.is_none());
        assert!(!app.files.as_ref().unwrap().editing_comment());
        press(&mut app, KeyCode::Char('r'));
        let saved = screen(&mut app);
        let rows: Vec<_> = saved.lines().collect();
        let anchor = rows
            .iter()
            .position(|line| line.contains("3  third"))
            .unwrap();
        assert!(
            rows[anchor + 1].contains("Comment queued · :2-3"),
            "{saved}"
        );
        assert!(rows[anchor + 2].contains("123q?r S 检"), "{saved}");
        assert!(rows[anchor + 4].contains("4  fourth"), "{saved}");

        press(&mut app, KeyCode::Char('x'));
        let removed = screen(&mut app);
        assert!(!removed.contains("Comment queued"));
        assert!(!removed.contains("Review "));
    }

    #[test]
    fn whole_file_reviews_work_for_text_and_image_and_keep_the_draft_local() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("code.rs"),
            "code-first-line\ncode-second-line",
        )
        .unwrap();
        image::DynamicImage::new_rgba8(4, 2)
            .save(root.path().join("pic.png"))
            .unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        for (file, content, previous) in
            [("code.rs", "code-first-line", 0), ("pic.png", "4 × 2", 1)]
        {
            for expected in [previous + 1, previous] {
                assert!(
                    app.handle_key_with(send_key('a', KeyModifiers::NONE), |_, _| {
                        panic!("toggling a file reference must stay local")
                    })
                );
                assert_eq!(app.files.as_ref().unwrap().queued_count(), expected);
            }
            press(&mut app, KeyCode::Char('c'));
            let editing = screen(&mut app);
            let label = format!("Comment · [{file}]");
            assert!(editing.find(&label).unwrap() < editing.find(content).unwrap());
            assert!(
                app.handle_key_with(send_key('s', KeyModifiers::CONTROL), |_, _| {
                    panic!("comment input owns Ctrl+s")
                })
            );
            for ch in "检查".chars() {
                press(&mut app, KeyCode::Char(ch));
            }
            press(&mut app, KeyCode::Enter);
            let saved = screen(&mut app);
            assert!(
                saved.find(&format!("Comment queued · [{file}]")).unwrap()
                    < saved.find(content).unwrap()
            );
            press(&mut app, KeyCode::Char('e'));
            assert!(screen(&mut app).contains(&format!("● {file}")));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Char('c'));
            assert!(screen(&mut app).contains('检'));
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Char('e'));
            press(&mut app, KeyCode::Down);
        }
    }

    #[test]
    fn batches_reviews_across_files_in_order_and_exits_only_after_a_successful_insert() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("z.rs"), "one\ntwo\nthree\nfour\nfive\nsix").unwrap();
        fs::write(root.path().join("a.rs"), "fn main() {}").unwrap();
        let mut app = refs_app("z.rs:2-3", root.path());
        app.overlay.capture.context.pane_id = "w3:p7".into();

        assert!(
            app.handle_key_with(send_key('S', KeyModifiers::SHIFT), |_, _| {
                panic!("nothing is queued")
            })
        );
        assert!(screen(&mut app).contains("Nothing queued to send"));
        press(&mut app, KeyCode::Enter);
        save_comment(&mut app, "first range");
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('v'),
            KeyCode::Char('j'),
            KeyCode::Char('v'),
        ] {
            press(&mut app, code);
        }
        save_comment(&mut app, "second range");
        for code in [
            KeyCode::Char('G'),
            KeyCode::Char('v'),
            KeyCode::Char('v'),
            KeyCode::Char('e'),
            KeyCode::Char('a'),
        ] {
            press(&mut app, code);
        }
        save_comment(&mut app, "whole file");
        for code in [KeyCode::Char('e'), KeyCode::Up, KeyCode::Char('a')] {
            press(&mut app, code);
        }
        let tree = screen(&mut app);
        assert!(tree.contains("Review 5"), "{tree}");
        assert!(tree.contains("● a.rs") && tree.contains("● z.rs"), "{tree}");

        press(&mut app, KeyCode::Char('/'));
        assert!(
            app.handle_key_with(send_key('S', KeyModifiers::SHIFT), |_, _| {
                panic!("search owns Shift+S")
            })
        );
        assert!(screen(&mut app).contains("/S"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('1'));

        let expected = "[a.rs]\n[z.rs]\nwhole file\n[z.rs:2-3]\nfirst range\n[z.rs:4-5]\nsecond range\n[z.rs:6]";
        let mut attempts = 0;
        assert!(
            app.handle_key_with(send_key('S', KeyModifiers::SHIFT), |pane, text| {
                assert_eq!(pane, "w3:p7");
                assert_eq!(text, expected);
                attempts += 1;
                Err("test failure".into())
            })
        );
        assert!(screen(&mut app).contains("Could not insert review: test failure"));
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 5);
        assert!(
            !app.handle_key_with(send_key('s', KeyModifiers::CONTROL), |pane, text| {
                assert_eq!(pane, "w3:p7");
                assert_eq!(text, expected);
                attempts += 1;
                Ok(())
            })
        );
        assert_eq!(attempts, 2);
    }

    #[test]
    fn context_menu_draws_only_actions_available_in_the_current_view() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        fs::write(path.join("code.rs"), "first\nsecond\nthird").unwrap();
        fs::write(path.join("README.md"), "# Title\n\nBody").unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(path)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let mut app = refs_app("code.rs:2", path);
        app.overlay.capture.context.git_root = Some(path.to_owned());

        for (key, title, present, absent) in [
            ('?', "Refs", "Toggle drawer", "Focus drawer"),
            ('v', "Refs", "Focus drawer", "Find files"),
            ('2', "Git · Changes", "Expand diff", "Open line in Files"),
            ('e', "Git · Diff", "Open line in Files", "Expand diff"),
            ('3', "Files · Tree", "Find files", "Visual select"),
        ] {
            if key != '?' {
                press(&mut app, KeyCode::Char(key));
            }
            press(&mut app, KeyCode::Char('?'));
            let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
            terminal
                .draw(|frame| {
                    app.draw(frame);
                })
                .unwrap();
            let area = app.menu.as_ref().unwrap().area;
            assert_eq!((area.right(), area.bottom()), (99, 19));
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(area.x, area.y)].bg, theme::MODAL_BAR);
            assert_eq!(buffer[(area.x, area.y + 1)].bg, theme::MODAL);
            assert_eq!(buffer[(area.x, area.y + 1)].symbol(), " ");
            let rendered = screen(&mut app);
            assert!(
                rendered.contains(title) && rendered.contains(present),
                "{rendered}"
            );
            assert!(!rendered.contains(absent), "{rendered}");
            assert!(!rendered.contains("Send review") && !rendered.contains("Review queue ("));
            press(&mut app, KeyCode::Char('?'));
            assert!(app.menu.is_none());
        }

        app.open_file(path.join("code.rs"), FileLocation::default());
        press(&mut app, KeyCode::Char('?'));
        let clean = screen(&mut app);
        assert!(clean.contains("Visual select"));
        for hidden in [
            "Source / Rendered",
            "Clear selections",
            "Jump selection",
            "Remove selection",
        ] {
            assert!(!clean.contains(hidden), "{clean}");
        }
        press(&mut app, KeyCode::Esc);

        app.open_file(path.join("README.md"), FileLocation::default());
        for ch in ['v', 'v'] {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Char('?'));
        let selected = screen(&mut app);
        for visible in [
            "Source / Rendered",
            "Clear selections",
            "Remove selection",
            "Review queue (1)",
            "Send review & close",
        ] {
            assert!(selected.contains(visible), "{selected}");
        }
        assert!(!selected.contains("Jump selection"));
        press(&mut app, KeyCode::Esc);
        for ch in ['G', 'v', 'v', '?'] {
            press(&mut app, KeyCode::Char(ch));
        }
        assert!(screen(&mut app).contains("Jump selection"));
    }

    #[test]
    fn space_is_inert_and_single_keys_open_review_and_clear_ranges() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("code.rs"), "first\nsecond\nthird").unwrap();
        let mut app = refs_app("code.rs:2", root.path());

        press(&mut app, KeyCode::Char(' '));
        assert!(app.menu.is_none());
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tab, Tab::Files);
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);

        press(&mut app, KeyCode::Char('p'));
        assert!(screen(&mut app).contains("Review queue (1)"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char(' '));
        assert!(app.menu.is_none());
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);
        press(&mut app, KeyCode::Char('X'));
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 0);
    }

    #[test]
    fn direct_search_comment_citation_and_send_respect_input_focus() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("code.rs"), "code").unwrap();
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.pane_id = "w3:p7".into();
        press(&mut app, KeyCode::Char('3'));
        assert_eq!(app.tab, Tab::Files);

        press(&mut app, KeyCode::Char('/'));
        for ch in "code rs?".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert!(screen(&mut app).contains("/code rs?"));
        assert!(app.menu.is_none());
        press(&mut app, KeyCode::Esc);

        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 0);
        press(&mut app, KeyCode::Char('c'));
        for ch in "review this?".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert!(screen(&mut app).contains("review this?"));
        assert!(app.menu.is_none());
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('?'));
        assert!(screen(&mut app).contains("Send review & close"));
        let mut calls = 0;
        assert!(
            !app.handle_key_with(send_key('S', KeyModifiers::SHIFT), |pane, text| {
                calls += 1;
                assert_eq!(pane, "w3:p7");
                assert_eq!(text, "[code.rs]\nreview this?");
                Ok(())
            })
        );
        assert_eq!(calls, 1);
        assert!(app.menu.is_none());
    }

    #[test]
    fn sends_one_file_reference_as_paste_body() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("code.rs"), "code").unwrap();
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.pane_id = "w3:p7".into();
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('a'));

        let mut sent = false;
        assert!(
            !app.handle_key_with(send_key('S', KeyModifiers::SHIFT), |pane, text| {
                assert_eq!(pane, "w3:p7");
                assert_eq!(text.as_bytes(), b"[code.rs]");
                sent = true;
                Ok(())
            })
        );
        assert!(sent);
    }

    #[test]
    fn e_toggles_the_files_tree_and_preserves_review_state() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("code.rs"), "first\nsecond").unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('z'));
        assert!(screen(&mut app).contains("Files (1)"));

        press(&mut app, KeyCode::Enter);
        for key in [KeyCode::Char('z'), KeyCode::Enter] {
            press(&mut app, key);
            assert!(!screen(&mut app).contains("Files (1)"));
        }
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(&mut app).contains("Files (1)"));

        press(&mut app, KeyCode::Char('e'));
        assert!(!screen(&mut app).contains("Files (1)"));
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('v'));
        save_comment(&mut app, "Keep this review");
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(&mut app).contains("Files (1)"));
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);
        press(&mut app, KeyCode::Char('e'));
        let preview = screen(&mut app);
        assert!(!preview.contains("Files (1)"));
        assert!(preview.contains("Keep this review") && preview.contains("1 sel"));
    }

    #[test]
    fn e_leaves_the_tree_open_without_an_expandable_preview() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("folder")).unwrap();
        fs::write(root.path().join("folder/code.rs"), "").unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(&mut app).contains("Files (1)"));
        assert_eq!(app.files.as_ref().unwrap().expanded_preview_is_text(), None);
    }

    #[test]
    fn f_opens_tree_search_from_the_tree_and_an_expanded_preview() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("code.rs"), "code").unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.tab, Tab::Files);
        assert!(app.files.as_ref().unwrap().editing_search());
        press(&mut app, KeyCode::Char('c'));
        assert!(screen(&mut app).contains("/c "));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(
            app.files.as_ref().unwrap().expanded_preview_is_text(),
            Some(true)
        );

        press(&mut app, KeyCode::Char('f'));
        let files = app.files.as_ref().unwrap();
        assert_eq!(files.expanded_preview_is_text(), None);
        assert!(files.editing_search());
        press(&mut app, KeyCode::Char('o'));
        assert!(screen(&mut app).contains("/co "));
        press(&mut app, KeyCode::Esc);
        assert!(screen(&mut app).contains("/c "));
    }

    #[test]
    fn q_exits_main_views_expanded_previews_and_menu() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("code.rs"), "fn main() {}").unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(root.path())
                .args(["init", "-q"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.git_root = Some(root.path().to_owned());
        let quit = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
        assert!(!app.handle_key(quit));

        press(&mut app, KeyCode::Char('2'));
        assert!(!app.handle_key(quit));
        press(&mut app, KeyCode::Char('e'));
        assert!(!screen(&mut app).contains("Changes"));
        assert!(!app.handle_key(quit));
        for _ in 0..3 {
            press(&mut app, KeyCode::Esc);
            assert!(!screen(&mut app).contains("Changes"));
        }
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Esc);
        assert!(screen(&mut app).contains("Changes"));

        press(&mut app, KeyCode::Char('3'));
        assert!(!app.handle_key(quit));
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.files.as_ref().unwrap().expanded_preview_is_text(),
            Some(true)
        );
        assert!(!app.handle_key(quit));
        press(&mut app, KeyCode::Esc);
        assert!(!screen(&mut app).contains("Files (1)"));
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(&mut app).contains("Files (1)"));
        press(&mut app, KeyCode::Char('?'));
        press(&mut app, KeyCode::Esc);
        assert!(app.menu.is_none());
        press(&mut app, KeyCode::Char('?'));
        assert!(!app.handle_key(quit));
    }

    #[test]
    fn q_is_text_in_both_files_editors() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("query.rs"), "code").unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('q'));
        assert!(screen(&mut app).contains("/q "));
        press(&mut app, KeyCode::Esc);
        assert!(!app.files.as_ref().unwrap().editing_search());
        save_comment(&mut app, "q is text");
        assert!(screen(&mut app).contains("q is text"));
    }

    #[test]
    fn markdown_preview_shares_reviews_and_uses_source_rows_for_comments_and_send() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("README.md"),
            "# Title\n\n- First item\n- Second item\n\nAfter selection\n",
        )
        .unwrap();
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.pane_id = "w3:p7".into();
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Enter);
        let rendered = screen(&mut app);
        assert!(rendered.contains("• First item") && !rendered.contains("# Title"));
        assert!(
            rendered
                .lines()
                .last()
                .unwrap()
                .contains("MD  README.md · Ln 1/6")
        );

        for ch in ['j', 'j', 'v', 'j', 'v'] {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Char('c'));
        let editing = screen(&mut app);
        let rows: Vec<_> = editing.lines().collect();
        let last_item = rows
            .iter()
            .position(|line| line.contains("• Second item"))
            .unwrap();
        assert!(rows[last_item + 1].contains("Comment · [README.md:3-4]"));
        assert!(
            rows.iter()
                .position(|line| line.contains("After selection"))
                .unwrap()
                > last_item + 4
        );
        for ch in "Check these items".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Enter);
        let saved = screen(&mut app);
        assert!(saved.find("• Second item").unwrap() < saved.find("Check these items").unwrap());
        assert!(saved.find("Check these items").unwrap() < saved.find("After selection").unwrap());

        press(&mut app, KeyCode::Char('m'));
        let source = screen(&mut app);
        assert!(
            source.contains("# Title")
                && source.contains("- Second item")
                && source.contains("Check these items")
        );
        assert!(source.lines().last().unwrap().contains("Ln 4/6 · 1 sel"));
        press(&mut app, KeyCode::Char('?'));
        assert!(screen(&mut app).contains("Source / Rendered"));
        press(&mut app, KeyCode::Char('m'));
        let rendered = screen(&mut app);
        assert!(rendered.contains("• Second item") && rendered.contains("Check these items"));
        assert!(
            rendered
                .lines()
                .last()
                .unwrap()
                .contains("MD  README.md · Ln 4/6")
        );
        let mut sent = false;
        assert!(
            !app.handle_key_with(send_key('S', KeyModifiers::SHIFT), |pane, body| {
                assert_eq!(pane, "w3:p7");
                assert_eq!(body, "[README.md:3-4]\nCheck these items");
                sent = true;
                Ok(())
            })
        );
        assert!(sent);
    }

    #[test]
    fn refs_jump_selects_the_original_markdown_range_in_rendered_view() {
        let root = tempfile::tempdir().unwrap();
        let mut source = "intro\n".repeat(36);
        source.push_str("# Target heading\n- item one\n- item two\n- item three\n");
        fs::write(root.path().join("README.md"), source).unwrap();
        let mut app = refs_app("README.md:37-40", root.path());
        press(&mut app, KeyCode::Enter);
        let rendered = screen(&mut app);
        assert!(rendered.contains("Target heading") && !rendered.contains("# Target heading"));
        assert!(rendered.contains("Ln 37/40 · 1 sel"));
        press(&mut app, KeyCode::Char('c'));
        assert!(screen(&mut app).contains("Comment · [README.md:37-40]"));
    }

    #[test]
    fn context_menu_hides_and_restores_the_kitty_image() {
        let root = tempfile::tempdir().unwrap();
        image::DynamicImage::new_rgba8(4, 2)
            .save(root.path().join("pic.png"))
            .unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Enter);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        let mut bytes = Vec::new();
        let mut graphics = KittyOutput::new(&mut bytes);
        for key in [None, Some(KeyCode::Char('?')), Some(KeyCode::Esc)] {
            if let Some(key) = key {
                press(&mut app, key);
            }
            let mut area = None;
            terminal.draw(|frame| area = app.draw(frame)).unwrap();
            assert_eq!(area.is_none(), app.menu.is_some());
            graphics
                .show(
                    area.zip(app.picture())
                        .map(|(area, picture)| (picture, area)),
                )
                .unwrap();
        }
        drop(graphics);
        let commands = String::from_utf8(bytes).unwrap();
        let (first, second) = commands.split_once("\x1b_Ga=d,d=a,q=2\x1b\\").unwrap();
        assert!(first.contains("\x1b_Ga=T") && second.contains("\x1b_Ga=T"));
    }

    fn mouse_event(
        kind: crossterm::event::MouseEventKind,
        at: Position,
    ) -> (mouse::Action, Position) {
        mouse::Action::from_event(crossterm::event::MouseEvent {
            kind,
            column: at.x,
            row: at.y,
            modifiers: KeyModifiers::NONE,
        })
        .unwrap()
    }

    fn event_at(app: &mut App, kind: crossterm::event::MouseEventKind, at: Position) {
        let (action, at) = mouse_event(kind, at);
        assert!(app.handle_mouse(action, at, |_, _| panic!("unexpected review send")));
    }

    fn click(app: &mut App, at: Position) {
        event_at(
            app,
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            at,
        );
    }

    fn hit_text(app: &mut App, text: &str) -> Position {
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        let chars: Vec<_> = text.chars().map(|ch| ch.to_string()).collect();
        for (y, row) in terminal
            .backend()
            .buffer()
            .content()
            .chunks(100)
            .enumerate()
        {
            if let Some(x) = row.windows(chars.len()).position(|cells| {
                cells
                    .iter()
                    .zip(&chars)
                    .all(|(cell, ch)| cell.symbol() == ch)
            }) {
                return Position::new(x as u16, y as u16);
            }
        }
        panic!("missing {text:?} in {}", screen(app));
    }

    fn phone() -> Terminal<TestBackend> {
        Terminal::new(TestBackend::new(50, 32)).unwrap()
    }

    fn phone_draw(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(50)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn narrow_refs_bottom_sheet_wraps_targets_and_clicks_on_continuations() {
        let root = tempfile::tempdir().unwrap();
        let path = "long-directory-with-a-name-that-uses-more-than-one-row";
        fs::create_dir(root.path().join(path)).unwrap();
        fs::write(
            root.path().join(path).join("project-source.rs"),
            "first\nsecond",
        )
        .unwrap();
        let url = "https://example.test/a/long/url/with/parts/that/require/wrapping/for/mobile";
        let mut source = format!("{url}\r\nTOP-MARK\r\n{path}/project-source.rs:2");
        for index in 0..20 {
            source.push_str(&format!("\r\nhttps://extra.test/{index:02}"));
        }
        source.push_str("\x1b[12;1HTOP-MARK");
        let mut app = refs_app_with_height(&source, &root.path().canonicalize().unwrap(), 32);
        let mut terminal = phone();
        phone_draw(&mut app, &mut terminal);
        click(&mut app, Position::ORIGIN);
        press(&mut app, KeyCode::Char('v'));
        let screen = phone_draw(&mut app, &mut terminal);
        let (title_row, title) = screen
            .lines()
            .enumerate()
            .find(|(_, row)| row.contains("References"))
            .unwrap();
        assert_eq!(title_row, 14);
        assert!(title.starts_with(" References"));
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, title_row as u16)].bg, theme::PANEL);
        assert_eq!(buffer[(49, title_row as u16)].bg, theme::PANEL);
        assert_eq!(buffer[(0, 11)].symbol(), "T");
        assert!(screen.lines().last().unwrap().ends_with(" ? "));
        let cursor = app.refs.cursor();
        event_at(
            &mut app,
            crossterm::event::MouseEventKind::ScrollDown,
            Position::new(49, 29),
        );
        let scrolled = phone_draw(&mut app, &mut terminal);
        assert_ne!(scrolled, screen);
        assert_eq!(app.refs.cursor(), cursor);
        let continuation = (0..8)
            .find_map(|_| {
                let screen = phone_draw(&mut app, &mut terminal);
                let row = screen
                    .lines()
                    .enumerate()
                    .find(|(y, row)| *y > title_row && row.contains("project-source.rs:2"));
                if let Some((row, _)) = row {
                    Some(row as u16)
                } else {
                    event_at(
                        &mut app,
                        crossterm::event::MouseEventKind::ScrollDown,
                        Position::new(49, 29),
                    );
                    None
                }
            })
            .unwrap();
        let at = Position::new(49, continuation);
        click(&mut app, at);
        assert_eq!(app.tab, Tab::Refs);
        assert_eq!(app.refs.cursor().unwrap().y, 2);
        phone_draw(&mut app, &mut terminal);
        click(&mut app, at);
        assert_eq!(app.tab, Tab::Files);
        assert!(phone_draw(&mut app, &mut terminal).contains("second"));
    }

    #[test]
    fn narrow_files_use_a_full_width_tree_and_single_click_preview() {
        let root = tempfile::tempdir().unwrap();
        let path = "long-project-directory-containing-preview-fixtures";
        fs::create_dir(root.path().join(path)).unwrap();
        fs::write(root.path().join(path).join("files.rs"), "preview-body").unwrap();
        let mut app = refs_app("", root.path());
        let mut terminal = phone();
        press(&mut app, KeyCode::Char('3'));
        let tree = phone_draw(&mut app, &mut terminal);
        assert_eq!(terminal.backend().buffer()[(49, 3)].bg, theme::PANEL);
        assert!(!tree.contains("preview-body"));

        let file_row = tree
            .lines()
            .position(|line| line.contains("files.rs"))
            .unwrap() as u16;
        click(&mut app, Position::new(48, file_row));
        assert_eq!(
            app.files.as_ref().unwrap().expanded_preview_is_text(),
            Some(true)
        );
        let preview = phone_draw(&mut app, &mut terminal);
        assert!(preview.contains("preview-body"));
        let footer = preview.lines().last().unwrap();
        assert!(footer.contains('…') && footer.contains("files.rs") && footer.ends_with(" ? "));
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('v'));
        for _ in 0..2 {
            press(&mut app, KeyCode::Esc);
            assert!(!phone_draw(&mut app, &mut terminal).contains("Files (1)"));
            assert_eq!(app.files.as_ref().unwrap().queued_count(), 0);
        }
        press(&mut app, KeyCode::Char('e'));
        assert!(phone_draw(&mut app, &mut terminal).contains("Files (1)"));
        press(&mut app, KeyCode::Enter);
        assert!(phone_draw(&mut app, &mut terminal).contains("preview-body"));
        press(&mut app, KeyCode::Char('e'));
        assert!(phone_draw(&mut app, &mut terminal).contains("Files (1)"));
    }

    #[test]
    fn narrow_git_taps_elided_change_rows_and_restores_the_list() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(root.path())
                .args(["init", "-q"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let directory = root
            .path()
            .join("long-project-directory-with-a-more-descriptive-name");
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("b.rs"), "narrow-diff-contents").unwrap();
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.git_root = Some(root.path().to_owned());
        press(&mut app, KeyCode::Char('2'));
        let mut terminal = phone();
        let list = phone_draw(&mut app, &mut terminal);
        assert_eq!(terminal.backend().buffer()[(49, 3)].bg, theme::PANEL);
        assert!(!list.contains("narrow-diff-contents"));
        let row = list
            .lines()
            .position(|line| line.contains("/b.rs"))
            .unwrap();
        click(&mut app, Position::new(49, row as u16));
        let diff = phone_draw(&mut app, &mut terminal);
        assert!(
            diff.contains("narrow-diff-contents") && !diff.contains("Changes"),
            "{diff}"
        );
        press(&mut app, KeyCode::Esc);
        assert!(!phone_draw(&mut app, &mut terminal).contains("Changes"));
        press(&mut app, KeyCode::Char('e'));
        assert!(phone_draw(&mut app, &mut terminal).contains("Changes"));
        press(&mut app, KeyCode::Enter);
        assert!(phone_draw(&mut app, &mut terminal).contains("narrow-diff-contents"));
        press(&mut app, KeyCode::Char('z'));
        assert!(!phone_draw(&mut app, &mut terminal).contains("Changes"));
        press(&mut app, KeyCode::Char('e'));
        assert!(phone_draw(&mut app, &mut terminal).contains("Changes"));
        press(&mut app, KeyCode::Char('z'));
        assert!(phone_draw(&mut app, &mut terminal).contains("Changes"));
        press(&mut app, KeyCode::Char('e'));
        assert!(!phone_draw(&mut app, &mut terminal).contains("Changes"));
    }

    #[test]
    fn tab_labels_use_the_available_columns_in_the_header_and_hud() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("demo.rs"), "text").unwrap();
        let mut app = refs_app("", root.path());
        let labels = |app: &App, width| {
            app.tab_spans(width)
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        };
        assert_eq!(labels(&app, 24), " 1 Refs  2 Git  3 Files ");
        assert_eq!(labels(&app, 23), "1 Refs 2 Git 3 Files");
        assert_eq!(labels(&app, 20), "1 Refs 2 Git 3 Files");
        assert_eq!(labels(&app, 19), " 1R  2G  3F ");

        let mut terminal = Terminal::new(TestBackend::new(24, 16)).unwrap();
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        let hud: String = terminal.backend().buffer().content()[24 * 15..]
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert_eq!(hud.trim(), "1 Refs 2 Git 3 Files ?");
        click(
            &mut app,
            Position::new(hud.find("3 Files").unwrap() as u16, 15),
        );
        press(&mut app, KeyCode::Char('a'));
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        let header: String = terminal.backend().buffer().content()[..24]
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert_eq!(header, " 1 Refs  2 Git  3 Files ");
        press(&mut app, KeyCode::Char('1'));
        let mut terminal = phone();
        let hud = phone_draw(&mut app, &mut terminal);
        assert_eq!(
            hud.lines().last().unwrap().trim(),
            "1 Refs  2 Git  3 Files  Review 1  ?"
        );
    }

    #[test]
    fn narrow_chrome_keeps_touch_targets_and_modals_inside_the_viewport() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("demo.rs"), "text").unwrap();
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.agent = Some("a-very-long-agent-name-that-cannot-fit".into());
        app.overlay.capture.context.agent_status =
            Some("a-very-long-agent-status-that-cannot-fit".into());
        app.overlay.capture.context.git_branch =
            Some("a-very-long-git-branch-that-cannot-fit".into());
        let mut terminal = phone();
        let hud = phone_draw(&mut app, &mut terminal);
        let hud = hud.lines().last().unwrap();
        assert_eq!(hud.trim(), "1 Refs  2 Git  3 Files  ?");
        click(
            &mut app,
            Position::new(hud.find("3 Files").unwrap() as u16, 31),
        );
        assert_eq!(app.tab, Tab::Files);
        press(&mut app, KeyCode::Char('a'));
        let screen = phone_draw(&mut app, &mut terminal);
        let header = screen.lines().next().unwrap();
        assert!(header.starts_with(" 1 Refs  2 Git  3 Files  · a-very-long-git-branch"));
        assert!(header.ends_with('…'));
        click(&mut app, Position::new(9, 0));
        assert_eq!(app.tab, Tab::Git);
        phone_draw(&mut app, &mut terminal);
        click(&mut app, Position::new(16, 0));
        assert_eq!(app.tab, Tab::Files);
        phone_draw(&mut app, &mut terminal);
        assert!(screen.lines().last().unwrap().ends_with(" Review 1  ? "));
        click(&mut app, Position::new(47, 31));
        let menu = phone_draw(&mut app, &mut terminal);
        assert!(menu.contains("Send review & close") && menu.contains("Files · Tree"));
        let area = app.menu.as_ref().unwrap().area;
        assert!(area.x >= 1 && area.right() <= 49);
        let (row, line) = menu
            .lines()
            .enumerate()
            .find(|(_, row)| row.contains("Review queue (1)"))
            .unwrap();
        click(
            &mut app,
            Position::new(line.find("Review queue (1)").unwrap() as u16, row as u16),
        );
        assert!(app.menu.is_none() && app.review.is_some());
    }

    #[test]
    fn kitty_images_clear_when_resizing_to_a_narrow_list_or_returning_to_the_tree() {
        let root = tempfile::tempdir().unwrap();
        image::DynamicImage::new_rgba8(4, 2)
            .save(root.path().join("image.png"))
            .unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        let mut terminal = Terminal::new(TestBackend::new(76, 32)).unwrap();
        let mut bytes = Vec::new();
        let mut graphics = KittyOutput::new(&mut bytes);
        let mut draw = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
            let mut area = None;
            terminal.draw(|frame| area = app.draw(frame)).unwrap();
            graphics
                .show(
                    area.zip(app.picture())
                        .map(|(area, picture)| (picture, area)),
                )
                .unwrap();
            area
        };
        let split = draw(&mut app, &mut terminal).unwrap();
        assert!(split.x > 0);
        terminal.backend_mut().resize(50, 32);
        assert!(draw(&mut app, &mut terminal).is_none());
        press(&mut app, KeyCode::Enter);
        let expanded = draw(&mut app, &mut terminal).unwrap();
        assert!(expanded.x < split.x);
        press(&mut app, KeyCode::Esc);
        assert_eq!(draw(&mut app, &mut terminal), Some(expanded));
        press(&mut app, KeyCode::Char('e'));
        assert!(draw(&mut app, &mut terminal).is_none());
        drop(graphics);
        assert_eq!(
            String::from_utf8(bytes)
                .unwrap()
                .matches("\x1b_Ga=d,d=a,q=2\x1b\\")
                .count(),
            2
        );
    }

    #[test]
    fn mouse_switches_tabs_runs_menu_actions_and_opens_reviews() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("demo.rs"), "text").unwrap();
        let mut app = refs_app("", root.path());
        let at = hit_text(&mut app, "2 Git");
        click(&mut app, at);
        assert_eq!(app.tab, Tab::Git);
        let at = hit_text(&mut app, "3 Files");
        click(&mut app, at);
        assert_eq!(app.tab, Tab::Files);

        let at = hit_text(&mut app, "?");
        click(&mut app, at);
        assert!(app.menu.is_some());
        let at = hit_text(&mut app, "Find files");
        click(&mut app, at);
        assert!(app.menu.is_none() && app.files.as_ref().unwrap().editing_search());
        press(&mut app, KeyCode::Esc);

        let at = hit_text(&mut app, "?");
        click(&mut app, at);
        screen(&mut app);
        click(&mut app, Position::ORIGIN);
        assert!(app.menu.is_none());
        press(&mut app, KeyCode::Char('a'));
        let at = hit_text(&mut app, "Review 1");
        click(&mut app, at);
        assert!(screen(&mut app).contains("Review queue (1)"));
        press(&mut app, KeyCode::Esc);
        assert!(app.review.is_none());

        press(&mut app, KeyCode::Char('1'));
        let at = hit_text(&mut app, "Review 1");
        click(&mut app, at);
        assert!(screen(&mut app).contains("Review queue (1)"));
        click(&mut app, Position::ORIGIN);
        assert!(app.review.is_none());
        let at = hit_text(&mut app, "?");
        click(&mut app, at);
        assert!(app.menu.is_some());
    }

    #[test]
    fn review_queue_jumps_to_ranges_and_file_top_from_any_tab() {
        use crossterm::event::MouseEventKind;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nested/code.rs");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, "source\n".repeat(50)).unwrap();
        let mut app = refs_app("", root.path());
        app.open_file(path.clone(), FileLocation::default());
        press(&mut app, KeyCode::Char('a'));
        save_comment(&mut app, "whole file");
        app.open_file(
            path,
            FileLocation {
                row: Some(37),
                end_row: Some(40),
                col: None,
            },
        );
        save_comment(&mut app, "检查这个范围");
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('p'));
        let mut phone = Terminal::new(TestBackend::new(50, 12)).unwrap();
        let rendered = phone_draw(&mut app, &mut phone);
        let area = app.review.as_ref().unwrap().area;
        assert!(area.left() >= 1 && area.right() <= 49);
        assert_eq!(
            phone.backend().buffer()[(area.x, area.y + 1)].bg,
            theme::MODAL
        );
        assert!(rendered.contains("Review queue (2)") && rendered.contains("Enter jump"));
        assert!(
            rendered.find("[nested/code.rs]").unwrap()
                < rendered.find("[nested/code.rs:37-40]").unwrap()
        );
        assert!(rendered.contains("whole file"));
        assert!(
            rendered.replace(' ', "").contains("检查这个范围"),
            "{rendered}"
        );
        event_at(
            &mut app,
            MouseEventKind::ScrollDown,
            Position::new(area.x + 1, area.y + 1),
        );
        assert_eq!(app.review.as_ref().unwrap().selected, 1);
        press(&mut app, KeyCode::Enter);
        assert!(app.review.is_none());
        assert_eq!(app.tab, Tab::Files);
        assert!(screen(&mut app).contains("Ln 37/50 · 1 sel"));

        press(&mut app, KeyCode::Char('p'));
        screen(&mut app);
        let area = app.review.as_ref().unwrap().area;
        click(&mut app, Position::new(area.x + 1, area.y + 2));
        assert!(app.review.is_none());
        assert_eq!(app.tab, Tab::Files);
        let rendered = screen(&mut app);
        assert!(rendered.contains("Ln 1/50 · 1 sel"), "{rendered}");
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(&mut app).contains("● code.rs"));
    }

    #[test]
    fn review_queue_removes_exact_items_and_keeps_queue_on_send_error() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a.rs");
        let b = root.path().join("b.rs");
        fs::write(&a, "first\nsecond\nthird\nfourth").unwrap();
        fs::write(&b, "other").unwrap();
        let mut app = refs_app("", root.path());
        app.open_file(a.clone(), FileLocation::default());
        press(&mut app, KeyCode::Char('a'));
        save_comment(&mut app, "remove whole comment");
        app.open_file(
            a.clone(),
            FileLocation {
                row: Some(1),
                ..FileLocation::default()
            },
        );
        save_comment(&mut app, "remove range comment");
        app.open_file(
            a,
            FileLocation {
                row: Some(3),
                ..FileLocation::default()
            },
        );
        app.open_file(
            b,
            FileLocation {
                row: Some(1),
                ..FileLocation::default()
            },
        );
        save_comment(&mut app, "remove active comment");

        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('x')); // Inactive file's first range.
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Char('d')); // Whole-file item, including its citation.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('x')); // Active preview's range.
        let rendered = screen(&mut app);
        assert!(rendered.contains("Review queue (1)") && rendered.contains("[a.rs:3]"));
        assert!(rendered.contains("citation") && !rendered.contains("remove active comment"));
        assert!(
            app.handle_key_with(send_key('s', KeyModifiers::CONTROL), |_, text| {
                assert_eq!(text, "[a.rs:3]");
                Err("test failure".into())
            })
        );
        assert!(app.review.is_some());
        assert!(screen(&mut app).contains("Could not insert review: test failure"));
        assert!(
            !app.handle_key_with(send_key('s', KeyModifiers::CONTROL), |_, text| {
                assert_eq!(text, "[a.rs:3]");
                Ok(())
            })
        );
        press(&mut app, KeyCode::Char('d'));
        assert!(app.review.is_none());
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 0);
    }

    #[test]
    fn review_queue_hides_and_restores_a_kitty_image() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("pic.png");
        image::DynamicImage::new_rgba8(4, 2).save(&image).unwrap();
        let mut app = refs_app("", root.path());
        app.open_file(image, FileLocation::default());
        press(&mut app, KeyCode::Char('a'));
        let mut terminal = Terminal::new(TestBackend::new(50, 18)).unwrap();
        let mut bytes = Vec::new();
        let mut graphics = KittyOutput::new(&mut bytes);
        for stage in 0..3 {
            if stage == 1 {
                press(&mut app, KeyCode::Char('p'));
            } else if stage == 2 {
                press(&mut app, KeyCode::Esc);
            }
            let mut area = None;
            terminal.draw(|frame| area = app.draw(frame)).unwrap();
            assert_eq!(area.is_none(), stage == 1);
            graphics
                .show(
                    area.zip(app.picture())
                        .map(|(area, picture)| (picture, area)),
                )
                .unwrap();
        }
        drop(graphics);
        let commands = String::from_utf8(bytes).unwrap();
        let (before, after) = commands.split_once("\x1b_Ga=d,d=a,q=2\x1b\\").unwrap();
        assert!(before.contains("\x1b_Ga=T") && after.contains("\x1b_Ga=T"));
    }

    #[test]
    fn mouse_refs_selects_snapshot_and_drawer_links_and_ignores_the_tooltip() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("first.rs"), "first").unwrap();
        fs::write(root.path().join("other.rs"), "second").unwrap();
        let mut app = refs_app(
            "first.rs:1\x1b[8;4Hother.rs:1",
            &root.path().canonicalize().unwrap(),
        );
        screen(&mut app);
        press(&mut app, KeyCode::BackTab);
        screen(&mut app);
        click(&mut app, Position::new(90, 0));
        assert_eq!(app.refs.cursor(), Some(Position::ORIGIN));
        screen(&mut app);
        let at = Position::new(5, 7);
        click(&mut app, at);
        assert_eq!(app.tab, Tab::Refs);
        assert_eq!(app.refs.cursor(), Some(Position::new(3, 7)));
        screen(&mut app);
        click(&mut app, at);
        assert_eq!(app.tab, Tab::Files);
        assert!(screen(&mut app).contains("other.rs:1"));

        press(&mut app, KeyCode::Char('1'));
        let at = hit_text(&mut app, "other.rs:1");
        click(&mut app, Position::new(at.x, at.y + 1));
        assert_eq!(app.tab, Tab::Refs);
        assert_eq!(app.refs.cursor(), Some(Position::new(3, 7)));
        press(&mut app, KeyCode::Char('v'));
        let found = screen(&mut app);
        let row = found
            .lines()
            .enumerate()
            .find(|(_, line)| {
                line.contains("▎ first.rs:1")
                    || line
                        .get(60..)
                        .is_some_and(|drawer| drawer.contains("first.rs:1"))
            })
            .unwrap_or_else(|| panic!("missing drawer row in {found}"))
            .0;
        let at = Position::new(90, row as u16);
        click(&mut app, at);
        assert_eq!(app.tab, Tab::Refs);
        assert_eq!(app.refs.cursor(), Some(Position::ORIGIN));
        screen(&mut app);
        click(&mut app, at);
        assert_eq!(app.tab, Tab::Files);
        assert!(screen(&mut app).contains("first.rs:1"));
    }

    #[test]
    fn mouse_git_selects_changes_and_scrolls_the_current_diff_by_three_rows() {
        use crossterm::event::MouseEventKind;
        let root = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(root.path())
                .args(["init", "-q"])
                .output()
                .unwrap()
                .status
                .success()
        );
        fs::write(root.path().join("first.rs"), "first patch").unwrap();
        let patch: String = (1..50).map(|i| format!("patch-line-{i:02}\n")).collect();
        fs::write(root.path().join("second.rs"), patch).unwrap();
        let mut app = refs_app("", root.path());
        app.overlay.capture.context.git_root = Some(root.path().to_owned());
        press(&mut app, KeyCode::Char('2'));
        let at = hit_text(&mut app, "second.rs");
        click(&mut app, at);
        let at = hit_text(&mut app, "patch-line-01");
        event_at(&mut app, MouseEventKind::ScrollDown, at);
        let changed = screen(&mut app);
        assert!(!changed.contains("patch-line-01") && changed.contains("patch-line-04"));
        let at = hit_text(&mut app, "patch-line-04");
        click(&mut app, at);
        assert!(!screen(&mut app).contains("Changes"));
        let at = hit_text(&mut app, "patch-line-04");
        event_at(&mut app, MouseEventKind::ScrollUp, at);
        assert!(screen(&mut app).contains("patch-line-01"));
    }

    #[test]
    fn git_opens_files_at_the_clicked_diff_rows() {
        use crossterm::event::{MouseButton, MouseEventKind};

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("code.rs");
        let source = (1..=20)
            .map(|line| format!("// line {line}\n"))
            .collect::<String>();
        fs::write(&path, &source).unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "code.rs"][..],
            &[
                "-c",
                "user.name=Herdr Lens",
                "-c",
                "user.email=herdr-lens@example.org",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "initial",
            ][..],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(root.path())
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        fs::write(&path, source.replace("// line 12\n", "// changed line\n")).unwrap();

        for (text, row, open) in [
            ("diff --git", 1, Some(KeyCode::Enter)),
            ("@@ -9,", 9, Some(KeyCode::Char('o'))),
            (" // line 10", 10, Some(KeyCode::Enter)),
            ("-// line 12", 12, Some(KeyCode::Char('o'))),
            ("+// changed line", 12, None),
        ] {
            let mut app = refs_app("", root.path());
            app.overlay.capture.context.git_root = Some(root.path().to_owned());
            press(&mut app, KeyCode::Char('2'));
            press(&mut app, KeyCode::Enter);
            let at = hit_text(&mut app, text);
            click(&mut app, at);
            assert_eq!(app.tab, Tab::Git);
            if let Some(key) = open {
                press(&mut app, key);
            } else {
                event_at(&mut app, MouseEventKind::Up(MouseButton::Left), at);
                click(&mut app, at);
                event_at(&mut app, MouseEventKind::Up(MouseButton::Left), at);
            }
            assert_eq!(app.tab, Tab::Files);
            let preview = screen(&mut app);
            assert!(preview.contains(&format!("code.rs:{row}")), "{preview}");
            assert!(
                preview.contains(&format!("Ln {row}/20 · 1 sel")),
                "{preview}"
            );
        }
    }

    #[test]
    fn mouse_files_tree_scroll_preview_drag_and_saved_comment() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("folder")).unwrap();
        fs::write(root.path().join("folder/a.rs"), "child").unwrap();
        let text: String = (1..=50).map(|i| format!("row-{i:02}\n")).collect();
        fs::write(root.path().join("file.txt"), text).unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        let at = hit_text(&mut app, "folder");
        click(&mut app, at);
        assert!(!screen(&mut app).contains("a.rs"));
        let at = hit_text(&mut app, "folder");
        click(&mut app, at);
        assert!(screen(&mut app).contains("a.rs"));

        let at = hit_text(&mut app, "file.txt");
        click(&mut app, at);
        assert!(screen(&mut app).contains("row-01"));
        click(&mut app, at);
        assert!(!screen(&mut app).contains("Files (2)"));

        let at = hit_text(&mut app, "row-01");
        event_at(&mut app, MouseEventKind::ScrollDown, at);
        let scrolled = screen(&mut app);
        assert!(!scrolled.contains("row-01") && scrolled.contains("row-04"));
        let at = hit_text(&mut app, "row-06");
        click(&mut app, at);
        assert!(screen(&mut app).contains("Ln 6/50"));
        let end = hit_text(&mut app, "row-08");
        event_at(&mut app, MouseEventKind::Drag(MouseButton::Left), end);
        assert!(screen(&mut app).contains("VISUAL"));
        event_at(&mut app, MouseEventKind::Up(MouseButton::Left), end);
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);
        save_comment(&mut app, "Review by mouse");
        let at = hit_text(&mut app, "Review by mouse");
        click(&mut app, at);
        assert!(app.files.as_ref().unwrap().editing_comment());
        assert!(screen(&mut app).contains("Comment · [file.txt:6-8]"));
    }

    #[test]
    fn mouse_wheel_scrolls_files_and_refs_lists_without_changing_selection() {
        use crossterm::event::MouseEventKind;
        let root = tempfile::tempdir().unwrap();
        for i in 0..26 {
            fs::write(root.path().join(format!("file-{i:02}.rs")), "").unwrap();
        }
        // Several references per terminal row, so the drawer needs scrolling.
        let source = (0..10)
            .map(|i| {
                format!(
                    "file-{i:02}.rs:1 file-{:02}.rs:1 file-{:02}.rs:1",
                    i + 10,
                    i + 16
                )
            })
            .collect::<Vec<_>>()
            .join("\r\n");
        let mut app = refs_app(&source, &root.path().canonicalize().unwrap());
        screen(&mut app);
        click(&mut app, Position::ORIGIN);
        press(&mut app, KeyCode::Char('v'));
        screen(&mut app);
        let cursor = app.refs.cursor();
        event_at(&mut app, MouseEventKind::ScrollDown, Position::new(93, 5));
        let drawer = screen(&mut app);
        assert!(
            drawer.lines().skip(1).take(7).any(|line| {
                line.chars()
                    .skip(60)
                    .collect::<String>()
                    .contains("file-03.rs")
            }),
            "{drawer}"
        );
        assert_eq!(app.refs.cursor(), cursor);

        press(&mut app, KeyCode::Char('3'));
        screen(&mut app);
        event_at(&mut app, MouseEventKind::ScrollDown, Position::new(10, 2));
        let tree = screen(&mut app);
        assert!(tree.lines().nth(2).unwrap().contains("file-03.rs"));
        assert!(tree.lines().last().unwrap().contains("file-00.rs"));
    }

    #[test]
    fn mouse_drag_in_split_markdown_uses_source_lines() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("demo.md"),
            "# Title\n\n- First item\n- Second item\n",
        )
        .unwrap();
        let mut app = refs_app("", root.path());
        press(&mut app, KeyCode::Char('3'));
        let first = hit_text(&mut app, "First item");
        click(&mut app, first);
        let end = hit_text(&mut app, "Second item");
        event_at(&mut app, MouseEventKind::Drag(MouseButton::Left), end);
        screen(&mut app);
        event_at(&mut app, MouseEventKind::Up(MouseButton::Left), end);
        assert_eq!(app.files.as_ref().unwrap().queued_count(), 1);
        press(&mut app, KeyCode::Char('p'));
        assert!(screen(&mut app).contains("[demo.md:3-4]"));
        assert!(
            !app.handle_key_with(send_key('S', KeyModifiers::SHIFT), |_, text| {
                assert_eq!(text, "[demo.md:3-4]");
                Ok(())
            })
        );
    }

    #[test]
    fn refs_first_draw_selects_the_center_and_uses_the_actual_viewport() {
        let root = tempfile::tempdir().unwrap();
        let source =
            "\x1b[2;41Hhttps://top.test\x1b[11;41Hhttps://mid.test\x1b[20;41Hhttps://end.test";
        let mut app = refs_app_with_height(source, root.path(), 24);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        assert_eq!(app.refs.cursor(), Some(Position::new(40, 10)));
        assert_eq!(terminal.backend().buffer()[(40, 10)].bg, theme::SELECTED);

        let mut clipped = refs_app_with_height(source, root.path(), 24);
        let mut terminal = Terminal::new(TestBackend::new(50, 4)).unwrap();
        terminal
            .draw(|frame| {
                clipped.draw(frame);
            })
            .unwrap();
        assert_eq!(clipped.refs.cursor(), Some(Position::new(40, 1)));

        let mut offscreen = refs_app_with_height(source, root.path(), 24);
        let mut terminal = Terminal::new(TestBackend::new(35, 4)).unwrap();
        terminal
            .draw(|frame| {
                offscreen.draw(frame);
            })
            .unwrap();
        assert_eq!(offscreen.refs.cursor(), Some(Position::new(40, 1)));
    }

    #[test]
    fn refs_empty_capsule_waits_for_osc8_and_hides_behind_the_drawer() {
        let root = tempfile::tempdir().unwrap();
        let mut app = refs_app_with_height("ordinary output", root.path(), 20);
        app.overlay.enrich_osc8 = true;
        let pending = screen(&mut app);
        assert!(!pending.contains("No links or paths"));
        assert_eq!(app.refs.cursor(), None);

        app.enrich_osc8(parse_frame(240, 20, "ordinary output").unwrap(), false);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let expected = " No links or paths found in visible pane ";
        let start = (100 - expected.width()) / 2;
        let capsule = &buffer.content()[1000 + start..1000 + start + expected.width()];
        assert_eq!(
            capsule.iter().map(|cell| cell.symbol()).collect::<String>(),
            expected
        );
        assert!(capsule.iter().all(|cell| cell.bg == theme::MODAL));
        assert_eq!(buffer[(start as u16 - 1, 10)].bg, Color::Reset);

        press(&mut app, KeyCode::Char('v'));
        assert!(!screen(&mut app).contains("No links or paths"));
        press(&mut app, KeyCode::Char('v'));
        assert!(screen(&mut app).contains(expected));
    }

    #[test]
    fn osc8_enrichment_recenters_an_idle_view_with_existing_references() {
        let root = tempfile::tempdir().unwrap();
        let source = "\x1b[2;41Hhttps://top.test\x1b[20;41Hhttps://end.test";
        let mut app = refs_app_with_height(source, root.path(), 20);
        app.overlay.enrich_osc8 = true;
        screen(&mut app);
        assert_eq!(app.refs.cursor(), Some(Position::new(40, 1)));

        let enhanced = format!("{source}\x1b[11;49H\x1b]8;;https://mid.test\x07LINK\x1b]8;;\x07");
        app.enrich_osc8(parse_frame(240, 20, &enhanced).unwrap(), false);
        screen(&mut app);
        assert_eq!(app.refs.cursor(), Some(Position::new(48, 10)));

        press(&mut app, KeyCode::Tab);
        assert_eq!(app.refs.cursor(), Some(Position::new(40, 19)));
        app.enrich_osc8(parse_frame(240, 20, &enhanced).unwrap(), true);
        screen(&mut app);
        assert_eq!(app.refs.cursor(), Some(Position::new(40, 19)));
    }

    #[test]
    fn osc8_enrichment_selects_the_first_reference_or_preserves_selection() {
        let root = tempfile::tempdir().unwrap();
        let full = || {
            parse_frame(
                240,
                10,
                "\x1b[1;1HTOP\x1b[3;5H\x1b]8;;https://test.example\x07LABEL\x1b]8;;\x07",
            )
            .unwrap()
        };
        let mut idle = refs_app("TOP\r\n\r\n    LABEL", root.path());
        assert_eq!(idle.refs.cursor(), None);
        idle.enrich_osc8(full(), false);
        assert_eq!(idle.refs.cursor(), Some(Position::new(4, 2)));
        assert_eq!(
            idle.overlay.capture.snapshot.url(4, 2),
            Some("https://test.example")
        );

        let mut active = refs_app("TOP\r\n\r\n    LABEL", root.path());
        for key in [
            KeyCode::Right,
            KeyCode::Down,
            KeyCode::Char('v'),
            KeyCode::Char('?'),
        ] {
            press(&mut active, key);
        }
        active.enrich_osc8(full(), true);
        assert_eq!(active.refs.cursor(), Some(Position::new(4, 2)));
        assert!(active.menu.is_some());
        press(&mut active, KeyCode::Esc);
        assert!(screen(&mut active).contains("References"));

        press(&mut active, KeyCode::Char('3'));
        active.enrich_osc8(full(), true);
        assert_eq!(active.tab, Tab::Files);
        assert_eq!(active.refs.cursor(), Some(Position::new(4, 2)));

        let mut selected = refs_app(
            "https://first.example\r\n\r\n    https://test.example",
            root.path(),
        );
        press(&mut selected, KeyCode::Tab);
        assert_eq!(selected.refs.cursor(), Some(Position::new(4, 2)));
        let earlier_link = parse_frame(
            240,
            10,
            "\x1b]8;;https://another.example\x07Earlier\x1b]8;;\x07\x1b[2;1Hhttps://first.example\x1b[4;6Hhttps://test.example",
        ).unwrap();
        selected.enrich_osc8(earlier_link, true);
        assert_eq!(selected.refs.cursor(), Some(Position::new(5, 3)));
    }

    #[test]
    fn refs_draws_at_original_coordinates_with_and_without_the_drawer() {
        let snapshot = parse_frame(
            90, 12,
            "\x1b[38;2;20;60;90;48;5;17mTOP\x1b[0m\x1b[4;8Hhttps://test.example\x1b[9;12HMIDDLE\x1b[12;4HBOTTOM",
        ).unwrap();
        let mut app = App::new(Overlay {
            binary: "herdr".into(),
            capture: PaneCapture {
                context: SessionContext::default(),
                snapshot,
            },
            tab: Tab::Refs,
            enrich_osc8: false,
        });
        let mut terminal = Terminal::new(TestBackend::new(90, 12)).unwrap();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for drawer in [false, true] {
            if drawer {
                app.refs.handle_key(key(KeyCode::Char('v')));
            }
            terminal
                .draw(|frame| {
                    app.draw(frame);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let top = &buffer[(0, 0)];
            assert_eq!(top.symbol(), "T");
            assert_eq!(top.fg, Color::Rgb(24, 40, 59));
            assert_eq!(top.bg, theme::PANEL);
            assert!(top.modifier.contains(Modifier::DIM));
            assert_eq!(buffer[(11, 8)].symbol(), "M");
            assert_eq!(buffer[(3, 11)].symbol(), "B");
            assert_eq!(buffer[(7, 3)].symbol(), "h");
            assert_eq!(buffer[(7, 3)].fg, theme::CYAN);
            assert_eq!(buffer[(8, 3)].bg, theme::SELECTED);
            assert_eq!(buffer[(89, 0)].bg, theme::BAR);
            assert_eq!(
                buffer[(89, 6)].bg,
                if drawer { theme::PANEL } else { Color::Reset }
            );
        }
        app.refs.handle_key(key(KeyCode::Up));
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(89, 0)].bg, theme::BAR);
        assert_eq!(terminal.backend().buffer()[(0, 0)].symbol(), "T");
    }
}

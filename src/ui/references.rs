use std::{
    env,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    buffer::CellWidth,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, List, ListItem, ListState, Padding, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    PaneCapture, Result, copy_target,
    refs::{self, FileLocation, Kind, Reference, Target},
    snapshot::Snapshot,
};

use super::{
    display_text,
    mouse::{self, ListHit},
    theme,
};

pub(super) enum Action {
    None,
    Notice(String),
    OpenFile {
        path: PathBuf,
        location: FileLocation,
    },
}

#[derive(Default)]
struct Tooltip {
    area: Rect,
    tooltip_open: Option<Rect>,
    tooltip_copy: Option<Rect>,
}

pub struct References {
    occurrences: Vec<Reference>,
    entries: Vec<(usize, usize)>,
    list: ListState,
    selected: Option<usize>,
    show_list: bool,
    list_focused: bool,
    browser_access: BrowserAccess,
    snapshot_area: Rect,
    drawer_area: Rect,
    tooltip: Tooltip,
    list_hit: ListHit,
    drawer_rows: Vec<Option<usize>>,
    drawer_state: ListState,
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
            selected: None,
            show_list: false,
            list_focused: false,
            snapshot_area: Rect::default(),
            drawer_area: Rect::default(),
            tooltip: Tooltip::default(),
            list_hit: ListHit::default(),
            drawer_rows: Vec::new(),
            drawer_state: ListState::default(),
            browser_access: browser_access(cfg!(target_os = "macos"), |name| env::var_os(name)),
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

    pub fn enrich(&mut self, capture: &PaneCapture, interacted: bool) {
        let mut next = Self::new(capture);
        next.show_list = self.show_list;
        next.list_focused = self.list_focused;
        next.browser_access = self.browser_access;
        if let Some(previous) = self.current() {
            let index = next
                .occurrences
                .iter()
                .enumerate()
                .filter(|(_, reference)| reference.target == previous.target)
                .min_by_key(|(_, reference)| {
                    (
                        reference.y.abs_diff(previous.y),
                        reference.columns.start.abs_diff(previous.columns.start),
                    )
                })
                .map(|(index, _)| index)
                .or_else(|| next.reference_at(Position::new(previous.columns.start, previous.y)));
            if let Some(index) = index {
                next.jump_to(index);
            }
        }
        if interacted {
            next.list_hit = std::mem::take(&mut self.list_hit);
            next.drawer_state = self.drawer_state;
        }
        *self = next;
    }

    pub fn cursor(&self) -> Option<Position> {
        self.current()
            .map(|reference| Position::new(reference.columns.start, reference.y))
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Char('v') => {
                self.show_list = !self.show_list;
                if !self.show_list {
                    self.list_focused = false;
                }
            }
            KeyCode::Char('f') if self.show_list => self.list_focused = !self.list_focused,
            KeyCode::Tab => self.navigate(key.modifiers.contains(KeyModifiers::SHIFT)),
            KeyCode::BackTab | KeyCode::Up | KeyCode::Left | KeyCode::Char('k' | 'h') => {
                self.navigate(true);
            }
            KeyCode::Down | KeyCode::Right | KeyCode::Char('j' | 'l') => self.navigate(false),
            KeyCode::Char('y') | KeyCode::Enter if key.kind == KeyEventKind::Press => {
                if self.current().is_none() {
                    return Action::Notice("No references in the snapshot.".into());
                }
                if key.code == KeyCode::Char('y') {
                    return self.copy_current(io::stdout().lock());
                }
                return self.open_current();
            }
            _ => {}
        }
        Action::None
    }

    fn open_current(&self) -> Action {
        match self.current().map(|reference| reference.target.clone()) {
            Some(Target::Url(url)) => {
                Action::Notice(activate_url(&url, self.browser_access, open_url))
            }
            Some(Target::File { path, location }) => Action::OpenFile { path, location },
            None => Action::None,
        }
    }

    fn copy_current(&self, output: impl io::Write) -> Action {
        let Some(reference) = self.current() else {
            return Action::None;
        };
        Action::Notice(match copy_target(reference.target.to_string(), output) {
            Ok(()) => "Sent target to terminal clipboard.".into(),
            Err(error) => format!("Copy failed: {error}"),
        })
    }

    fn can_open(&self, target: &Target) -> bool {
        match target {
            Target::Url(url) => is_http_url(url) && self.browser_access == BrowserAccess::Allowed,
            Target::File { .. } => true,
        }
    }

    pub(super) fn tooltip_contains(&self, at: Position) -> bool {
        self.tooltip.area.contains(at)
    }

    pub fn mouse(&mut self, action: mouse::Action, at: Position) -> Action {
        self.mouse_with_output(action, at, io::stdout())
    }

    fn mouse_with_output(
        &mut self,
        action: mouse::Action,
        at: Position,
        output: impl io::Write,
    ) -> Action {
        if action == mouse::Action::Click && self.tooltip_contains(at) {
            if self
                .tooltip
                .tooltip_copy
                .is_some_and(|area| area.contains(at))
            {
                return self.copy_current(output);
            }
            if self
                .tooltip
                .tooltip_open
                .is_some_and(|area| area.contains(at))
            {
                return self.open_current();
            }
            return Action::None;
        }
        if self.drawer_area.contains(at) {
            match action {
                mouse::Action::Scroll(delta) => {
                    self.list_hit.scroll(delta, self.drawer_rows.len());
                }
                mouse::Action::Click => {
                    if let Some(row) = self.list_hit.row(at)
                        && let Some(Some(entry)) = self.drawer_rows.get(row).copied()
                    {
                        if self.list.selected() == Some(self.entries[entry].1) {
                            return self.open_current();
                        }
                        self.list_focused = true;
                        let viewport = std::mem::take(&mut self.list_hit);
                        self.jump_to(self.entries[entry].0);
                        self.list_hit = viewport;
                    }
                }
                _ => {}
            }
        } else if action == mouse::Action::Click && self.snapshot_area.contains(at) {
            self.list_focused = false;
            let at = Position::new(at.x - self.snapshot_area.x, at.y - self.snapshot_area.y);
            if let Some(index) = self.reference_at(at) {
                if self.selected == Some(index) {
                    return self.open_current();
                }
                self.jump_to(index);
            }
        }
        Action::None
    }

    fn reference_at(&self, at: Position) -> Option<usize> {
        let index = self
            .occurrences
            .partition_point(|reference| (reference.y, reference.columns.start) <= (at.y, at.x))
            .checked_sub(1)?;
        let reference = &self.occurrences[index];
        (reference.y == at.y && reference.columns.contains(&at.x)).then_some(index)
    }

    fn current(&self) -> Option<&Reference> {
        self.selected.and_then(|index| self.occurrences.get(index))
    }

    fn sync_list(&mut self) {
        self.list_hit.follow();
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
        self.selected = Some(index);
        self.sync_list();
    }

    fn navigate(&mut self, backward: bool) {
        if self.list_focused {
            self.step_list(backward);
        } else if let Some(index) = self.selected {
            let len = self.occurrences.len();
            self.jump_to(if backward {
                index.checked_sub(1).unwrap_or(len - 1)
            } else {
                (index + 1) % len
            });
        }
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

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, capture: &PaneCapture, hud_y: u16) {
        self.draw_snapshot(frame, area, &capture.snapshot);
        let (width, height) = capture.snapshot.size();
        self.snapshot_area = Rect::new(
            area.x,
            area.y,
            area.width.min(width),
            area.height.min(height),
        );
        self.drawer_area = Rect::default();
        let mut tooltip_area = area;
        if self.show_list && !area.is_empty() {
            let narrow = area.width < theme::NARROW_WIDTH;
            // Reserve both possible HUD rows so the drawer stays put after a click.
            let available = area.height.saturating_sub(2);
            let drawer = if narrow {
                let height = ((u32::from(area.height) * 55 / 100) as u16)
                    .max(6)
                    .min(available);
                Rect::new(
                    area.x,
                    area.bottom().saturating_sub(height + 1),
                    area.width,
                    height,
                )
            } else {
                let width = ((u32::from(area.width) * 2 / 5) as u16)
                    .max(22)
                    .min(area.width);
                Rect::new(area.right() - width, area.y + 1, width, available)
            };
            let base = capture
                .context
                .working_dir()
                .or(capture.context.git_root.as_deref());
            self.drawer_area = drawer;
            self.draw_list(frame, drawer, base, narrow);
            if narrow && !drawer.is_empty() {
                tooltip_area.height = drawer.y.saturating_sub(area.y);
            } else if drawer.x.saturating_sub(area.x) >= 18 {
                tooltip_area.width = drawer.x - area.x;
            }
        }
        self.tooltip = self.draw_tooltip(frame, tooltip_area, hud_y);
    }

    pub fn drawer_contains(&self, at: Position) -> bool {
        self.drawer_area.contains(at)
    }

    fn draw_snapshot(&self, frame: &mut Frame, area: Rect, snapshot: &Snapshot) {
        let (width, height) = snapshot.size();
        let selected = self.current();
        let mut references = self.occurrences.iter().peekable();
        let buffer = frame.buffer_mut();
        for y in 0..area.height.min(height) {
            for x in 0..area.width.min(width) {
                let cell = snapshot.cell(x, y);
                if cell.continuation {
                    continue;
                }
                let symbol = if cell.text.is_empty() {
                    " "
                } else {
                    &cell.text
                };
                let size = symbol.cell_width();
                if size > area.width - x {
                    continue;
                }
                while references
                    .peek()
                    .is_some_and(|reference| (reference.y, reference.columns.end) <= (y, x))
                {
                    references.next();
                }
                let original = snapshot.style(cell);
                let reference = references
                    .peek()
                    .filter(|reference| reference.y == y && reference.columns.contains(&x));
                let style = if let Some(reference) = reference {
                    let background =
                        if selected.is_some_and(|selected| std::ptr::eq(selected, *reference)) {
                            theme::SELECTED
                        } else {
                            theme::BASE
                        };
                    original
                        .fg(reference_color(reference.target.kind()))
                        .bg(background)
                        .remove_modifier(Modifier::DIM | Modifier::REVERSED | Modifier::HIDDEN)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                } else {
                    dim_style(original)
                };
                buffer[(area.x + x, area.y + y)]
                    .set_symbol(symbol)
                    .set_style(style);
                for offset in 1..size {
                    let tail = &mut buffer[(area.x + x + offset, area.y + y)];
                    tail.reset();
                    tail.set_style(style);
                }
            }
        }
    }

    fn draw_tooltip(&self, frame: &mut Frame, area: Rect, hud_y: u16) -> Tooltip {
        let Some(reference) = self.current() else {
            return Tooltip::default();
        };
        if area.width < 8 || area.height < 3 || reference.y >= area.height {
            return Tooltip::default();
        }
        let anchor = area.y + reference.y.min(area.height - 1);
        let first = if (area.y..anchor).contains(&hud_y) {
            hud_y + 1
        } else {
            area.y
        };
        let last = if (anchor + 1..area.bottom()).contains(&hud_y) {
            hud_y
        } else {
            area.bottom()
        };
        let room_above = anchor - first;
        let room_below = last - anchor - 1;
        let room = room_above.max(room_below);
        if room < 3 {
            return Tooltip::default();
        }
        let target = display_text(&reference.target.to_string());
        let can_open = self.can_open(&reference.target);
        let open = "Enter open";
        let separator = " · ";
        let copy = "y copy";
        let copy_offset = if can_open {
            open.width() + separator.width()
        } else {
            0
        };
        let hint_width = copy_offset + copy.width();
        let width = (target.width().max(hint_width) + 4)
            .min(usize::from(area.width))
            .min(76);
        let show_hint = room > 3 && hint_width <= width - 4;
        let mut lines: Vec<_> = theme::wrap_text(
            &target,
            width - 4,
            usize::from(room - 2 - u16::from(show_hint)),
        )
        .into_iter()
        .map(|text| Line::styled(text, Style::new().fg(theme::TEXT)))
        .collect();
        if show_hint {
            let style = Style::new().fg(theme::BLUE);
            let mut actions = Vec::new();
            if can_open {
                actions.extend([Span::styled(open, style), Span::styled(separator, style)]);
            }
            actions.push(Span::styled(copy, style));
            lines.push(Line::from(actions));
        }
        let height = lines.len() as u16 + 2;
        let x =
            (area.x + reference.columns.start.min(area.width - 1)).min(area.right() - width as u16);
        let y = if room_below >= height {
            anchor + 1
        } else {
            anchor - height
        };
        let bubble = Rect::new(x, y, width as u16, height);
        theme::paint(frame, bubble, theme::PANEL);
        let border = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(reference_color(reference.target.kind())))
            .padding(Padding::horizontal(1));
        let inner = border.inner(bubble);
        let hint_y = inner.bottom() - 1;
        frame.render_widget(Paragraph::new(lines).block(border), bubble);
        Tooltip {
            area: bubble,
            tooltip_open: (show_hint && can_open)
                .then(|| Rect::new(inner.x, hint_y, open.width() as u16, 1)),
            tooltip_copy: show_hint
                .then(|| Rect::new(inner.x + copy_offset as u16, hint_y, copy.width() as u16, 1)),
        }
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect, base: Option<&Path>, wrap: bool) {
        let title = if self.list_focused {
            "References  ·  f snapshot"
        } else {
            "References  ·  f focus"
        };
        let drawer = area;
        let area = theme::section(frame, drawer, title, theme::PANEL);
        let mut items = Vec::new();
        self.drawer_rows.clear();
        let selected = self.list.selected();
        let mut selected_row = None;
        let mut group = None;
        for (entry, &(index, row)) in self.entries.iter().enumerate() {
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
                    Style::new().fg(reference_color(kind)).bold(),
                )));
                self.drawer_rows.push(None);
                group = Some(kind);
            }
            let label =
                display_text(&base.map_or_else(|| target.to_string(), |base| target.label(base)));
            let labels = if wrap {
                theme::wrap_text(
                    &label,
                    usize::from(area.width.saturating_sub(2)),
                    usize::MAX,
                )
            } else {
                vec![label]
            };
            if selected == Some(row) && !labels.is_empty() {
                selected_row = Some(items.len());
            }
            for label in labels {
                let mut item = ListItem::new(label);
                if selected == Some(row) {
                    item = item.style(theme::SELECTION);
                }
                items.push(item);
                self.drawer_rows.push(Some(entry));
            }
        }
        let count = items.len();
        *self.drawer_state.selected_mut() = selected_row;
        self.list_hit.draw(
            frame,
            List::new(items)
                .highlight_symbol("▎ ")
                .highlight_style(theme::SELECTION),
            area,
            count,
            &mut self.drawer_state,
        );
        if wrap {
            self.list_hit.area.x = drawer.x;
            self.list_hit.area.width = drawer.width;
        }
    }
}

fn dim_style(style: Style) -> Style {
    fn blend(color: Color, base_weight: u16, fallback: Color) -> Color {
        match (color, theme::BASE) {
            (Color::Rgb(r, g, b), Color::Rgb(base_r, base_g, base_b)) => {
                let mix = |channel, base| {
                    ((u16::from(channel) * (100 - base_weight)
                        + u16::from(base) * base_weight
                        + 50)
                        / 100) as u8
                };
                Color::Rgb(mix(r, base_r), mix(g, base_g), mix(b, base_b))
            }
            _ => fallback,
        }
    }
    let fg = blend(
        style.fg.unwrap_or(Color::Reset),
        60,
        Color::Rgb(0x41, 0x48, 0x68),
    );
    // Leave the terminal's default background alone. Bound named and indexed
    // backgrounds to a subdued palette color because their RGB values vary.
    let style = match style.bg {
        None | Some(Color::Reset) => style,
        Some(bg) => style.bg(blend(bg, 80, theme::PANEL)),
    };
    style
        .fg(fg)
        .remove_modifier(Modifier::BOLD | Modifier::REVERSED)
        .add_modifier(Modifier::DIM)
}

fn reference_color(kind: Kind) -> Color {
    match kind {
        Kind::Url => theme::CYAN,
        Kind::Location => theme::AMBER,
        Kind::File => theme::GREEN,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowserAccess {
    Allowed,
    Disabled,
    Ssh,
    Headless,
}

fn browser_access(macos: bool, get_env: impl Fn(&str) -> Option<OsString>) -> BrowserAccess {
    if let Some(value) = get_env("RIMURU_TUI_OPEN_URL")
        && ["off", "disable", "none"]
            .iter()
            .any(|flag| value.eq_ignore_ascii_case(flag))
    {
        return BrowserAccess::Disabled;
    }
    let nonempty = |key| get_env(key).is_some_and(|value| !value.is_empty());
    if ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .into_iter()
        .any(nonempty)
    {
        BrowserAccess::Ssh
    } else if !macos && !["DISPLAY", "WAYLAND_DISPLAY"].into_iter().any(nonempty) {
        BrowserAccess::Headless
    } else {
        BrowserAccess::Allowed
    }
}

fn is_http_url(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

fn activate_url(url: &str, access: BrowserAccess, open: impl FnOnce(&str) -> Result<()>) -> String {
    if !is_http_url(url) {
        return "Browser actions support HTTP and HTTPS URLs.".into();
    }
    match access {
        BrowserAccess::Allowed => match open(url) {
            Ok(()) => format!("Opened {url}"),
            Err(error) => format!("Browser open failed: {error} (press y to copy)."),
        },
        BrowserAccess::Disabled => {
            "Opening URLs is disabled by RIMURU_TUI_OPEN_URL (press y to copy).".into()
        }
        BrowserAccess::Ssh => "Opening URLs is disabled over SSH (press y to copy).".into(),
        BrowserAccess::Headless => {
            "Opening URLs requires a desktop session (press y to copy).".into()
        }
    }
}

fn open_url(url: &str) -> Result<()> {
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
    use ratatui::{Terminal, backend::TestBackend};

    use crate::{context::SessionContext, snapshot::parse_frame};

    use super::*;

    fn access_with(macos: bool, values: &[(&str, &str)]) -> BrowserAccess {
        browser_access(macos, |name| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).into())
        })
    }

    #[test]
    fn dims_rgb_and_palette_colors_and_preserves_the_default_background() {
        let dimmed = dim_style(
            Style::new()
                .fg(Color::Rgb(246, 227, 218))
                .bg(Color::Rgb(226, 217, 198))
                .add_modifier(Modifier::BOLD | Modifier::ITALIC | Modifier::REVERSED),
        );
        assert_eq!(dimmed.fg, Some(Color::Rgb(114, 107, 110)));
        assert_eq!(dimmed.bg, Some(Color::Rgb(66, 65, 70)));
        assert_eq!(dimmed.add_modifier, Modifier::DIM | Modifier::ITALIC);
        assert!(
            dimmed
                .sub_modifier
                .contains(Modifier::BOLD | Modifier::REVERSED)
        );

        for fg in [Color::Reset, Color::LightYellow, Color::Indexed(226)] {
            let style = dim_style(Style::new().fg(fg).bg(Color::Reset));
            assert_eq!(style.fg, Some(Color::Rgb(0x41, 0x48, 0x68)));
            assert_eq!(style.bg, Some(Color::Reset));
        }
        assert_eq!(
            dim_style(Style::new().bg(Color::Indexed(226))).bg,
            Some(theme::PANEL)
        );
        assert_eq!(dim_style(Style::new()).bg, None);
    }

    #[test]
    fn spotlight_dims_plain_text_and_highlights_the_selected_reference() {
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot: parse_frame(
                60,
                3,
                "\x1b[1;38;2;246;227;218;48;2;226;217;198mAB https://example.test",
            )
            .unwrap(),
        };
        let view = References::new(&capture);
        let mut terminal = Terminal::new(TestBackend::new(60, 3)).unwrap();
        terminal
            .draw(|frame| view.draw_snapshot(frame, frame.area(), &capture.snapshot))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 0)].fg, Color::Rgb(114, 107, 110));
        assert_eq!(buffer[(0, 0)].bg, Color::Rgb(66, 65, 70));
        assert!(buffer[(0, 0)].modifier.contains(Modifier::DIM));
        assert_eq!(buffer[(3, 0)].bg, theme::SELECTED);
        assert_eq!(buffer[(1, 0)].fg, Color::Rgb(114, 107, 110));
        assert_eq!(buffer[(1, 0)].bg, Color::Rgb(66, 65, 70));
        assert_eq!(buffer[(1, 0)].modifier, Modifier::DIM);
        assert_eq!(buffer[(3, 0)].fg, theme::CYAN);
        assert_eq!(
            buffer[(3, 0)].modifier,
            Modifier::BOLD | Modifier::UNDERLINED
        );
    }

    #[test]
    fn explicit_setting_can_disable_but_cannot_force_browser_opening() {
        for mode in ["off", "DiSaBlE", "NONE"] {
            assert_eq!(
                access_with(true, &[("RIMURU_TUI_OPEN_URL", mode)]),
                BrowserAccess::Disabled
            );
        }
        assert_eq!(
            access_with(
                false,
                &[
                    ("RIMURU_TUI_OPEN_URL", "OpEn"),
                    ("SSH_CONNECTION", "present")
                ]
            ),
            BrowserAccess::Ssh
        );
        assert_eq!(
            access_with(false, &[("RIMURU_TUI_OPEN_URL", "open")]),
            BrowserAccess::Headless
        );
        assert_eq!(
            access_with(
                true,
                &[
                    ("RIMURU_TUI_OPEN_URL", "unknown"),
                    ("SSH_TTY", "/dev/ttys1")
                ]
            ),
            BrowserAccess::Ssh
        );
    }

    #[test]
    fn any_nonempty_ssh_indicator_disables_browser_opening() {
        for indicator in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"] {
            for macos in [true, false] {
                assert_eq!(
                    access_with(macos, &[(indicator, "present"), ("DISPLAY", ":0")]),
                    BrowserAccess::Ssh
                );
            }
        }
        assert_eq!(
            access_with(
                true,
                &[("SSH_CONNECTION", ""), ("SSH_CLIENT", ""), ("SSH_TTY", "")]
            ),
            BrowserAccess::Allowed
        );
    }

    #[test]
    fn linux_requires_a_display_and_local_macos_does_not() {
        assert_eq!(access_with(false, &[]), BrowserAccess::Headless);
        assert_eq!(
            access_with(false, &[("DISPLAY", ""), ("WAYLAND_DISPLAY", "")]),
            BrowserAccess::Headless
        );
        assert_eq!(
            access_with(false, &[("DISPLAY", ":0")]),
            BrowserAccess::Allowed
        );
        assert_eq!(
            access_with(false, &[("WAYLAND_DISPLAY", "wayland-0")]),
            BrowserAccess::Allowed
        );
        assert_eq!(access_with(true, &[]), BrowserAccess::Allowed);
    }

    #[test]
    fn opens_only_supported_urls_when_access_is_allowed() {
        for (access, reason) in [
            (BrowserAccess::Disabled, "RIMURU_TUI_OPEN_URL"),
            (BrowserAccess::Ssh, "over SSH"),
            (BrowserAccess::Headless, "requires a desktop session"),
        ] {
            let notice = activate_url("https://example.test", access, |_| {
                panic!("unexpected browser launch")
            });
            assert!(notice.contains(reason));
            assert!(notice.contains("press y to copy"));
        }
        let url = "HTTP://example.test";
        assert_eq!(
            activate_url(url, BrowserAccess::Allowed, |target| {
                assert_eq!(target, url);
                Ok(())
            }),
            format!("Opened {url}")
        );
        assert!(
            activate_url(url, BrowserAccess::Allowed, |_| Err(
                "opener unavailable".into()
            ))
            .contains("press y to copy")
        );
        assert!(
            activate_url(
                "mailto:help@example.test",
                BrowserAccess::Allowed,
                |_| panic!("unexpected browser launch")
            )
            .contains("support HTTP and HTTPS")
        );
    }

    #[test]
    fn tooltip_click_dispatches_copy_and_open_for_a_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("demo.rs");
        std::fs::write(&path, "fn main() {}").unwrap();
        let capture = PaneCapture {
            context: SessionContext {
                cwd: Some(path.parent().unwrap().into()),
                ..Default::default()
            },
            snapshot: parse_frame(80, 12, "demo.rs:1").unwrap(),
        };
        let mut view = References::new(&capture);
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| view.draw(frame, frame.area(), &capture, 11))
            .unwrap();
        let copy = view.tooltip.tooltip_copy.unwrap();
        let open = view.tooltip.tooltip_open.unwrap();
        let buffer = terminal.backend().buffer();
        for (area, expected) in [(copy, "y copy"), (open, "Enter open")] {
            let rendered: String = (area.x..area.right())
                .map(|x| buffer[(x, area.y)].symbol())
                .collect();
            assert_eq!(rendered, expected);
        }

        let mut output = Vec::new();
        let click = |view: &mut References, area: Rect, output: &mut Vec<u8>| {
            view.mouse_with_output(mouse::Action::Click, Position::new(area.x, area.y), output)
        };
        assert!(
            matches!(click(&mut view, copy, &mut output), Action::Notice(message)
            if message == "Sent target to terminal clipboard.")
        );
        let mut expected = Vec::new();
        copy_target(format!("{}:1", path.display()), &mut expected).unwrap();
        assert_eq!(output, expected);
        output.clear();
        assert!(
            matches!(click(&mut view, open, &mut output), Action::OpenFile { path: opened, .. }
            if opened == path)
        );
        assert!(output.is_empty());

        let body = view.tooltip.area;
        let cursor = view.cursor();
        for at in [
            Position::new(body.x + 2, body.y + 1),
            Position::new(body.x, body.y),
            Position::new(body.x + 1, body.y + 1),
            Position::new(open.right() + 1, open.y),
        ] {
            assert!(matches!(
                view.mouse_with_output(mouse::Action::Click, at, &mut output),
                Action::None
            ));
            assert_eq!(view.cursor(), cursor);
            assert!(output.is_empty());
        }
    }

    #[test]
    fn tooltip_click_in_ssh_copies_only_on_the_copy_label() {
        let url = "https://example.test";
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot: parse_frame(50, 10, url).unwrap(),
        };
        let mut view = References::new(&capture);
        view.browser_access = BrowserAccess::Ssh;
        let mut terminal = Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|frame| view.draw(frame, frame.area(), &capture, 9))
            .unwrap();
        assert!(view.tooltip.tooltip_open.is_none());
        let copy = view.tooltip.tooltip_copy.unwrap();
        let body = view.tooltip.area;
        let mut expected = Vec::new();
        copy_target(url, &mut expected).unwrap();
        let mut output = Vec::new();
        let at = Position::new(copy.x + 2, copy.y);
        assert!(
            matches!(view.mouse_with_output(mouse::Action::Click, at, &mut output), Action::Notice(message)
            if message == "Sent target to terminal clipboard.")
        );
        assert_eq!(output, expected);
        output.clear();
        let cursor = view.cursor();
        let at = Position::new(body.x + 2, body.y + 1);
        assert!(matches!(
            view.mouse_with_output(mouse::Action::Click, at, &mut output),
            Action::None
        ));
        assert!(output.is_empty());
        assert_eq!(view.cursor(), cursor);
    }

    #[test]
    fn ssh_enter_shows_notice_and_tooltip_only_offers_copy() {
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot: parse_frame(50, 10, "https://example.test").unwrap(),
        };
        let mut view = References::new(&capture);
        view.browser_access = BrowserAccess::Ssh;
        let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(
            view.handle_key(key),
            Action::Notice(message) if message == "Opening URLs is disabled over SSH (press y to copy)."
        ));
        let mut terminal = Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|frame| {
                view.draw_tooltip(frame, frame.area(), 9);
            })
            .unwrap();
        let row = terminal.backend().buffer().content()[150..200]
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(row.contains("y copy"));
        assert!(!row.contains("Enter"));
    }

    #[test]
    fn tooltip_keeps_its_borders_when_both_edges_cut_wide_snapshot_glyphs() {
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot: parse_frame(
                42,
                10,
                "\x1b[1;8Hhttps://x.test\x1b[3;1H\x1b[44m算这样设\x1b[3;30H🙂Z",
            )
            .unwrap(),
        };
        let mut view = References::new(&capture);
        view.browser_access = BrowserAccess::Allowed;
        let mut terminal = Terminal::new(TestBackend::new(42, 10)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                view.draw_snapshot(frame, area, &capture.snapshot);
                let buffer = frame.buffer_mut();
                for head in [6, 29] {
                    assert_eq!(buffer[(head + 1, 2)].symbol(), " ");
                    assert_eq!(buffer[(head + 1, 2)].style(), buffer[(head, 2)].style());
                }
            })
            .unwrap();
        terminal
            .draw(|frame| view.draw(frame, frame.area(), &capture, 9))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(6, 2)].symbol(), " ");
        assert_eq!(buffer[(6, 2)].bg, theme::PANEL);
        assert_eq!(buffer[(7, 1)].symbol(), "╭");
        assert_eq!(buffer[(7, 2)].symbol(), "│");
        assert_eq!(buffer[(29, 2)].symbol(), "│");
        assert_eq!(buffer[(30, 2)].symbol(), " ");
        assert_eq!(buffer[(31, 2)].symbol(), "Z");
    }

    #[test]
    fn tooltip_has_type_colored_rounded_edges_and_padded_text() {
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot: parse_frame(40, 10, "[2;3H]8;;https://test.examplelink]8;;").unwrap(),
        };
        let mut view = References::new(&capture);
        view.browser_access = BrowserAccess::Allowed;
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        for (target, color, first_character) in [
            (Target::Url("https://test.example".into()), theme::CYAN, "h"),
            (
                Target::File {
                    path: "/file.rs".into(),
                    location: FileLocation {
                        row: Some(4),
                        col: Some(2),
                        ..FileLocation::default()
                    },
                },
                theme::AMBER,
                "/",
            ),
            (
                Target::File {
                    path: "/file.rs".into(),
                    location: FileLocation::default(),
                },
                theme::GREEN,
                "/",
            ),
        ] {
            view.occurrences[0].target = target;
            terminal
                .draw(|frame| {
                    view.draw_tooltip(frame, frame.area(), 9);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(2, 2)].symbol(), "╭");
            assert_eq!(buffer[(2, 2)].fg, color);
            assert_eq!(buffer[(2, 5)].symbol(), "╰");
            assert_eq!(buffer[(3, 3)].symbol(), " ");
            assert_eq!(buffer[(4, 3)].symbol(), first_character);
            assert_eq!(buffer[(4, 3)].bg, theme::PANEL);
            assert_eq!(buffer[(4, 4)].symbol(), "E");
            assert_eq!(buffer[(4, 1)].bg, Color::Reset);
            assert_eq!(buffer[(4, 9)].bg, Color::Reset);
        }
    }

    #[test]
    fn tooltip_fits_above_cursor_and_hud_and_hides_in_tiny_areas() {
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot: parse_frame(20, 6, "[4;20H]8;;https://test.example/宽字符x").unwrap(),
        };
        let view = References::new(&capture);
        let mut terminal = Terminal::new(TestBackend::new(12, 6)).unwrap();
        terminal
            .draw(|frame| {
                view.draw_tooltip(frame, Rect::new(2, 0, 8, 6), 5);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(2, 0)].symbol(), "╭");
        assert_eq!(buffer[(9, 2)].symbol(), "╯");
        assert_eq!(buffer[(7, 1)].symbol(), "…");
        assert_eq!(buffer[(9, 3)].bg, Color::Reset);
        assert_eq!(buffer[(9, 5)].bg, Color::Reset);

        for area in [Rect::new(2, 0, 7, 6), Rect::new(2, 1, 8, 3)] {
            terminal
                .draw(|frame| {
                    view.draw_tooltip(frame, area, 4);
                })
                .unwrap();
            assert!(
                terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .all(|cell| cell.symbol() == " ")
            );
        }
    }

    #[test]
    fn all_snapshot_navigation_keys_cycle_through_references() {
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot: parse_frame(60, 5, "    https://first.test\r\n\r\n  https://second.test")
                .unwrap(),
        };
        let mut view = References::new(&capture);
        let first = Position::new(4, 0);
        let second = Position::new(2, 2);
        for code in [
            KeyCode::Tab,
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Char('l'),
            KeyCode::Right,
        ] {
            for expected in [second, first] {
                view.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
                assert_eq!(view.cursor(), Some(expected));
                assert!(view.list.selected().is_some());
            }
        }
        for key in [
            KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        ] {
            for expected in [second, first] {
                view.handle_key(key);
                assert_eq!(view.cursor(), Some(expected));
                assert!(view.list.selected().is_some());
            }
        }
    }

    #[test]
    fn snapshot_without_references_has_no_cursor_or_selection() {
        let capture = PaneCapture {
            context: SessionContext::default(),
            snapshot: parse_frame(50, 10, "ordinary output").unwrap(),
        };
        let mut view = References::new(&capture);
        let mut terminal = Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|frame| view.draw(frame, frame.area(), &capture, 9))
            .unwrap();
        view.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        view.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(matches!(
            view.mouse(mouse::Action::Click, Position::new(7, 2)),
            Action::None
        ));
        assert_eq!(view.cursor(), None);
        assert_eq!(view.list.selected(), None);
        terminal
            .draw(|frame| view.draw(frame, frame.area(), &capture, 9))
            .unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .all(|cell| cell.bg != theme::SELECTED)
        );
    }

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
        assert_eq!(view.occurrences.len(), 4);
        assert_eq!(view.entries.len(), 3);
        assert_eq!(view.list.selected(), Some(2));

        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        view.handle_key(key(KeyCode::Tab));
        assert_eq!(
            view.current()
                .map(|reference| reference.target.to_string())
                .as_deref(),
            Some("https://a.example")
        );
        view.handle_key(key(KeyCode::Tab));
        assert_eq!(view.cursor().unwrap().x, 36);
        assert_eq!(view.list.selected(), Some(2));
        view.handle_key(key(KeyCode::BackTab));
        assert_eq!(view.cursor().unwrap().x, 18);

        view.handle_key(key(KeyCode::Char('v')));
        view.handle_key(key(KeyCode::Char('f')));
        view.handle_key(key(KeyCode::Down));
        assert_eq!(view.cursor().unwrap().x, 0);
        view.handle_key(key(KeyCode::Down));
        assert_eq!(
            view.current()
                .map(|reference| reference.target.to_string())
                .as_deref(),
            Some("./file.rs:2")
        );
        view.handle_key(key(KeyCode::Char('v')));
        view.handle_key(key(KeyCode::Right));
        assert_eq!(view.cursor().unwrap().x, 0);
    }
}

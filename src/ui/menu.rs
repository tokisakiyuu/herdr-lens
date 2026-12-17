//! Context-sensitive shortcut descriptions and hit targets for the floating menu.

use std::borrow::Cow;

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
};

use super::theme;

pub(super) enum Context {
    Refs {
        drawer: bool,
        selected: bool,
        can_open: bool,
    },
    GitList {
        selected: bool,
        detail: bool,
        section: bool,
        history: bool,
    },
    GitDetail {
        patch: bool,
        hunks: bool,
        matches: bool,
    },
    FilesTree {
        selected: bool,
        directory: bool,
        file: bool,
        preview: bool,
    },
    FilesPreview {
        text: bool,
        markdown: bool,
        file: bool,
        selections: usize,
        visual: bool,
        searching: bool,
        matches: bool,
    },
    Review,
}

type Binding = (&'static str, KeyCode);

struct Row {
    keys: Vec<Binding>,
    label: Cow<'static, str>,
}

impl Row {
    fn new(keys: &[Binding], label: impl Into<Cow<'static, str>>) -> Self {
        Self {
            keys: keys.to_vec(),
            label: label.into(),
        }
    }
}

impl Context {
    fn title(&self) -> &'static str {
        match self {
            Self::Refs { .. } => "Refs",
            Self::GitList { .. } => "Git · Changes",
            Self::GitDetail { patch: true, .. } => "Git · Diff",
            Self::GitDetail { .. } => "Git · Preview",
            Self::FilesTree { .. } => "Files · Tree",
            Self::FilesPreview { .. } => "Files · Preview",
            Self::Review => "Review queue",
        }
    }

    fn rows(&self, queued: usize) -> Vec<Row> {
        use KeyCode::{BackTab, Char, Enter, Esc, Tab};
        let mut rows = Vec::new();
        let mut add = |keys: &[Binding], label| rows.push(Row::new(keys, label));
        match *self {
            Self::Refs {
                drawer,
                selected,
                can_open,
            } => {
                if selected {
                    add(
                        &[("Tab", Tab), ("Shift+Tab", BackTab)],
                        "Next / previous reference",
                    );
                    if can_open {
                        add(&[("Enter", Enter)], "Open reference");
                    }
                    add(&[("y", Char('y'))], "Copy target");
                }
                if drawer {
                    add(&[("v", Char('v')), ("Esc", Esc)], "Close drawer");
                    add(&[("f", Char('f'))], "Focus drawer");
                } else {
                    add(&[("v", Char('v'))], "Toggle drawer");
                }
            }
            Self::GitList {
                selected,
                detail,
                section,
                history,
            } => {
                if section {
                    add(&[("j", Char('j')), ("k", Char('k'))], "Next / previous row");
                    add(&[("h", Char('h')), ("l", Char('l'))], "Collapse / expand");
                }
                if history {
                    add(
                        &[("[", Char('[')), ("]", Char(']'))],
                        "Older / newer commit",
                    );
                }
                if selected {
                    if detail {
                        add(&[("Enter", Enter), ("e", Char('e'))], "Expand diff");
                    }
                    add(&[("o", Char('o'))], "Open in Files");
                    add(&[("y", Char('y'))], "Copy path");
                }
            }
            Self::GitDetail {
                patch,
                hunks,
                matches,
            } => {
                if patch {
                    add(&[("/", Char('/'))], "Search");
                    if matches {
                        add(&[("n", Char('n')), ("N", Char('N'))], "Next / prev match");
                    }
                    add(
                        &[("j", Char('j')), ("k", Char('k'))],
                        "Next / previous line",
                    );
                    add(&[("h", Char('h')), ("l", Char('l'))], "Pan left / right");
                    if hunks {
                        add(
                            &[("[", Char('[')), ("]", Char(']'))],
                            "Previous / next hunk",
                        );
                    }
                    add(&[("Enter", Enter), ("o", Char('o'))], "Open line in Files");
                } else {
                    add(&[("o", Char('o'))], "Open in Files");
                }
                add(&[("e", Char('e'))], "Back to changes");
                add(&[("y", Char('y'))], "Copy path");
            }
            Self::FilesTree {
                selected,
                directory,
                file,
                preview,
            } => {
                if selected {
                    add(
                        &[("j", Char('j')), ("k", Char('k'))],
                        "Next / previous entry",
                    );
                    add(
                        &[("Enter", Enter)],
                        if directory {
                            "Toggle directory"
                        } else {
                            "Open preview"
                        },
                    );
                    if directory {
                        add(&[("l", Char('l'))], "Expand / first child");
                    }
                    add(&[("h", Char('h'))], "Collapse / parent");
                }
                add(&[("/", Char('/')), ("f", Char('f'))], "Find files");
                add(&[(".", Char('.'))], "Toggle hidden / ignored");
                if file {
                    add(&[("a", Char('a'))], "Toggle file citation");
                    add(&[("c", Char('c'))], "Comment on file");
                }
                if preview {
                    add(&[("e", Char('e'))], "Expand preview");
                }
                if selected {
                    add(&[("y", Char('y'))], "Copy path");
                }
            }
            Self::FilesPreview {
                text,
                markdown,
                file,
                selections,
                visual,
                searching,
                matches,
            } => {
                add(&[("e", Char('e'))], "Show file tree");
                add(&[("f", Char('f'))], "Find files");
                if markdown {
                    add(&[("m", Char('m'))], "Source / Rendered");
                }
                if text {
                    add(&[("/", Char('/'))], "Search");
                    if matches {
                        add(&[("n", Char('n')), ("N", Char('N'))], "Next / prev match");
                    }
                    add(
                        &[("j", Char('j')), ("k", Char('k'))],
                        "Next / previous line",
                    );
                    add(
                        &[("v", Char('v'))],
                        if visual {
                            "Lock selection"
                        } else {
                            "Visual select"
                        },
                    );
                    if selections > 0 {
                        add(&[("x", Char('x')), ("d", Char('d'))], "Remove selection");
                    }
                    if selections > 0 || visual {
                        add(&[("X", Char('X'))], "Clear selections");
                    }
                    if searching {
                        add(&[("Esc", Esc)], "Clear search");
                    } else if visual {
                        add(&[("Esc", Esc)], "Cancel visual mode");
                    } else if selections > 0 {
                        add(&[("Esc", Esc)], "Clear line selections");
                    }
                    if selections > 1 {
                        add(&[("[", Char('[')), ("]", Char(']'))], "Jump selection");
                    }
                }
                if file {
                    if selections == 0 && !visual {
                        add(&[("a", Char('a'))], "Toggle file citation");
                    }
                    add(&[("c", Char('c'))], "Comment");
                }
                add(&[("y", Char('y'))], "Copy path");
            }
            Self::Review => {
                if queued > 0 {
                    add(
                        &[("j", Char('j')), ("k", Char('k'))],
                        "Next / previous item",
                    );
                    add(&[("Enter", Enter)], "Jump to item");
                    add(&[("x", Char('x')), ("d", Char('d'))], "Remove item");
                }
                add(&[("Esc", Esc)], "Close queue");
            }
        }
        if queued > 0 {
            if !matches!(self, Self::Review) {
                rows.push(Row::new(
                    &[("p", Char('p'))],
                    format!("Review queue ({queued})"),
                ));
            }
            rows.push(Row::new(&[("S", Char('S'))], "Send review & close"));
        }
        rows.push(Row::new(&[("r", Char('r'))], "Refresh"));
        rows.push(Row::new(&[("q", Char('q'))], "Quit"));
        rows
    }
}

#[derive(Default)]
pub(super) struct Menu {
    pub area: Rect,
    hits: Vec<(Rect, KeyCode)>,
    offset: usize,
    max_offset: usize,
}

impl Menu {
    pub fn key_at(&self, at: Position) -> Option<KeyCode> {
        self.hits
            .iter()
            .find_map(|(hit, key)| hit.contains(at).then_some(*key))
    }

    pub fn scroll(&mut self, delta: isize) {
        self.offset = self
            .offset
            .saturating_add_signed(delta)
            .min(self.max_offset);
    }

    pub fn draw(&mut self, frame: &mut Frame, context: Context, queued: usize) {
        let bounds = frame.area();
        let rows = context.rows(queued);
        let width = bounds.width.saturating_sub(2).min(45);
        let height = (rows.len() as u16 + 1).min(bounds.height.saturating_sub(2));
        self.area = Rect::new(
            bounds.right().saturating_sub(width + 1).max(bounds.x),
            bounds.bottom().saturating_sub(height + 1).max(bounds.y),
            width,
            height,
        );
        self.hits.clear();
        if self.area.is_empty() {
            return;
        }

        theme::paint(frame, self.area, theme::MODAL);
        let band = Rect {
            height: 1,
            ..self.area
        };
        theme::paint(frame, band, theme::MODAL_BAR);
        let inner = theme::inset(self.area, 1, 0);
        let page = usize::from(height - 1);
        self.max_offset = rows.len().saturating_sub(page);
        self.offset = self.offset.min(self.max_offset);
        let more = match (self.offset > 0, self.offset < self.max_offset) {
            (true, true) => "  ↑↓",
            (true, false) => "  ↑",
            (false, true) => "  ↓",
            _ => "",
        };
        frame.render_widget(
            Line::styled(
                format!("{}{more}", context.title()),
                Style::new().fg(theme::CYAN).bold(),
            ),
            theme::inset(band, 1, 0),
        );

        for (row, binding) in rows.into_iter().skip(self.offset).take(page).enumerate() {
            let y = inner.y + 1 + row as u16;
            let mut x = inner.x;
            let mut spans = Vec::new();
            let key_style = Style::new().fg(theme::AMBER).bold();
            for &(name, key) in &binding.keys {
                // All key labels are ASCII.
                let columns = (name.len() as u16 + 1).min(inner.right() - x);
                self.hits.push((Rect::new(x, y, columns, 1), key));
                x += columns;
                spans.push(Span::styled(format!("{name} "), key_style));
            }
            if !binding.label.is_empty() {
                self.hits
                    .push((Rect::new(x, y, inner.right() - x, 1), binding.keys[0].1));
                spans.push(Span::raw(" "));
                spans.push(Span::raw(binding.label));
            }
            frame.render_widget(Line::from(spans), Rect::new(inner.x, y, inner.width, 1));
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn short_viewport_scrolls_to_clickable_global_keys() {
        let mut terminal = Terminal::new(TestBackend::new(24, 7)).unwrap();
        let mut menu = Menu::default();
        let draw = |frame: &mut Frame, menu: &mut Menu| {
            menu.draw(
                frame,
                Context::FilesTree {
                    selected: true,
                    directory: false,
                    file: true,
                    preview: true,
                },
                2,
            );
        };
        terminal.draw(|frame| draw(frame, &mut menu)).unwrap();
        assert_eq!(menu.area, Rect::new(1, 1, 22, 5));
        assert!(menu.hits.iter().all(|(_, key)| *key != KeyCode::Char('q')));
        menu.scroll(100);
        terminal.draw(|frame| draw(frame, &mut menu)).unwrap();
        let bottom = menu.area.bottom();
        assert_eq!(
            menu.key_at(Position::new(2, bottom - 1)),
            Some(KeyCode::Char('q'))
        );
        assert_eq!(
            menu.key_at(Position::new(2, bottom - 2)),
            Some(KeyCode::Char('r'))
        );
        assert_eq!(
            menu.key_at(Position::new(2, bottom - 3)),
            Some(KeyCode::Char('S'))
        );
        assert_eq!(
            menu.key_at(Position::new(2, bottom - 4)),
            Some(KeyCode::Char('p'))
        );
    }
}

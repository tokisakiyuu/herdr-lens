use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Padding, Paragraph},
};

use super::theme;

#[derive(Clone, Copy)]
pub(super) enum Context {
    Refs,
    Git,
    FilesTree,
    FilesPreview { text: bool, markdown: bool },
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Key(KeyCode),
    Quit,
    ClearSelections,
    ToggleFileTree,
    FindFiles,
}

struct Binding {
    key: char,
    label: &'static str,
    action: Action,
}

impl Binding {
    const fn key(key: char, label: &'static str, code: KeyCode) -> Self {
        Self {
            key,
            label,
            action: Action::Key(code),
        }
    }
}

const GLOBAL: &[Binding] = &[
    Binding {
        key: 'e',
        label: "Toggle file tree",
        action: Action::ToggleFileTree,
    },
    Binding {
        key: 'f',
        label: "Find files",
        action: Action::FindFiles,
    },
    Binding::key('g', "Git", KeyCode::Char('2')),
    Binding::key('r', "Refs", KeyCode::Char('1')),
    Binding::key('s', "Send review & close", KeyCode::Char('S')),
    Binding::key('R', "Refresh", KeyCode::Char('r')),
    Binding {
        key: 'q',
        label: "Quit",
        action: Action::Quit,
    },
    Binding::key('?', "All shortcuts", KeyCode::Char('?')),
];

const REFS: &[Binding] = &[
    Binding::key('l', "Toggle refs list", KeyCode::Char('v')),
    Binding::key('o', "Open selected", KeyCode::Enter),
    Binding::key('y', "Copy selected", KeyCode::Char('y')),
];

const GIT: &[Binding] = &[
    Binding::key('o', "Open in Files", KeyCode::Char('o')),
    Binding::key('z', "Toggle expand diff", KeyCode::Char('z')),
    Binding::key('y', "Copy file path", KeyCode::Char('y')),
];

const FILES_TREE: &[Binding] = &[
    Binding::key('/', "Search files", KeyCode::Char('/')),
    Binding::key('.', "Toggle hidden/ignored", KeyCode::Char('.')),
    Binding::key('a', "Toggle file citation", KeyCode::Char('a')),
    Binding::key('c', "Comment on file", KeyCode::Char('c')),
    Binding::key('y', "Copy path", KeyCode::Char('y')),
];

const FILES_PREVIEW: &[Binding] = &[
    Binding::key('c', "Comment (selection / file)", KeyCode::Char('c')),
    Binding::key('a', "Toggle file citation", KeyCode::Char('a')),
    Binding::key('y', "Copy path", KeyCode::Char('y')),
];

const TEXT_SELECTIONS: &[Binding] = &[
    Binding::key('v', "Visual line select", KeyCode::Char('v')),
    Binding::key('x', "Remove selection", KeyCode::Char('x')),
    Binding {
        key: 'X',
        label: "Clear file selections",
        action: Action::ClearSelections,
    },
];

const MARKDOWN: Binding = Binding::key('m', "Source / Rendered", KeyCode::Char('m'));

impl Context {
    fn bindings(self) -> impl Iterator<Item = &'static Binding> {
        let local = match self {
            Self::Refs => REFS,
            Self::Git => GIT,
            Self::FilesTree => FILES_TREE,
            Self::FilesPreview { .. } => FILES_PREVIEW,
        };
        let selections = match self {
            Self::FilesPreview { text: true, .. } => TEXT_SELECTIONS,
            _ => &[],
        };
        let markdown =
            matches!(self, Self::FilesPreview { markdown: true, .. }).then_some(&MARKDOWN);
        GLOBAL.iter().chain(local).chain(selections).chain(markdown)
    }

    pub fn action(self, key: KeyEvent) -> Option<Action> {
        let KeyCode::Char(ch) = key.code else {
            return None;
        };
        if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return None;
        }
        self.bindings()
            .find(|binding| binding.key == ch)
            .map(|binding| binding.action)
    }

    pub fn click(self, rows: Rect, position: ratatui::layout::Position) -> Option<KeyCode> {
        if !rows.contains(position) {
            return None;
        }
        self.bindings()
            .nth(usize::from(position.y - rows.y))
            .map(|binding| KeyCode::Char(binding.key))
    }

    pub fn draw(self, frame: &mut Frame, queued: usize) -> Rect {
        let bounds = frame.area();
        let lines: Vec<_> = self
            .bindings()
            .map(|binding| {
                let sending = binding.key == 's' && queued > 0;
                let label = if sending {
                    format!("Send review ({queued}) & close").into()
                } else {
                    std::borrow::Cow::Borrowed(binding.label)
                };
                Line::from(vec![
                    Span::styled(
                        format!("{:<7}", binding.key),
                        Style::new()
                            .fg(if sending { theme::AMBER } else { theme::CYAN })
                            .bold(),
                    ),
                    Span::styled(
                        label,
                        if sending {
                            Style::new().fg(theme::AMBER)
                        } else {
                            Style::new()
                        },
                    ),
                ])
            })
            .collect();
        let width = (lines.iter().map(Line::width).max().unwrap_or_default() + 4)
            .min(usize::from(bounds.width.saturating_sub(1))) as u16;
        let height = (lines.len() as u16 + 2).min(bounds.height.saturating_sub(1));
        if width < 5 || height < 3 {
            return Rect::default();
        }
        let area = Rect::new(
            bounds.right() - width - 1,
            bounds.bottom() - height - 1,
            width,
            height,
        );
        theme::paint(frame, area, theme::PANEL);
        let border = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(theme::BLUE))
            .title(Line::styled(" Space ", Style::new().fg(theme::CYAN).bold()))
            .padding(Padding::horizontal(1));
        let rows = border.inner(area);
        frame.render_widget(Paragraph::new(lines).block(border), area);
        // Accept clicks in the row padding as well as on its label.
        Rect::new(area.x + 1, rows.y, area.width - 2, rows.height)
    }
}

mod files;
mod git;
mod help;
mod preview;
mod references;
mod theme;

use std::{io, time::Duration};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
};

use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthStr;

use crate::{Overlay, PaneCapture};

use self::{
    files::Files,
    git::GitView,
    help::Help,
    preview::{KittyOutput, Picture},
    references::References,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Tab {
    #[default]
    Refs,
    Git,
    Files,
}

pub struct App {
    overlay: Overlay,
    tab: Tab,
    refs: References,
    files: Option<Files>,
    git: Option<GitView>,
    status: Option<String>,
    help: Option<Help>,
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
            help: None,
        };
        app.switch_tab(startup);
        app
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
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
        loop {
            if self.help.is_some() {
                graphics.clear()?;
            }
            let mut image_area = None;
            terminal.draw(|frame| image_area = self.draw(frame))?;
            let picture = image_area.and_then(|area| self.picture().map(|picture| (picture, area)));
            graphics.show(picture)?;

            if self.tab == Tab::Refs
                && self.status.is_some()
                && !event::poll(Duration::from_secs(3))?
            {
                self.status = None;
                continue;
            }

            let key = match event::read()? {
                Event::Resize(..) => {
                    graphics.resize()?;
                    continue;
                }
                Event::Key(key) if key.kind != KeyEventKind::Release => key,
                _ => continue,
            };
            if matches!(self.tab, Tab::Files)
                && self.files.as_ref().is_some_and(Files::editing_search)
            {
                self.files.as_mut().unwrap().handle_key(key);
                continue;
            }
            if let Some(help) = &mut self.help {
                match key.code {
                    KeyCode::Char('?' | 'q') | KeyCode::Esc if key.kind == KeyEventKind::Press => {
                        self.help = None;
                    }
                    _ => help.scroll(key.code),
                }
                continue;
            }
            if key.code == KeyCode::Char('?') {
                if key.kind == KeyEventKind::Press {
                    self.help = Some(Help::default());
                }
                continue;
            }
            let requested_tab = match key.code {
                KeyCode::Char('1') => Some(Tab::Refs),
                KeyCode::Char('2') => Some(Tab::Git),
                KeyCode::Char('3') => Some(Tab::Files),
                _ => None,
            };
            if let Some(tab) = requested_tab {
                self.switch_tab(tab);
                continue;
            }
            if matches!(self.tab, Tab::Refs) && self.refs.handle_preview(key) {
                continue;
            }
            self.status = None;
            if matches!(self.tab, Tab::Files) && self.files.as_mut().unwrap().handle_key(key) {
                continue;
            }
            if matches!(self.tab, Tab::Git) && self.git.as_mut().unwrap().handle_key(key) {
                continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                KeyCode::Char('r') if key.kind == KeyEventKind::Press => self.refresh(),
                _ if matches!(self.tab, Tab::Refs) => {
                    self.status = self
                        .refs
                        .handle_key(key, self.overlay.capture.snapshot.size());
                }
                _ => {}
            }
        }
    }

    fn switch_tab(&mut self, tab: Tab) {
        if tab == self.tab {
            return;
        }
        self.refs.close_preview();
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
            Tab::Refs => self.refs.picture(),
            Tab::Files => self.files.as_ref().and_then(Files::picture),
            Tab::Git => self.git.as_ref().and_then(GitView::picture),
        }
    }

    fn refresh(&mut self) {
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
        let area = frame.area();
        let image_area = if self.tab == Tab::Refs {
            if area.is_empty() {
                return None;
            }
            let hud_y = if self.refs.cursor().y < 2 {
                area.bottom() - 1
            } else {
                area.y
            };
            self.refs.draw(frame, area, &self.overlay.capture, hud_y);
            self.draw_hud(frame, area, hud_y);
            self.refs.draw_preview(frame, area)
        } else {
            self.draw_workspace(frame, area)
        };
        if let Some(help) = &mut self.help {
            help.draw(frame);
            return None;
        }
        image_area
    }

    fn agent_badge(&self) -> String {
        let context = &self.overlay.capture.context;
        display_text(&match (&context.agent, &context.agent_status) {
            (Some(agent), Some(status)) => format!("{agent}·{status}"),
            (Some(agent), None) => agent.clone(),
            (None, _) => "shell".into(),
        })
    }

    fn tab_spans(&self) -> Vec<Span<'static>> {
        [
            (Tab::Refs, " 1 Refs "),
            (Tab::Git, " 2 Git "),
            (Tab::Files, " 3 Files "),
        ]
        .into_iter()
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

    fn draw_hud(&self, frame: &mut Frame, area: Rect, y: u16) {
        let mut spans = vec![Span::styled(
            format!(" {} ", self.agent_badge()),
            Style::new().fg(theme::GREEN),
        )];
        spans.extend(self.tab_spans());
        spans.push(Span::styled(" ? ", Style::new().fg(theme::BLUE).bold()));
        let line = Line::from(spans);
        let width = line.width().min(usize::from(area.width)) as u16;
        let hud = Rect::new(area.right() - width, y, width, 1);
        theme::paint(frame, hud, theme::BAR);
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
                let notice = Rect::new(x, y, width, 1);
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
        let context = &self.overlay.capture.context;
        theme::paint(frame, area, theme::BASE);
        theme::paint(frame, header, theme::BAR);
        let mut spans = vec![Span::styled(
            format!(" {} ", self.agent_badge()),
            Style::new().fg(theme::GREEN).bold(),
        )];
        spans.extend(self.tab_spans());
        if let Some(path) = context
            .git_root
            .as_deref()
            .or_else(|| context.working_dir())
        {
            let branch = context
                .git_branch
                .as_ref()
                .map(|branch| format!("  ·  {branch}"))
                .unwrap_or_default();
            spans.push(Span::styled(
                display_text(&format!("  {}{branch}", path.display())),
                Style::new().fg(theme::TEXT),
            ));
        }
        frame.render_widget(Line::from(spans), header);

        let (hint, notice, image_area) = if self.tab == Tab::Files {
            let files = self.files.as_mut().unwrap();
            let image_area = files.draw(frame, body);
            let hint = if files.editing_search() {
                files.hint()
            } else {
                format!("? help · {}", files.hint())
            };
            (hint, files.status(), image_area)
        } else {
            let git = self.git.as_mut().unwrap();
            let image_area = git.draw(frame, body);
            (format!("? help · {}", git.hint()), git.status(), image_area)
        };
        theme::paint(frame, footer, theme::BAR);
        let mut spans = Vec::with_capacity(2);
        if let Some(notice) = self.status.as_deref().or(notice) {
            spans.push(Span::styled(
                format!(" {}  ", display_text(notice)),
                Style::new().fg(theme::CYAN),
            ));
        }
        spans.push(Span::styled(
            format!(" {hint}"),
            Style::new().fg(theme::TEXT),
        ));
        frame.render_widget(Line::from(spans), footer);
        image_area
    }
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
    use crossterm::event::{KeyEvent, KeyModifiers};
    use ratatui::{
        Terminal,
        backend::TestBackend,
        style::{Color, Modifier},
    };

    use crate::{context::SessionContext, snapshot::parse_frame};

    use super::*;

    #[test]
    fn refs_draws_at_original_coordinates_with_and_without_the_drawer() {
        let snapshot = parse_frame(
            90, 12,
            "\x1b[38;2;20;60;90;48;5;17mTOP\x1b[0m\x1b[4;8Hhttps://test.example\x1b[8;12HMIDDLE\x1b[12;4HBOTTOM",
        ).unwrap();
        let mut app = App::new(Overlay {
            binary: "herdr".into(),
            capture: PaneCapture {
                context: SessionContext::default(),
                snapshot,
            },
            tab: Tab::Refs,
        });
        let mut terminal = Terminal::new(TestBackend::new(90, 12)).unwrap();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for drawer in [false, true] {
            if drawer {
                app.refs.handle_key(key(KeyCode::Char('v')), (90, 12));
            }
            terminal
                .draw(|frame| {
                    app.draw(frame);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let top = &buffer[(0, 0)];
            assert_eq!(top.symbol(), "T");
            assert_eq!(top.fg, Color::Rgb(20, 60, 90));
            assert_eq!(top.bg, Color::Indexed(17));
            assert!(top.modifier.contains(Modifier::DIM));
            assert_eq!(buffer[(11, 7)].symbol(), "M");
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
        for _ in 0..3 {
            app.refs.handle_key(key(KeyCode::Up), (90, 12));
        }
        terminal
            .draw(|frame| {
                app.draw(frame);
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(89, 11)].bg, theme::BAR);
        assert_eq!(terminal.backend().buffer()[(0, 0)].symbol(), "T");
    }
}

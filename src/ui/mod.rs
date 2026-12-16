mod preview;
mod references;

use std::io;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Tabs},
};

use crate::{Overlay, PaneCapture};

use self::references::References;

#[derive(Clone, Copy)]
enum Tab {
    Refs,
    Git,
    Files,
}

pub struct App {
    overlay: Overlay,
    tab: Tab,
    refs: References,
    status: Option<String>,
}

impl App {
    pub fn new(overlay: Overlay) -> Self {
        let refs = References::new(&overlay.capture);
        Self {
            overlay,
            tab: Tab::Refs,
            refs,
            status: None,
        }
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        loop {
            terminal.draw(|frame| self.draw(frame))?;
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if self.refs.handle_preview(key.code) {
                continue;
            }
            self.status = None;
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                KeyCode::Char('1') => self.tab = Tab::Refs,
                KeyCode::Char('2') => self.tab = Tab::Git,
                KeyCode::Char('3') => self.tab = Tab::Files,
                KeyCode::Char('r') if key.kind == KeyEventKind::Press => self.refresh(),
                _ if matches!(self.tab, Tab::Refs) => {
                    self.status = self
                        .refs
                        .handle_key(key, self.overlay.capture.snapshot.size())
                }
                _ => {}
            }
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
                self.overlay.capture = capture;
                self.status = Some("Refreshed source pane.".into());
            }
            Err(error) => self.status = Some(format!("Refresh failed: {error}")),
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [session, tabs, body, status, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        let context = &self.overlay.capture.context;
        let agent = match (&context.agent, &context.agent_status) {
            (Some(agent), Some(status)) => format!("[{agent} · {status}]"),
            (Some(agent), None) => format!("[{agent}]"),
            (None, _) => "[shell]".into(),
        };
        let project = context
            .git_root
            .as_deref()
            .or_else(|| context.working_dir())
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "No working directory".into());
        let branch = context
            .git_branch
            .as_ref()
            .map(|branch| format!("  branch {branch}"))
            .unwrap_or_default();
        frame.render_widget(
            Line::from(vec![
                Span::styled(display_text(&agent), Style::new().fg(Color::Green).bold()),
                Span::raw(display_text(&format!("  {project}{branch}"))),
            ]),
            session,
        );
        frame.render_widget(
            Tabs::new(["[1] Refs", "[2] Git", "[3] Files"])
                .select(self.tab as usize)
                .highlight_style(Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            tabs,
        );

        let hint = match self.tab {
            Tab::Refs => {
                self.refs.draw(frame, body, &self.overlay.capture);
                self.refs.hint()
            }
            Tab::Git | Tab::Files => {
                let (title, message) = match self.tab {
                    Tab::Git => ("Git", "Git tools arrive in Milestone 2."),
                    _ => ("Files", "File browsing arrives in Milestone 2."),
                };
                frame.render_widget(
                    Paragraph::new(message).block(Block::bordered().title(title)),
                    body,
                );
                "r refresh  ·  q/Esc close"
            }
        };
        let message = self.status.clone().or_else(|| {
            if matches!(self.tab, Tab::Refs) {
                self.refs.selection_message()
            } else {
                None
            }
        });
        if let Some(message) = message {
            frame.render_widget(Line::raw(display_text(&message)), status);
        }
        frame.render_widget(Line::styled(hint, Style::new().fg(Color::Gray)), keys);
        self.refs.draw_preview(frame, body);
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

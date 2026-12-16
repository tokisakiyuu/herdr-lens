mod files;
mod git;
mod help;
mod preview;
mod references;

use std::io;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Tabs,
};

use serde::{Deserialize, Serialize};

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

        let (hint, message, image_area) = match self.tab {
            Tab::Refs => {
                self.refs.draw(frame, body, &self.overlay.capture);
                (
                    self.refs.hint(),
                    self.refs.selection_message(),
                    self.refs.draw_preview(frame, body),
                )
            }
            Tab::Files => {
                let files = self.files.as_mut().unwrap();
                let image_area = files.draw(frame, body);
                (files.hint(), files.status().map(str::to_owned), image_area)
            }
            Tab::Git => {
                let git = self.git.as_mut().unwrap();
                let image_area = git.draw(frame, body);
                (git.hint(), git.status().map(str::to_owned), image_area)
            }
        };
        if let Some(message) = self.status.as_ref().or(message.as_ref()) {
            frame.render_widget(Line::raw(display_text(message)), status);
        }
        let searching =
            self.tab == Tab::Files && self.files.as_ref().is_some_and(Files::editing_search);
        let hint = if searching {
            hint
        } else {
            format!("? help · {hint}")
        };
        frame.render_widget(Line::styled(hint, Style::new().fg(Color::Gray)), keys);
        if let Some(help) = &mut self.help {
            help.draw(frame);
            return None;
        }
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

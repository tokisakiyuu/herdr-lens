mod kitty;
mod text;

use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};

use crossterm::event::KeyEvent;
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Style},
    text::Line,
    widgets::{Block, Clear},
};

use crate::Result;

use self::text::TextPreview;
use super::display_text;

pub(super) use self::kitty::{KittyOutput, Picture};

pub(super) const SCROLL_KEYS: &str = "hjkl scroll · Ctrl+d/u page · g/G ends";

pub(super) struct Preview {
    title: String,
    content: Content,
}

enum Content {
    Text(Box<TextPreview>),
    Image(Picture),
}

impl Preview {
    pub fn open(path: &Path, row: Option<usize>, col: Option<usize>) -> Result<Self> {
        const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;
        const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
        if !path.is_absolute() {
            return Err("Could not resolve this path from the source pane".into());
        }
        if !path.metadata()?.is_file() {
            return Err("Expected a regular file".into());
        }
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut reader = BufReader::new(file);
        let format = kitty::identify(path, reader.fill_buf()?);
        let (limit, limit_message) = if format.is_some() {
            (MAX_IMAGE_BYTES, "Image preview supports files up to 32 MiB")
        } else {
            (MAX_TEXT_BYTES, "Text preview supports files up to 4 MiB")
        };
        if size > limit {
            return Err(limit_message.into());
        }
        let mut bytes = Vec::new();
        reader.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(limit_message.into());
        }

        let mut title = display_text(
            &path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy(),
        );
        let content = if let Some(format) = format {
            Content::Image(Picture::decode(bytes, format)?)
        } else {
            let message = "Binary files cannot be displayed in the text preview";
            if bytes.contains(&0) {
                return Err(message.into());
            }
            let source = std::str::from_utf8(&bytes).map_err(|_| message)?;
            let text = TextPreview::new(path, source, row, col);
            if let Some(row) = row {
                title.push_str(&format!(":{row}"));
                if let Some(col) = col {
                    title.push_str(&format!(":{col}"));
                }
                if row > text.line_count() {
                    title.push_str(" (line past end of file)");
                }
            }
            Content::Text(Box::new(text))
        };
        Ok(Self { title, content })
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if let Content::Text(text) = &mut self.content {
            text.handle_key(key);
        }
    }

    pub fn picture(&self) -> Option<&Picture> {
        match &self.content {
            Content::Image(picture) => Some(picture),
            Content::Text(_) => None,
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, focused: bool) -> Option<Rect> {
        let block = Block::bordered()
            .title(self.title.as_str())
            .border_style(Style::new().fg(if focused {
                Color::Cyan
            } else {
                Color::DarkGray
            }));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.is_empty() {
            return None;
        }
        match &mut self.content {
            Content::Text(text) => {
                text.draw(frame, inner);
                None
            }
            Content::Image(image) => {
                let [info, image_area] =
                    Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
                frame.render_widget(Line::raw(image.information()), info);
                (!image_area.is_empty()).then_some(image_area)
            }
        }
    }

    pub fn draw_popup(&mut self, frame: &mut Frame, area: Rect) -> Option<Rect> {
        if area.width < 6 || area.height < 3 {
            return None;
        }
        let [area] = Layout::horizontal([Constraint::Percentage(90)])
            .flex(Flex::Center)
            .areas(area);
        let [area] = Layout::vertical([Constraint::Percentage(90)])
            .flex(Flex::Center)
            .areas(area);
        frame.render_widget(Clear, area);
        self.draw(frame, area, true)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn reports_binary_and_oversized_text_files() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("binary");
        fs::write(&binary, [0, 255, 1]).unwrap();
        let error = Preview::open(&binary, None, None).err().unwrap();
        assert!(error.to_string().contains("Binary files"));
        let large = directory.path().join("large.txt");
        File::create(&large)
            .unwrap()
            .set_len(4 * 1024 * 1024 + 1)
            .unwrap();
        let error = Preview::open(&large, None, None).err().unwrap();
        assert!(error.to_string().contains("4 MiB"));
    }
}

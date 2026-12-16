use std::{
    ffi::OsStr,
    io::{self, BufRead, BufReader},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::Result;

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Cell {
    pub text: String,
    pub link: Option<usize>,
    pub continuation: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Snapshot {
    width: u16,
    height: u16,
    cells: Vec<Cell>,
    urls: Vec<String>,
}

impl Snapshot {
    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    pub fn cell(&self, x: u16, y: u16) -> &Cell {
        &self.cells[usize::from(y) * usize::from(self.width) + usize::from(x)]
    }

    pub fn url(&self, x: u16, y: u16) -> Option<&str> {
        self.cell(x, y).link.map(|index| self.urls[index].as_str())
    }
}

#[derive(Deserialize)]
struct Frame {
    #[serde(rename = "type")]
    kind: String,
    full: Option<bool>,
    width: Option<u16>,
    height: Option<u16>,
    bytes: Option<String>,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct LayoutResponse {
    result: LayoutResult,
}

#[derive(Deserialize)]
struct LayoutResult {
    layout: PaneLayout,
}

#[derive(Deserialize)]
struct PaneLayout {
    panes: Vec<PaneRect>,
}

#[derive(Deserialize)]
struct PaneRect {
    pane_id: String,
    rect: Viewport,
}

#[derive(Deserialize)]
struct Viewport {
    width: u16,
    height: u16,
}

fn viewport(binary: &OsStr, pane: &str) -> Result<(u16, u16)> {
    let output = Command::new(binary)
        .args(["pane", "layout", "--pane", pane])
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "herdr pane layout failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let layout: LayoutResponse = serde_json::from_slice(&output.stdout)?;
    layout
        .result
        .layout
        .panes
        .into_iter()
        .find(|entry| entry.pane_id == pane)
        .map(|entry| (entry.rect.width, entry.rect.height))
        .ok_or_else(|| format!("Pane {pane} is missing from its layout").into())
}

pub fn capture(binary: &OsStr, pane: &str, original_size: Option<(u16, u16)>) -> Result<Snapshot> {
    // Herdr's overlay adds a backing split to the layout. Keep the source's
    // original projection when refreshing through that overlay.
    let (width, height) = match original_size {
        Some(size) => size,
        None => viewport(binary, pane)?,
    };
    let mut observer = Command::new(binary)
        .args([
            "terminal",
            "session",
            "observe",
            pane,
            "--cols",
            &width.to_string(),
            "--rows",
            &height.to_string(),
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = observer.stdout.take().expect("observer stdout was piped");
    let (send, receive) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = send.send(result);
    });
    let line = receive.recv_timeout(Duration::from_secs(5));
    let _ = observer.kill();
    observer.wait()?;
    reader
        .join()
        .map_err(|_| io::Error::other("Observer reader stopped"))?;
    let line =
        line.map_err(|_| io::Error::other("Timed out waiting for Herdr's first frame"))??;
    if line.is_empty() {
        return Err("Herdr closed the observer before sending a frame".into());
    }
    let frame: Frame = serde_json::from_str(&line)?;
    if frame.kind != "terminal.frame" || frame.full != Some(true) {
        return Err(frame
            .reason
            .unwrap_or_else(|| "Expected a full terminal frame".into())
            .into());
    }
    let bytes = STANDARD.decode(frame.bytes.ok_or("Frame is missing its ANSI data")?)?;
    parse_frame(
        frame.width.ok_or("Frame is missing its width")?,
        frame.height.ok_or("Frame is missing its height")?,
        &String::from_utf8_lossy(&bytes),
    )
}

pub(crate) fn parse_frame(width: u16, height: u16, ansi: &str) -> Result<Snapshot> {
    if width == 0 || height == 0 {
        return Err("Frame has an empty viewport".into());
    }
    let tokens = Regex::new(concat!(
        r"\x1b\]([^\x07\x1b]*)(?:\x07|\x1b\\)|",
        r"\x1b\[([0-?]*)([ -/]*)([@-~])|",
        r"(?s:\x1b[P_^X].*?\x1b\\)|\x1b[ -/]*[@-~]|\r|\n|[^\x00-\x1f\x7f]+"
    ))?;
    let mut cells = vec![Cell::default(); usize::from(width) * usize::from(height)];
    let mut urls = Vec::new();
    let (mut col, mut row) = (0u16, 0u16);
    let mut link = None;
    for token in tokens.captures_iter(ansi) {
        let raw = &token[0];
        if let Some(osc) = token.get(1) {
            if let Some(("8", _, target)) = split_osc(osc.as_str()) {
                link = (!target.is_empty()).then(|| {
                    if let Some(index) = urls.iter().position(|url| url == target) {
                        index
                    } else {
                        urls.push(target.to_owned());
                        urls.len() - 1
                    }
                });
            }
        } else if let (Some(params), Some(intermediate), Some(command)) =
            (token.get(2), token.get(3), token.get(4))
        {
            if !intermediate.is_empty() {
                continue;
            }
            let mut params = params.as_str().split(';');
            let count = params.next().unwrap_or_default();
            if !count.bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            let count = count.parse::<u16>().unwrap_or(1).max(1);
            match command.as_str() {
                "H" | "f" => {
                    row = (count - 1).min(height - 1);
                    let column = params.next().and_then(|value| value.parse::<u16>().ok());
                    col = column.unwrap_or(1).saturating_sub(1).min(width - 1);
                }
                "C" => col = col.saturating_add(count).min(width),
                "G" => col = (count - 1).min(width - 1),
                "X" => {
                    let start = usize::from(row) * usize::from(width);
                    let end = col.saturating_add(count).min(width);
                    cells[start + usize::from(col)..start + usize::from(end)].fill(Cell::default());
                }
                _ => {}
            }
        } else {
            match raw {
                "\r" => col = 0,
                "\n" => row = row.saturating_add(1).min(height - 1),
                _ if !raw.starts_with('\x1b') => {
                    for grapheme in raw.graphemes(true) {
                        let size = grapheme.width() as u16;
                        if size == 0 || size > width - col {
                            continue;
                        }
                        let index = usize::from(row) * usize::from(width) + usize::from(col);
                        cells[index] = Cell {
                            text: grapheme.into(),
                            link,
                            continuation: false,
                        };
                        for offset in 1..usize::from(size) {
                            cells[index + offset] = Cell {
                                text: String::new(),
                                link,
                                continuation: true,
                            };
                        }
                        col += size;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(Snapshot {
        width,
        height,
        cells,
        urls,
    })
}

fn split_osc(value: &str) -> Option<(&str, &str, &str)> {
    let (command, rest) = value.split_once(';')?;
    let (params, target) = rest.split_once(';')?;
    Some((command, params, target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_osc8_per_display_cell() {
        let url = "https://example.org/path;a";
        let ansi = format!(
            "\x1b[2;3H\x1b]8;id=test;{url}\x1b\\详情\x1b]8;;\x07!\x1b[4;1H\x1b]8;;https://example.net\x07Next"
        );
        let snapshot = parse_frame(20, 4, &ansi).unwrap();
        assert_eq!(snapshot.cell(2, 1).text, "详");
        assert!(snapshot.cell(3, 1).continuation);
        assert_eq!(snapshot.url(5, 1), Some(url));
        assert_eq!(snapshot.cell(6, 1).text, "!");
        assert_eq!(snapshot.url(6, 1), None);
        assert_eq!(snapshot.url(0, 3), Some("https://example.net"));
    }
}

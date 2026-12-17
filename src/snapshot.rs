//! ANSI and observed terminal capture with display-cell coordinates and hyperlink state.

use std::{
    collections::HashMap,
    ffi::OsStr,
    io::{self, BufRead, BufReader},
    process::{Command, Stdio},
    sync::{LazyLock, mpsc},
    thread,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use ratatui::{
    buffer::CellWidth,
    style::{Color, Modifier, Style},
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::{Result, herdr::Socket};

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Cell {
    pub text: String,
    pub link: Option<usize>,
    pub continuation: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    style: u16,
}

#[derive(Deserialize, Serialize)]
pub struct Snapshot {
    width: u16,
    height: u16,
    cells: Vec<Cell>,
    urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    styles: Vec<CellStyle>,
}

impl Snapshot {
    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    pub fn cell(&self, x: u16, y: u16) -> &Cell {
        &self.cells[usize::from(y) * usize::from(self.width) + usize::from(x)]
    }

    pub fn style(&self, cell: &Cell) -> Style {
        cell.style
            .checked_sub(1)
            .and_then(|id| self.styles.get(usize::from(id)))
            .copied()
            .unwrap_or_default()
            .render()
    }

    pub fn url(&self, x: u16, y: u16) -> Option<&str> {
        self.cell(x, y).link.map(|index| self.urls[index].as_str())
    }
}

fn is_zero(value: &u16) -> bool {
    *value == 0
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
struct CellStyle {
    fg: Option<SgrColor>,
    bg: Option<SgrColor>,
    modifiers: u16,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
enum SgrColor {
    Ansi(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl SgrColor {
    fn render(self) -> Color {
        match self {
            Self::Indexed(index) => Color::Indexed(index),
            Self::Rgb(r, g, b) => Color::Rgb(r, g, b),
            Self::Ansi(index) => [
                Color::Black,
                Color::Red,
                Color::Green,
                Color::Yellow,
                Color::Blue,
                Color::Magenta,
                Color::Cyan,
                Color::Gray,
                Color::DarkGray,
                Color::LightRed,
                Color::LightGreen,
                Color::LightYellow,
                Color::LightBlue,
                Color::LightMagenta,
                Color::LightCyan,
                Color::White,
            ]
            .get(usize::from(index))
            .copied()
            .unwrap_or(Color::Reset),
        }
    }
}

impl CellStyle {
    fn render(self) -> Style {
        Style::new()
            .fg(self.fg.map_or(Color::Reset, SgrColor::render))
            .bg(self.bg.map_or(Color::Reset, SgrColor::render))
            .add_modifier(Modifier::from_bits_truncate(self.modifiers))
    }

    fn apply_sgr(&mut self, params: &str) {
        let mut params = params.split(';');
        while let Some(param) = params.next() {
            let mut fields = param.split(':');
            let code = fields.next().unwrap_or_default();
            match code {
                "" | "0" => *self = Self::default(),
                "1" => self.modifiers |= Modifier::BOLD.bits(),
                "2" => self.modifiers |= Modifier::DIM.bits(),
                "3" => self.modifiers |= Modifier::ITALIC.bits(),
                "4" if fields.next() == Some("0") => self.modifiers &= !Modifier::UNDERLINED.bits(),
                "4" => self.modifiers |= Modifier::UNDERLINED.bits(),
                "5" => self.modifiers |= Modifier::SLOW_BLINK.bits(),
                "6" => self.modifiers |= Modifier::RAPID_BLINK.bits(),
                "7" => self.modifiers |= Modifier::REVERSED.bits(),
                "8" => self.modifiers |= Modifier::HIDDEN.bits(),
                "9" => self.modifiers |= Modifier::CROSSED_OUT.bits(),
                "21" => self.modifiers |= Modifier::UNDERLINED.bits(),
                "22" => self.modifiers &= !(Modifier::BOLD | Modifier::DIM).bits(),
                "23" => self.modifiers &= !Modifier::ITALIC.bits(),
                "24" => self.modifiers &= !Modifier::UNDERLINED.bits(),
                "25" => self.modifiers &= !(Modifier::SLOW_BLINK | Modifier::RAPID_BLINK).bits(),
                "27" => self.modifiers &= !Modifier::REVERSED.bits(),
                "28" => self.modifiers &= !Modifier::HIDDEN.bits(),
                "29" => self.modifiers &= !Modifier::CROSSED_OUT.bits(),
                "39" => self.fg = None,
                "49" => self.bg = None,
                "38" | "48" | "58" => {
                    let color = if let Some(mode) = fields.next() {
                        if mode == "2" && fields.clone().count() == 4 {
                            fields.next(); // Optional color-space ID.
                        }
                        extended_color(mode, &mut fields)
                    } else {
                        params
                            .next()
                            .and_then(|mode| extended_color(mode, &mut params))
                    };
                    if let Some(color) = color {
                        match code {
                            "38" => self.fg = Some(color),
                            "48" => self.bg = Some(color),
                            _ => {}
                        }
                    }
                }
                _ => match code.parse::<u8>() {
                    Ok(code @ 30..=37) => self.fg = Some(SgrColor::Ansi(code - 30)),
                    Ok(code @ 40..=47) => self.bg = Some(SgrColor::Ansi(code - 40)),
                    Ok(code @ 90..=97) => self.fg = Some(SgrColor::Ansi(code - 90 + 8)),
                    Ok(code @ 100..=107) => self.bg = Some(SgrColor::Ansi(code - 100 + 8)),
                    _ => {}
                },
            }
        }
    }
}

fn extended_color<'a>(
    mode: &str,
    channels: &mut impl Iterator<Item = &'a str>,
) -> Option<SgrColor> {
    match mode {
        "5" => Some(SgrColor::Indexed(channels.next()?.parse().ok()?)),
        "2" => {
            let (r, g, b) = (channels.next()?, channels.next()?, channels.next()?);
            Some(SgrColor::Rgb(
                r.parse().ok()?,
                g.parse().ok()?,
                b.parse().ok()?,
            ))
        }
        _ => None,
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
pub struct LayoutResult {
    pub layout: PaneLayout,
}

#[derive(Deserialize)]
pub struct PaneLayout {
    area: Viewport,
    zoomed: bool,
    focused_pane_id: Option<String>,
    panes: Vec<PaneRect>,
}

#[derive(Deserialize)]
struct PaneRect {
    pane_id: String,
    focused: Option<bool>,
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
    viewport_from_layout(&output.stdout, pane)
}

fn viewport_from_layout(response: &[u8], pane: &str) -> Result<(u16, u16)> {
    let layout = serde_json::from_slice::<LayoutResponse>(response)?
        .result
        .layout;
    layout
        .size_for(pane)
        .ok_or_else(|| format!("Pane {pane} is missing from its layout").into())
}

impl PaneLayout {
    pub fn size_for(&self, pane: &str) -> Option<(u16, u16)> {
        let entry = self.panes.iter().find(|entry| entry.pane_id == pane)?;
        let focused = entry.focused == Some(true) || self.focused_pane_id.as_deref() == Some(pane);
        // Split rectangles retain their unzoomed sizes. The focused zoomed pane fills
        // the layout area, which is the grid the overlay must align with.
        let viewport = if self.zoomed && focused {
            &self.area
        } else {
            &entry.rect
        };
        Some((viewport.width, viewport.height))
    }
}

#[derive(Deserialize)]
struct PaneReadResult {
    read: PaneRead,
}

#[derive(Deserialize)]
struct PaneRead {
    text: String,
    #[serde(default)]
    truncated: bool,
}

pub fn read_visible(socket: &Socket, pane: &str, size: (u16, u16)) -> Result<Snapshot> {
    let result: PaneReadResult = socket.request(
        "pane.read",
        serde_json::json!({
            "pane_id": pane, "source": "visible", "format": "ansi"
        }),
    )?;
    if result.read.truncated {
        return Err("Herdr truncated the visible pane snapshot".into());
    }
    parse_visible(size, &result.read.text)
}

fn parse_visible((width, height): (u16, u16), ansi: &str) -> Result<Snapshot> {
    parse_ansi(width, height, ansi, true)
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
    parse_ansi(width, height, ansi, false)
}

fn parse_ansi(width: u16, height: u16, ansi: &str, visible_text: bool) -> Result<Snapshot> {
    if width == 0 || height == 0 {
        return Err("Frame has an empty viewport".into());
    }
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\x1b\]([^\x07\x1b]*)(?:\x07|\x1b\\)|",
            r"\x1b\[([0-?]*)([ -/]*)([@-~])|",
            r"(?s:\x1b[P_^X].*?\x1b\\)|\x1b[ -/]*[@-~]|\r|\n|[^\x00-\x1f\x7f]+"
        ))
        .expect("valid ANSI token pattern")
    });
    let mut cells = vec![Cell::default(); usize::from(width) * usize::from(height)];
    let mut urls = Vec::new();
    let mut styles = Vec::new();
    let mut style_ids = HashMap::from([(CellStyle::default(), 0)]);
    let mut rendition = CellStyle::default();
    let mut style = 0;
    let (mut col, mut row) = (0u16, 0u16);
    let mut link = None;
    for token in TOKENS.captures_iter(ansi) {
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
            if command.as_str() == "m" {
                rendition.apply_sgr(params.as_str());
                style = *style_ids.entry(rendition).or_insert_with(|| {
                    let Ok(id) = u16::try_from(styles.len() + 1) else {
                        return 0;
                    };
                    styles.push(rendition);
                    id
                });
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
                "J" if count == 2 => cells.fill(Cell {
                    style,
                    ..Cell::default()
                }),
                "X" => {
                    let start = usize::from(row) * usize::from(width);
                    let end = col.saturating_add(count).min(width);
                    cells[start + usize::from(col)..start + usize::from(end)].fill(Cell {
                        style,
                        ..Cell::default()
                    });
                }
                _ => {}
            }
        } else {
            match raw {
                "\r" => col = 0,
                "\n" if visible_text => {
                    if row == height - 1 {
                        break;
                    }
                    row += 1;
                    col = 0;
                }
                "\n" => row = row.saturating_add(1).min(height - 1),
                _ if !raw.starts_with('\x1b') => {
                    for grapheme in raw.graphemes(true) {
                        let size = grapheme.cell_width();
                        if size == 0 || size > width - col {
                            continue;
                        }
                        let index = usize::from(row) * usize::from(width) + usize::from(col);
                        cells[index] = Cell {
                            text: grapheme.into(),
                            link,
                            continuation: false,
                            style,
                        };
                        for offset in 1..usize::from(size) {
                            cells[index + offset] = Cell {
                                text: String::new(),
                                link,
                                continuation: true,
                                style,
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
        styles,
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
    fn uses_the_tab_area_only_for_the_focused_zoomed_pane() {
        let mut response = serde_json::json!({
            "result": { "layout": {
                "zoomed": true,
                "area": { "width": 108, "height": 44 },
                "panes": [
                    { "pane_id": "w1:p1", "focused": true, "rect": { "width": 14, "height": 44 } },
                    { "pane_id": "w1:p2", "rect": { "width": 94, "height": 44 } }
                ]
            } }
        });
        let size = |response: &serde_json::Value, id| {
            viewport_from_layout(&serde_json::to_vec(response).unwrap(), id).unwrap()
        };
        assert_eq!(size(&response, "w1:p1"), (108, 44));
        assert_eq!(size(&response, "w1:p2"), (94, 44));
        response["result"]["layout"]["panes"][0]["focused"] = false.into();
        response["result"]["layout"]["focused_pane_id"] = "w1:p1".into();
        assert_eq!(size(&response, "w1:p1"), (108, 44));
        response["result"]["layout"]["zoomed"] = false.into();
        assert_eq!(size(&response, "w1:p1"), (14, 44));
        assert!(viewport_from_layout(&serde_json::to_vec(&response).unwrap(), "missing").is_err());
    }

    #[test]
    fn parses_visible_text_from_row_zero_with_line_breaks_and_sgr() {
        let ansi = "\x1b[38;5;202mTOP\x1b[0m\r\n\n  \x1b[48;2;1;2;3m界\x1b[0m\nLAST\nOVERFLOW";
        let snapshot = parse_visible((12, 4), ansi).unwrap();
        assert_eq!(snapshot.cell(0, 0).text, "T");
        assert_eq!(
            snapshot.style(snapshot.cell(0, 0)).fg,
            Some(Color::Indexed(202))
        );
        assert_eq!(snapshot.cell(0, 1).text, "");
        assert_eq!(snapshot.cell(2, 2).text, "界");
        assert!(snapshot.cell(3, 2).continuation);
        assert_eq!(
            snapshot.style(snapshot.cell(2, 2)).bg,
            Some(Color::Rgb(1, 2, 3))
        );
        assert_eq!(snapshot.cell(0, 3).text, "L");
        assert_eq!(snapshot.cell(4, 3).text, "");

        let leading_blank = parse_visible((8, 2), "\r\n  text").unwrap();
        assert!(leading_blank.cell(0, 0).text.is_empty());
        assert_eq!(leading_blank.cell(2, 1).text, "t");
    }

    #[test]
    fn preserves_sgr_colors_and_modifiers_per_cell() {
        let ansi = concat!(
            "\x1b[1;2;3;4;7;31;104mA",
            "\x1b[22;23;24;27;38;5;202;48;2;1;2;3m界",
            "\x1b[38:2::9:8:7;48:5:105mC",
            "\x1b[39;49mD\x1b[97;40mE\x1b[mF",
            "\x1b[31;104;1;2;3;4;7mG\x1b[0mH"
        );
        let snapshot = parse_frame(12, 2, ansi).unwrap();
        let style = |x| snapshot.style(snapshot.cell(x, 0));
        assert_eq!(style(0).fg, Some(Color::Red));
        assert_eq!(style(0).bg, Some(Color::LightBlue));
        assert_eq!(
            style(0).add_modifier,
            Modifier::BOLD
                | Modifier::DIM
                | Modifier::ITALIC
                | Modifier::UNDERLINED
                | Modifier::REVERSED
        );
        assert_eq!(style(1).fg, Some(Color::Indexed(202)));
        assert_eq!(style(1).bg, Some(Color::Rgb(1, 2, 3)));
        assert_eq!(style(1).add_modifier, Modifier::empty());
        assert!(snapshot.cell(2, 0).continuation);
        assert_eq!(style(1), style(2));
        assert_eq!(style(3).fg, Some(Color::Rgb(9, 8, 7)));
        assert_eq!(style(3).bg, Some(Color::Indexed(105)));
        assert_eq!(style(4), CellStyle::default().render());
        assert_eq!(style(5).fg, Some(Color::White));
        assert_eq!(style(5).bg, Some(Color::Black));
        assert_eq!(style(6), style(8));
        assert_eq!(snapshot.cell(0, 0).style, snapshot.cell(7, 0).style);
        let restored: Snapshot =
            serde_json::from_slice(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
        assert_eq!(restored.style(restored.cell(3, 0)), style(3));
    }

    #[test]
    fn styles_erase_cells_and_accepts_snapshots_without_a_style_table() {
        let snapshot = parse_frame(5, 1, "ABCDE\x1b[2G\x1b[46m\x1b[2X").unwrap();
        assert_eq!(snapshot.cell(1, 0).text, "");
        assert_eq!(snapshot.style(snapshot.cell(2, 0)).bg, Some(Color::Cyan));
        assert_eq!(snapshot.cell(3, 0).text, "D");
        let legacy: Snapshot = serde_json::from_str(
            r#"{"width":1,"height":1,"cells":[{"text":"X","link":null,"continuation":false}],"urls":[]}"#,
        ).unwrap();
        assert_eq!(
            legacy.style(legacy.cell(0, 0)),
            CellStyle::default().render()
        );
    }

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

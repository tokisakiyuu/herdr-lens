use std::{
    io::{self, Cursor, Write},
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::{
    cursor::{MoveTo, RestorePosition, SavePosition},
    queue,
    terminal::window_size,
};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, imageops::FilterType};
use ratatui::layout::Rect;

use crate::Result;

const CHUNK_SIZE: usize = 4096;
const MAX_PIXELS: u64 = 16_000_000;
static NEXT_IMAGE_ID: AtomicU32 = AtomicU32::new(1);

pub(super) fn identify(path: &Path, header: &[u8]) -> Option<ImageFormat> {
    image::guess_format(header)
        .ok()
        .filter(|format| supported(*format))
        .or_else(|| {
            ImageFormat::from_path(path)
                .ok()
                .filter(|format| supported(*format))
        })
}

fn supported(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::Gif
            | ImageFormat::WebP
            | ImageFormat::Bmp
            | ImageFormat::Ico
    )
}

pub(in crate::ui) struct Picture {
    id: u32,
    source: DynamicImage,
    format: ImageFormat,
    file_size: usize,
}

impl Picture {
    pub(super) fn decode(bytes: Vec<u8>, format: ImageFormat) -> Result<Self> {
        let size = bytes.len();
        let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let decoder = reader.into_decoder()?;
        let (width, height) = decoder.dimensions();
        if width == 0 || height == 0 {
            return Err("Image has an empty canvas".into());
        }
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            return Err("Image preview supports images up to 16 megapixels".into());
        }
        let source = DynamicImage::from_decoder(decoder)?;
        Ok(Self {
            id: NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed),
            source,
            format,
            file_size: size,
        })
    }

    pub(super) fn information(&self) -> String {
        let format = self.format.extensions_str()[0].to_ascii_uppercase();
        let size = if self.file_size < 1024 {
            format!("{} B", self.file_size)
        } else {
            format!("{:.1} KiB", self.file_size as f64 / 1024.0)
        };
        format!(
            "{} × {}  ·  {format}  ·  {size}",
            self.source.width(),
            self.source.height()
        )
    }

    fn placement(&self, area: Rect, cell: CellPixels) -> Option<Placement> {
        if area.is_empty() {
            return None;
        }
        let width = u32::from(area.width) * cell.width;
        let height = u32::from(area.height) * cell.height;
        let (width, height) = fit((self.source.width(), self.source.height()), (width, height));
        let cols = width.div_ceil(cell.width) as u16;
        let rows = height.div_ceil(cell.height) as u16;
        let pixels = (u32::from(cols) * cell.width, u32::from(rows) * cell.height);
        Some(Placement {
            rect: Rect::new(
                area.x + (area.width - cols) / 2,
                area.y + (area.height - rows) / 2,
                cols,
                rows,
            ),
            pixels: fit(pixels, (pixels.0.min(1536), pixels.1.min(1536))),
            id: self.id,
        })
    }

    fn png(&self, (width, height): (u32, u32)) -> io::Result<Vec<u8>> {
        let resized = self
            .source
            .resize(width, height, FilterType::Triangle)
            .into_rgba8();
        let mut canvas = image::RgbaImage::new(width, height);
        image::imageops::replace(
            &mut canvas,
            &resized,
            i64::from((width - resized.width()) / 2),
            i64::from((height - resized.height()) / 2),
        );
        let mut png = Cursor::new(Vec::new());
        canvas
            .write_to(&mut png, ImageFormat::Png)
            .map_err(io::Error::other)?;
        Ok(png.into_inner())
    }
}

fn fit((width, height): (u32, u32), (max_w, max_h): (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(max_w) / f64::from(width)).min(f64::from(max_h) / f64::from(height));
    (
        ((f64::from(width) * scale).round() as u32).clamp(1, max_w),
        ((f64::from(height) * scale).round() as u32).clamp(1, max_h),
    )
}

#[derive(Clone, Copy)]
struct CellPixels {
    width: u32,
    height: u32,
}

impl CellPixels {
    fn measure() -> Self {
        if let Ok(size) = window_size()
            && size.columns > 0
            && size.rows > 0
            && size.width >= size.columns
            && size.height >= size.rows
        {
            return Self {
                width: u32::from(size.width) / u32::from(size.columns),
                height: u32::from(size.height) / u32::from(size.rows),
            };
        }
        Self {
            width: 8,
            height: 16,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Placement {
    rect: Rect,
    pixels: (u32, u32),
    id: u32,
}

pub(in crate::ui) struct KittyOutput<W: Write> {
    writer: W,
    active: Option<Placement>,
    cell: CellPixels,
}

impl<W: Write> KittyOutput<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            active: None,
            cell: CellPixels::measure(),
        }
    }

    pub fn resize(&mut self) -> io::Result<()> {
        self.clear()?;
        self.cell = CellPixels::measure();
        Ok(())
    }

    pub fn show(&mut self, image: Option<(&Picture, Rect)>) -> io::Result<()> {
        let next =
            image.and_then(|(image, area)| image.placement(area, self.cell).map(|p| (image, p)));
        if self.active == next.map(|(_, placement)| placement) {
            return Ok(());
        }
        self.clear()?;
        if let Some((image, placement)) = next {
            let png = image.png(placement.pixels)?;
            let rect = placement.rect;
            // Register before writing so a partial transmission can still be cleaned up.
            self.active = Some(placement);
            queue!(self.writer, SavePosition, MoveTo(rect.x, rect.y))?;
            self.writer
                .write_all(&transmission(&png, rect.width, rect.height, placement.id))?;
            queue!(self.writer, RestorePosition)?;
            self.writer.flush()?;
        }
        Ok(())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        if let Some(active) = self.active {
            self.writer.write_all(clear_sequence())?;
            // Release the pixel data retained by the lowercase delete command.
            write!(self.writer, "\x1b_Ga=d,d=I,i={},q=2\x1b\\", active.id)?;
            self.writer.flush()?;
            self.active = None;
        }
        Ok(())
    }
}

impl<W: Write> Drop for KittyOutput<W> {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

fn clear_sequence() -> &'static [u8] {
    b"\x1b_Ga=d,d=a,q=2\x1b\\"
}

fn transmission(png: &[u8], cols: u16, rows: u16, id: u32) -> Vec<u8> {
    let encoded = STANDARD.encode(png);
    let mut result = Vec::new();
    let mut chunks = encoded.as_bytes().chunks(CHUNK_SIZE).peekable();
    let mut first = true;
    while let Some(chunk) = chunks.next() {
        result.extend_from_slice(b"\x1b_G");
        if first {
            write!(result, "a=T,f=100,c={cols},r={rows},i={id},q=2,C=1,").unwrap();
            first = false;
        }
        write!(result, "m={};", u8::from(chunks.peek().is_some())).unwrap();
        result.extend_from_slice(chunk);
        result.extend_from_slice(b"\x1b\\");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        let mut output = Cursor::new(Vec::new());
        DynamicImage::new_rgba8(2, 2)
            .write_to(&mut output, ImageFormat::Png)
            .unwrap();
        output.into_inner()
    }

    #[test]
    fn identifies_images_by_magic_or_supported_extension() {
        assert_eq!(
            identify(Path::new("README"), &png()),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            identify(Path::new("wrong.gif"), &png()),
            Some(ImageFormat::Png)
        );
        for (name, format) in [
            ("x.JPG", ImageFormat::Jpeg),
            ("x.gif", ImageFormat::Gif),
            ("x.webp", ImageFormat::WebP),
            ("x.bmp", ImageFormat::Bmp),
            ("x.ico", ImageFormat::Ico),
        ] {
            assert_eq!(identify(Path::new(name), b""), Some(format));
        }
        assert_eq!(identify(Path::new("x.rs"), b"fn main() {}"), None);
        assert!(Picture::decode(b"bad".to_vec(), ImageFormat::Png).is_err());
    }

    #[test]
    fn splits_base64_at_4096_bytes_and_marks_the_last_apc() {
        let data = vec![0xCA; 6145];
        let wire = String::from_utf8(transmission(&data, 20, 10, 42)).unwrap();
        let parts: Vec<_> = wire.split_terminator("\x1b\\").collect();
        assert_eq!(parts.len(), 3);
        assert!(parts[0].starts_with("\x1b_Ga=T,f=100,c=20,r=10,i=42,q=2,C=1,m=1;"));
        assert!(parts[1].starts_with("\x1b_Gm=1;"));
        assert!(parts[2].starts_with("\x1b_Gm=0;"));
        let payloads: Vec<_> = parts
            .iter()
            .map(|part| part.split_once(';').unwrap().1)
            .collect();
        assert_eq!(
            payloads.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [4096, 4096, 4]
        );
        assert_eq!(STANDARD.decode(payloads.concat()).unwrap(), data);

        let exact = String::from_utf8(transmission(&vec![0; 3072], 1, 1, 1)).unwrap();
        assert!(exact.contains("m=0;"));
        assert_eq!(exact.matches("\x1b_G").count(), 1);
    }

    #[test]
    fn clears_changed_placements_and_skips_identical_frames() {
        let picture = Picture::decode(png(), ImageFormat::Png).unwrap();
        let mut wire = Vec::new();
        {
            let mut graphics = KittyOutput::new(&mut wire);
            graphics.cell = CellPixels {
                width: 8,
                height: 16,
            };
            let area = Rect::new(1, 2, 10, 10);
            let placement = picture.placement(area, graphics.cell).unwrap();
            assert_eq!(placement.rect, Rect::new(1, 4, 10, 5));
            assert_eq!(placement.pixels, (80, 80));
            graphics.show(Some((&picture, area))).unwrap();
            graphics.show(Some((&picture, area))).unwrap();
            graphics
                .show(Some((&picture, Rect::new(3, 2, 8, 10))))
                .unwrap();
            graphics.show(None).unwrap();
        }
        let wire = String::from_utf8(wire).unwrap();
        assert_eq!(wire.matches("a=T,f=100").count(), 2);
        assert_eq!(clear_sequence(), b"\x1b_Ga=d,d=a,q=2\x1b\\");
        assert_eq!(
            wire.matches(std::str::from_utf8(clear_sequence()).unwrap())
                .count(),
            2
        );
    }
}

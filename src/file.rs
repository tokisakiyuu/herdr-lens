//! Shared file classification and text decoding limits for previews.

use std::path::Path;

use image::ImageFormat;

pub const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;

pub fn image_format(path: &Path, header: &[u8]) -> Option<ImageFormat> {
    let supported = |format| {
        matches!(
            format,
            ImageFormat::Png
                | ImageFormat::Jpeg
                | ImageFormat::Gif
                | ImageFormat::WebP
                | ImageFormat::Bmp
                | ImageFormat::Ico
        )
    };
    image::guess_format(header)
        .ok()
        .filter(|&format| supported(format))
        .or_else(|| {
            ImageFormat::from_path(path)
                .ok()
                .filter(|&format| supported(format))
        })
}

pub fn as_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        None
    } else {
        std::str::from_utf8(bytes).ok()
    }
}

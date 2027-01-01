//! Small copies of picture files.

use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use std::path::Path;

/// Whoever wants to see a larger file has to open it.
const LARGEST: u64 = 200 << 20;

/// A picture that fits into a square: the width, the height and four bytes for every
/// pixel. A smaller one stays as it is. `None` if the file is no picture that can be read.
pub fn thumbnail(path: &Path, side: u32) -> Option<(u32, u32, Vec<u8>)> {
    if std::fs::metadata(path).ok()?.len() > LARGEST {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    // Cameras write beside the picture how they were held.
    let turned = decoder.orientation().ok();
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    if picture.width() > side || picture.height() > side {
        picture = picture.thumbnail(side, side);
    }
    if let Some(turned) = turned {
        picture.apply_orientation(turned);
    }
    let picture = picture.into_rgba8();
    Some((picture.width(), picture.height(), picture.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        let dir = tempfile::tempdir().unwrap();
        for (name, width, height, wanted) in
            [("wide.png", 400, 100, (100, 25)), ("high.jpg", 90, 300, (30, 100)), ("small.bmp", 20, 10, (20, 10))]
        {
            let path = dir.path().join(name);
            image::RgbImage::from_pixel(width, height, image::Rgb([200, 100, 50])).save(&path).unwrap();
            let (w, h, pixels) = thumbnail(&path, 100).unwrap();
            assert_eq!(((w, h), pixels.len()), (wanted, (w * h * 4) as usize), "{name}");
            assert!(pixels[0].abs_diff(200) < 6 && pixels[2].abs_diff(50) < 6 && pixels[3] == 255, "{name}");
        }
        let text = dir.path().join("text.png");
        std::fs::write(&text, "no picture at all").unwrap();
        assert!(thumbnail(&text, 100).is_none());
        assert!(thumbnail(&dir.path().join("none.png"), 100).is_none());
    }
}

//! The pictures of a document. A presentation may have hundreds of megabytes of
//! them, so they are read only when a page with them is drawn.

use crate::package::{read, Archive, PART_LIMIT};
use image::{ColorType, DynamicImage, ImageFormat, ImageReader};
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// A picture as the pages see it: where it is and how large it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// Tells the loader of the pictures what to bring.
    pub key: String,
    pub width: u32,
    pub height: u32,
    pub alpha: bool,
}

/// Pictures inside of others stay in the memory, but not more than this.
const KEPT_LIMIT: usize = 256 << 20;

/// The documents that are open.
static OPEN: Mutex<Vec<Weak<Media>>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

/// The file with the pictures; it has to be kept as long as they are needed.
pub struct Media {
    id: u64,
    archive: Arc<Archive>,
    /// Pictures that were parts of others.
    own: Mutex<Vec<Arc<Vec<u8>>>>,
}

pub enum Picture {
    /// The whole file, as others can decode it better.
    Jpeg(Vec<u8>),
    /// One or three values for a pixel.
    Pixels { data: Vec<u8>, alpha: Option<Vec<u8>>, width: u32, height: u32 },
}

impl Media {
    pub fn new(archive: Arc<Archive>) -> Arc<Media> {
        let media = Arc::new(Media { id: NEXT.fetch_add(1, Ordering::Relaxed), archive, own: Mutex::default() });
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|m| m.strong_count() > 0);
        open.push(Arc::downgrade(&media));
        media
    }

    pub fn source(&self, number: usize, (width, height, alpha): (u32, u32, bool)) -> Source {
        Source { key: format!("{} {number}", self.id), width, height, alpha }
    }

    /// Keeps a picture that is no file of the archive.
    pub fn keep(&self, data: Vec<u8>) -> Option<Source> {
        let (width, height, alpha) = look(&data)?;
        let mut own = self.own.lock().unwrap_or_else(PoisonError::into_inner);
        if own.iter().map(|d| d.len()).sum::<usize>() + data.len() > KEPT_LIMIT {
            return None;
        }
        own.push(Arc::new(data));
        Some(Source { key: format!("{} own{}", self.id, own.len() - 1), width, height, alpha })
    }
}

/// The size of a picture and whether it may be transparent. The beginning of
/// the file is usually enough for that.
pub fn look(data: &[u8]) -> Option<(u32, u32, bool)> {
    let reader = ImageReader::new(Cursor::new(data)).with_guessed_format().ok()?;
    let alpha = match reader.format()? {
        ImageFormat::Png => {
            let kind = data.get(25)?;
            // Colours of the palette may be transparent, too.
            let end = data.windows(4).position(|w| w == b"IDAT").unwrap_or(data.len());
            kind & 4 != 0 || data[..end].windows(4).any(|w| w == b"tRNS")
        }
        ImageFormat::Jpeg | ImageFormat::Bmp => false,
        _ => true,
    };
    let (width, height) = reader.into_dimensions().ok()?;
    (width > 0 && height > 0).then_some((width, height, alpha))
}

/// Brings a picture by the key of its source.
pub fn load(key: &[u8]) -> Option<Picture> {
    let (id, number) = std::str::from_utf8(key).ok()?.split_once(' ')?;
    let id: u64 = id.parse().ok()?;
    let media = {
        let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        open.iter().filter_map(Weak::upgrade).find(|m| m.id == id)?
    };
    if let Some(number) = number.strip_prefix("own") {
        let data = media.own.lock().unwrap_or_else(PoisonError::into_inner).get(number.parse::<usize>().ok()?)?.clone();
        return decode(data.to_vec());
    }
    decode(read(&media.archive, number.parse().ok()?, PART_LIMIT)?)
}

fn decode(data: Vec<u8>) -> Option<Picture> {
    let format = image::guess_format(&data).ok()?;
    if format == ImageFormat::Jpeg {
        return Some(Picture::Jpeg(data));
    }
    let picture = image::load_from_memory_with_format(&data, format).ok()?;
    drop(data);
    let (width, height) = (picture.width(), picture.height());
    let (data, alpha) = match picture {
        p if p.color().has_alpha() => {
            let p = p.into_rgba8().into_raw();
            let alpha = p.as_chunks::<4>().0.iter().map(|c| c[3]).collect();
            (p.as_chunks::<4>().0.iter().flat_map(|c| [c[0], c[1], c[2]]).collect(), Some(alpha))
        }
        DynamicImage::ImageLuma8(p) => (p.into_raw(), None),
        p if p.color() == ColorType::L16 => (p.into_luma8().into_raw(), None),
        p => (p.into_rgb8().into_raw(), None),
    };
    Some(Picture::Pixels { data, alpha, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(picture: DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        picture.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[test]
    fn pictures_are_recognized() {
        let clear = DynamicImage::new_rgba8(7, 5);
        assert_eq!(look(&file(clear.clone(), ImageFormat::Png)), Some((7, 5, true)));
        assert_eq!(look(&file(DynamicImage::new_rgb8(7, 5), ImageFormat::Png)), Some((7, 5, false)));
        assert_eq!(look(&file(DynamicImage::new_rgb8(7, 5), ImageFormat::Jpeg)), Some((7, 5, false)));
        assert_eq!(look(b"no picture at all"), None);
        let Some(Picture::Pixels { data, alpha, width: 7, height: 5 }) = decode(file(clear, ImageFormat::Png)) else {
            panic!()
        };
        assert_eq!((data.len(), alpha.unwrap().len()), (105, 35));
        assert!(matches!(decode(file(DynamicImage::new_rgb8(7, 5), ImageFormat::Jpeg)), Some(Picture::Jpeg(_))));
        assert!(load(b"77777 1").is_none() && load(b"").is_none());
    }
}

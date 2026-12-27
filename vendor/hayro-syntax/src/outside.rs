//! Pictures that are not in the document itself. A stream with the filter
//! `Outside` holds only a key, and the program brings the picture when it is
//! needed. Documents that are made in the memory from other files use it.

use crate::object::stream::{FilterResult, ImageColorSpace, ImageData};
#[cfg(feature = "images")]
use crate::{filter, object::Dict, object::stream::ImageDecodeParams};
use alloc::vec::Vec;
use std::sync::OnceLock;

/// A picture that was brought by the program.
#[derive(Debug)]
pub enum Picture {
    /// A JPEG file.
    Jpeg(Vec<u8>),
    /// Pixels with 8 bits for each component.
    Pixels {
        /// One (gray) or three (red, green, blue) components per pixel.
        data: Vec<u8>,
        /// One value per pixel.
        alpha: Option<Vec<u8>>,
        /// The width of the picture.
        width: u32,
        /// The height of the picture.
        height: u32,
    },
}

/// Finds a picture by its key.
pub type Loader = fn(&[u8]) -> Option<Picture>;

static LOADER: OnceLock<Loader> = OnceLock::new();

/// Sets the function that brings the pictures; only the first one is used.
pub fn set_loader(loader: Loader) {
    let _ = LOADER.set(loader);
}

#[cfg(feature = "images")]
pub(crate) fn decode(key: &[u8], params: &ImageDecodeParams) -> Option<FilterResult<'static>> {
    match LOADER.get()?(key)? {
        Picture::Jpeg(data) => filter::decode_jpeg(&data, &Dict::empty(), params),
        Picture::Pixels { data, alpha, width, height } => {
            let pixels = width as usize * height as usize;
            let color_space = match data.len().checked_div(pixels)? {
                1 => ImageColorSpace::Gray,
                3 => ImageColorSpace::Rgb,
                _ => return None,
            };
            Some(FilterResult {
                data: data.into(),
                image_data: Some(ImageData {
                    alpha,
                    color_space: Some(color_space),
                    bits_per_component: 8,
                    width,
                    height,
                }),
            })
        }
    }
}

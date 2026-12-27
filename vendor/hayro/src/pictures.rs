//! Decoded pictures that pages, sizes and threads share with each other.
//!
//! Decoding is what takes most of the time on pages with large pictures, and
//! often the same background lies under every page of a document.

use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::util::x_y_advances;
use hayro_interpret::{
    BlendMode, CacheKey, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageData,
    ImageDrawProps, InterpreterSettings, LumaData, RasterImage, SoftMask, interpret_page,
};
use hayro_interpret::font::GlyphRun;
use kurbo::{Affine, BezPath, Rect};
use rustc_hash::FxHashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use vello_cpu::Pixmap;
use vello_cpu::peniko::ImageQuality;

use crate::RenderCache;

/// Pictures with fewer pixels are decoded again every time.
const FROM: u64 = 1 << 17;
/// Pictures with more pixels are worth the help of other threads.
const HEAVY: u64 = 1 << 20;

pub(crate) struct Decoded {
    pub(crate) image: ImageData,
    pub(crate) alpha: Option<LumaData>,
}

/// A picture as it is drawn.
#[derive(Clone)]
pub(crate) struct Drawn {
    pub(crate) pixmap: Arc<Pixmap>,
    pub(crate) quality: ImageQuality,
}

#[derive(Clone)]
enum Kept {
    Decoded(Option<Arc<Decoded>>),
    Drawn(Drawn),
}

impl Kept {
    fn size(&self) -> usize {
        let image = |i: &ImageData| match i {
            ImageData::Rgb(d) => d.data.len(),
            ImageData::Luma(d) => d.data.len(),
        };
        match self {
            Self::Decoded(None) => 0,
            Self::Decoded(Some(d)) => image(&d.image) + d.alpha.as_ref().map_or(0, |a| a.data.len()),
            Self::Drawn(d) => d.pixmap.data().len() * 4,
        }
    }
}

/// The picture, its size and whether it is ready to be drawn.
type Key = (u128, u32, u32, bool);

enum Entry {
    /// Somebody is decoding it right now.
    Pending,
    Ready { kept: Kept, size: usize, seen: u64 },
}

#[derive(Default)]
struct State {
    entries: FxHashMap<Key, Entry>,
    used: usize,
    clock: u64,
}

impl State {
    fn get(&mut self, key: Key) -> Option<Kept> {
        self.clock += 1;
        match self.entries.get_mut(&key)? {
            Entry::Pending => None,
            Entry::Ready { kept, seen, .. } => {
                *seen = self.clock;
                Some(kept.clone())
            }
        }
    }

    fn put(&mut self, key: Key, kept: Kept, limit: usize) {
        self.clock += 1;
        let size = kept.size();
        self.used += size;
        let seen = self.clock;
        self.entries.insert(key, Entry::Ready { kept, size, seen });
        while self.used > limit {
            let oldest = self
                .entries
                .iter()
                .filter_map(|(key, entry)| match entry {
                    Entry::Ready { size, seen, .. } if *size > 0 => Some((*seen, *key, *size)),
                    _ => None,
                })
                .min();
            let Some((_, key, size)) = oldest else { break };
            self.entries.remove(&key);
            self.used -= size;
        }
    }
}

/// Decoded pictures of one document, for any number of threads.
pub struct Pictures {
    state: Mutex<State>,
    decoded: Condvar,
    limit: usize,
}

/// A promise to decode a picture; without it the others would wait for ever if
/// the decoder panics.
struct Claim<'a>(&'a Pictures, Key);

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        if matches!(state.entries.get(&self.1), Some(Entry::Pending)) {
            state.entries.remove(&self.1);
        }
        drop(state);
        self.0.decoded.notify_all();
    }
}

impl Pictures {
    /// The pictures together do not take more than `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self {
            state: Mutex::default(),
            decoded: Condvar::new(),
            limit,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Only a claim changes an entry that is `Pending`, so whoever waits here
    /// gets the picture or decodes it himself. Without `wait` a picture that
    /// somebody else is decoding is left to him.
    fn decode(
        &self,
        image: &RasterImage<'_>,
        target: (u32, u32),
        wait: bool,
        missed: impl FnOnce(),
    ) -> Option<Arc<Decoded>> {
        let level = image.reduction(target);
        let key = (image.cache_key(), level, 0, false);
        let mut state = self.lock();
        loop {
            match state.entries.get(&key) {
                None => break,
                Some(Entry::Pending) if !wait => return None,
                Some(Entry::Pending) => {
                    state = self
                        .decoded
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Some(Entry::Ready { .. }) => match state.get(key) {
                    Some(Kept::Decoded(decoded)) => return decoded,
                    _ => return None,
                },
            }
        }
        state.entries.insert(key, Entry::Pending);
        drop(state);
        let claim = Claim(self, key);
        missed();
        let mut decoded = None;
        image.with_rgba(
            |image, alpha| decoded = Some(Arc::new(Decoded { image, alpha })),
            Some(target),
        );
        self.lock()
            .put(key, Kept::Decoded(decoded.clone()), self.limit);
        drop(claim);
        decoded
    }

    fn drawn(&self, key: Key) -> Option<Drawn> {
        match self.lock().get(key)? {
            Kept::Drawn(drawn) => Some(drawn),
            Kept::Decoded(_) => None,
        }
    }
}

/// What a page needs to know about a picture before it draws it.
pub(crate) struct Lookup<'a> {
    pictures: &'a Pictures,
    key: Key,
    target: (u32, u32),
}

impl<'a> Lookup<'a> {
    /// Nothing if it is not worth it to keep the picture.
    pub(crate) fn new(
        pictures: Option<&'a Pictures>,
        image: &RasterImage<'_>,
        target: (u32, u32),
    ) -> Option<Self> {
        let pictures = pictures.filter(|_| area(image) >= FROM && image.is_shareable())?;
        Some(Self {
            pictures,
            key: (image.cache_key(), target.0, target.1, true),
            target,
        })
    }

    pub(crate) fn drawn(&self) -> Option<Drawn> {
        self.pictures.drawn(self.key)
    }

    pub(crate) fn decoded(
        &self,
        image: &RasterImage<'_>,
        heavy: impl FnOnce(),
    ) -> Option<Arc<Decoded>> {
        let missed = || {
            if area(image) >= HEAVY {
                heavy();
            }
        };
        self.pictures.decode(image, self.target, true, missed)
    }

    pub(crate) fn keep(&self, drawn: Drawn) {
        self.pictures
            .lock()
            .put(self.key, Kept::Drawn(drawn), self.pictures.limit);
    }
}

fn area(image: &RasterImage<'_>) -> u64 {
    u64::from(image.width()) * u64::from(image.height())
}

/// The size of a picture on the page in pixels.
pub(crate) fn target(transform: &Affine, width: u32, height: u32) -> (u32, u32) {
    let (x, y) = x_y_advances(transform);
    (
        (x.length() * f64::from(width)).ceil() as u32,
        (y.length() * f64::from(height)).ceil() as u32,
    )
}

/// Decodes the large pictures of a page that nobody else is decoding yet; the
/// arguments are those of [`crate::render_into`], which does the drawing.
pub fn decode_pictures<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    settings: &InterpreterSettings,
    size: (u16, u16),
    transform: Affine,
) {
    let Some(pictures) = cache.pictures.clone() else {
        return;
    };
    let area = Rect::new(0.0, 0.0, f64::from(size.0), f64::from(size.1));
    let mut context = Context::new(
        transform,
        area,
        &cache.interpreter_cache,
        page.xref(),
        settings.clone(),
    );
    interpret_page(page, &mut context, &mut Scout { pictures, area });
}

struct Scout {
    pictures: Arc<Pictures>,
    area: Rect,
}

impl<'a> Device<'a> for Scout {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let Image::Raster(raster) = image else {
            return;
        };
        let (width, height) = (raster.width(), raster.height());
        let place = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
        let place = props.transform.transform_rect_bbox(place);
        if area(&raster) < HEAVY || !raster.is_shareable() || !place.overlaps(self.area) {
            return;
        }
        let target = target(&props.transform, width, height);
        let drawn = (raster.cache_key(), target.0, target.1, true);
        if self.pictures.drawn(drawn).is_none() {
            self.pictures.decode(&raster, target, false, || {});
        }
    }

    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

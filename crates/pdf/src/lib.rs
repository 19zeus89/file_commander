//! PDF documents for the viewer. Everything that takes time (opening, drawing,
//! reading the text) happens in the background; the window only asks what it
//! needs next and takes what is ready.

mod text;

pub use text::{nearest, Line, Rect, Text};

use hayro::hayro_interpret::{interpret_page, Context, InterpreterCache, InterpreterSettings};
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::{self, Affine};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{render_into, RenderCache, RenderSettings};
use std::fs::File;
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use text::Reader;

/// Larger files are not read into the memory.
pub const LIMIT: u64 = 1 << 30;
/// Pages that are drawn at the same time.
const PAINTERS: usize = 2;
/// What was found out about fonts and pictures is forgotten after this many
/// pages, otherwise it would only grow.
const KEEP: usize = 24;
/// Objects in a document may lie deep in each other.
const STACK: usize = 32 << 20;

/// Whether a file is a PDF document, judging by its beginning.
pub fn is_pdf(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = File::open(path).and_then(|f| f.take(1024).read_to_end(&mut head));
    // Something else may stand in front of it, but then the name has to agree.
    let named = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let mark = b"%PDF-";
    read.is_ok() && (head.starts_with(mark) || named && head.windows(5).any(|w| w == mark))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    Password,
    Damaged,
    TooLarge,
    Unreadable,
}

/// A part of a page to be drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Job {
    pub page: usize,
    /// Pixels in a point.
    pub scale: f32,
    /// The part itself, in these pixels.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub struct Picture {
    pub job: Job,
    /// Red, green, blue and 255 for every pixel; nothing if the page is broken.
    pub pixels: Option<Vec<u8>>,
}

struct Opened {
    pdf: Pdf,
    /// The width and the height of the pages in points.
    sizes: Vec<(f32, f32)>,
}

#[derive(Default)]
struct Queue {
    wanted: Vec<Job>,
    drawing: Vec<Job>,
    ready: Vec<Picture>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    opened: OnceLock<Result<Opened, Trouble>>,
    queue: Mutex<Queue>,
    wake: Condvar,
    text: Arc<Text>,
}

/// A document that is being read; closed when it is dropped.
pub struct Document(Arc<Shared>);

impl Drop for Document {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
        self.0.queue.lock().unwrap().wanted.clear();
        self.0.wake.notify_all();
    }
}

/// A broken document must not take the whole program with it.
fn safely<T>(work: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(work)).ok()
}

fn start(shared: &Arc<Shared>, work: fn(&Shared)) {
    let shared = shared.clone();
    // Without the thread there are no pages, but the program goes on.
    let _ = std::thread::Builder::new().stack_size(STACK).spawn(move || work(&shared));
}

impl Document {
    pub fn open(path: &Path) -> Document {
        let shared = Arc::<Shared>::default();
        let (s, path) = (shared.clone(), path.to_path_buf());
        let opener = move || {
            let opened = safely(|| open(&path, &s.stop)).unwrap_or(Err(Trouble::Damaged));
            let good = opened.is_ok();
            let _ = s.opened.set(opened);
            if good {
                (0..PAINTERS).for_each(|_| start(&s, paint));
                read(&s);
            }
            s.text.finish();
        };
        if std::thread::Builder::new().stack_size(STACK).spawn(opener).is_err() {
            let _ = shared.opened.set(Err(Trouble::Unreadable));
        }
        Document(shared)
    }

    /// The sizes of the pages in points or what went wrong; nothing as long as
    /// the document is being opened.
    pub fn sizes(&self) -> Option<Result<&[(f32, f32)], Trouble>> {
        self.0.opened.get().map(|o| o.as_ref().map(|o| o.sizes.as_slice()).map_err(|t| *t))
    }

    pub fn text(&self) -> &Arc<Text> {
        &self.0.text
    }

    /// What has to be drawn now, the most important first. What was asked for
    /// earlier and is not in the list any more will not be drawn.
    pub fn want(&self, jobs: Vec<Job>) {
        let mut queue = self.0.queue.lock().unwrap();
        let known = |j: &Job| queue.drawing.contains(j) || queue.ready.iter().any(|p| p.job == *j);
        queue.wanted = jobs.into_iter().filter(|j| !known(j)).collect();
        drop(queue);
        self.0.wake.notify_all();
    }

    /// The pictures that are ready.
    pub fn take(&self) -> Vec<Picture> {
        std::mem::take(&mut self.0.queue.lock().unwrap().ready)
    }

    /// Whether something new may still come.
    pub fn is_busy(&self) -> bool {
        match self.0.opened.get() {
            None => true,
            Some(Err(_)) => false,
            Some(Ok(_)) => {
                let q = self.0.queue.lock().unwrap();
                !(q.wanted.is_empty() && q.drawing.is_empty() && q.ready.is_empty())
                    || !self.0.text.is_complete()
            }
        }
    }
}

fn open(path: &Path, stop: &AtomicBool) -> Result<Opened, Trouble> {
    let mut file = File::open(path).map_err(|_| Trouble::Unreadable)?;
    let size = file.metadata().map_err(|_| Trouble::Unreadable)?.len();
    if size > LIMIT {
        return Err(Trouble::TooLarge);
    }
    // The file is not mapped into the memory, as nobody could change or delete
    // it then while it is being looked at.
    let mut data = Vec::with_capacity(size as usize);
    while !stop.load(Ordering::Relaxed) {
        let part = (&mut file).take(8 << 20).read_to_end(&mut data);
        if part.map_err(|_| Trouble::Unreadable)? == 0 {
            break;
        }
    }
    let pdf = Pdf::new(data).map_err(|e| match e {
        LoadPdfError::Decryption(_) => Trouble::Password,
        LoadPdfError::Invalid => Trouble::Damaged,
    })?;
    let side = |v: f32| if v.is_finite() { v.clamp(1.0, 50_000.0) } else { 1.0 };
    let size = |(w, h)| (side(w), side(h));
    let sizes: Vec<_> = pdf.pages().iter().map(|p| size(p.render_dimensions())).collect();
    if sizes.is_empty() {
        return Err(Trouble::Damaged);
    }
    Ok(Opened { pdf, sizes })
}

/// Draws what is wanted until the document is closed.
fn paint(shared: &Shared) {
    let Some(Ok(opened)) = shared.opened.get() else { return };
    let mut cache = RenderCache::new();
    let mut drawn = 0;
    let mut queue = shared.queue.lock().unwrap();
    while !shared.stop.load(Ordering::Relaxed) {
        if queue.wanted.is_empty() {
            queue = shared.wake.wait(queue).unwrap();
            continue;
        }
        let job = queue.wanted.remove(0);
        queue.drawing.push(job);
        drop(queue);
        drawn += 1;
        if drawn % KEEP == 0 {
            cache = RenderCache::new();
        }
        let pixels = safely(|| draw(opened, &cache, job)).flatten();
        if pixels.is_none() {
            cache = RenderCache::new();
        }
        queue = shared.queue.lock().unwrap();
        queue.drawing.retain(|j| *j != job);
        queue.ready.push(Picture { job, pixels });
    }
}

fn draw<'a>(opened: &'a Opened, cache: &RenderCache<'a>, job: Job) -> Option<Vec<u8>> {
    let page = opened.pdf.pages().get(job.page)?;
    let side = |v: u32| u16::try_from(v).ok().filter(|v| *v > 0);
    let (width, height) = (side(job.width)?, side(job.height)?);
    let mut ctx = RenderContext::new(width, height);
    let transform = Affine::translate((-(job.x as f64), -(job.y as f64)))
        * Affine::scale(job.scale as f64)
        * hayro::hayro_interpret::TransformExt::to_kurbo(&page.initial_transform(true));
    let settings = InterpreterSettings::default();
    render_into(page, cache, &settings, &RenderSettings::default(), &mut ctx, transform);
    ctx.flush();
    let mut pixmap = Pixmap::new(width, height);
    let paper = RasterizerSettings { target_init: TargetInit::Clear(WHITE), ..Default::default() };
    ctx.render_with(&mut pixmap, &mut Resources::default(), paper);
    Some(pixmap.data_as_u8_slice().to_vec())
}

/// Reads the text of all pages one after another.
fn read(shared: &Shared) {
    let Some(Ok(opened)) = shared.opened.get() else { return };
    let mut cache = InterpreterCache::new();
    for (n, page) in opened.pdf.pages().iter().enumerate() {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        if n % KEEP == KEEP - 1 {
            cache = InterpreterCache::new();
        }
        let (width, height) = opened.sizes[n];
        let lines = safely(|| {
            let mut reader = Reader::new(width, height);
            let area = kurbo::Rect::new(0.0, 0.0, width as f64, height as f64);
            let place = hayro::hayro_interpret::TransformExt::to_kurbo(&page.initial_transform(true));
            let settings = InterpreterSettings::default();
            let mut context = Context::new(place, area, &cache, page.xref(), settings);
            interpret_page(page, &mut context, &mut reader);
            reader.finish()
        });
        if lines.is_none() {
            cache = InterpreterCache::new();
        }
        shared.text.push(lines.unwrap_or_default());
    }
}

/// Small documents for the tests of this and other parts of the program.
#[doc(hidden)]
pub mod sample {
    /// A document with a page for every text; the lines of a text stand 20
    /// points apart, the first one 40 points from the top.
    pub fn pdf(width: u32, height: u32, pages: &[&str]) -> Vec<u8> {
        let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        for (i, text) in pages.iter().enumerate() {
            let mut drawing = format!("BT /F1 12 Tf 20 {} Td 20 TL\n", height - 40);
            for line in text.lines() {
                drawing += &format!("({line}) Tj T*\n");
            }
            drawing += "ET";
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents {} 0 R \
                 /Resources << /Font << /F1 3 0 R >> >> >>",
                5 + 2 * i
            ));
            objects.push(format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()));
        }
        let mut out = String::from("%PDF-1.4\n");
        let mut places = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            places.push(out.len());
            out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
        }
        let table = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for place in places {
            out += &format!("{place:010} 00000 n \n");
        }
        out += &format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",
            objects.len() + 1
        );
        out.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use commander_core::lines::{search, Lines, Needle};
    use std::time::{Duration, Instant};

    fn file(name: &str, data: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("commander-{}-{name}", std::process::id()));
        std::fs::write(&path, data).unwrap();
        path
    }

    fn wait(what: &str, ready: impl Fn() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn pages_text_and_pictures() {
        let path = file("pages.pdf", &sample::pdf(200, 300, &["Hello world\nsecond", "", "the World"]));
        assert!(is_pdf(&path));
        let doc = Document::open(&path);
        wait("the text", || doc.text().is_complete());
        assert_eq!(doc.sizes(), Some(Ok(&[(200.0, 300.0); 3][..])));
        let text = doc.text();
        let lines: Vec<_> = (0..text.count()).map(|n| text.line(n)).collect();
        assert_eq!(lines, ["Hello world", "second", "the World"]);
        let (needle, never) = (Needle::new("WORLD").unwrap(), AtomicBool::new(false));
        let hit = search(&**text, &needle, (0, 7), false, &never);
        assert_eq!(hit.unwrap().from, (2, 4));
        let first = text.get(0).unwrap();
        let b = first.boxes(0..5)[0];
        assert!((b.x - 20.0).abs() < 0.5 && b.y < 32.0 && b.y + b.height > 40.0, "{b:?}");

        // The whole page, then the part of it where the text begins.
        let whole = Job { page: 0, scale: 1.0, x: 0, y: 0, width: 200, height: 300 };
        let part = Job { page: 0, scale: 4.0, x: 72, y: 110, width: 120, height: 60 };
        doc.want(vec![whole, part]);
        wait("the pictures", || doc.0.queue.lock().unwrap().ready.len() == 2);
        assert!(doc.is_busy());
        let mut pictures = doc.take();
        assert!(!doc.is_busy());
        pictures.sort_by_key(|p| p.job.x);
        let dark = |p: &Picture| {
            let pixels = p.pixels.as_ref().unwrap();
            assert_eq!(pixels.len() as u32, p.job.width * p.job.height * 4);
            assert!(pixels.chunks(4).all(|c| c[3] == 255));
            pixels.chunks(4).filter(|c| c[0] < 128).count()
        };
        assert!(dark(&pictures[0]) > 100);
        assert!(dark(&pictures[1]) > 300);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn broken_documents() {
        let trouble = |name: &str, data: &[u8]| {
            let path = file(name, data);
            let doc = Document::open(&path);
            wait(name, || doc.sizes().is_some());
            assert!(!doc.is_busy());
            std::fs::remove_file(path).unwrap();
            doc.sizes().unwrap().map(|s| s.len())
        };
        assert_eq!(trouble("noise.pdf", b"%PDF-1.4\nnothing here"), Err(Trouble::Damaged));
        assert_eq!(trouble("empty.pdf", b""), Err(Trouble::Damaged));
        // Without its end a document is put together again from what is there.
        let whole = sample::pdf(200, 300, &["one", "two"]);
        assert_eq!(trouble("cut.pdf", &whole[..whole.len() - 120]), Ok(2));
        assert!(!is_pdf(Path::new("there is no such file")));
    }
}

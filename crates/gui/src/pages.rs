//! Pages of a PDF document one under another. The pictures of the pages are
//! drawn in the background; until a sharp one is ready, the old one is stretched.

use crate::page::{covered, found, kind, tone, Bar, Content, Face, Fonts, Marks, Pos, Scene, Sheet};
use commander_core::lines::Lines;
use commander_core::tr;
use commander_pdf::{nearest, Document, Job, Line, Rect, Text, Trouble};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

/// The space around the pages.
const MARGIN: f64 = 12.0;
/// At 100 % a point is this large on the screen.
const NATURAL: f64 = 96.0 / 72.0;
/// Small pages are not enlarged more than this to fill the window.
const LARGEST_FIT: f64 = 2.5 * NATURAL;
const SMALLEST: f64 = 0.1 * NATURAL;
const LARGEST: f64 = 32.0 * NATURAL;
/// A whole page is drawn with no more pixels than this; what is larger is drawn
/// in parts, as much as is seen.
const PIXELS: f64 = 8e6;
const SIDE: f64 = 8000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Width,
    Page,
    /// Logical pixels in a point.
    Scale(f64),
}

struct Place {
    top: f64,
    left: f64,
    scale: f64,
    width: f64,
    height: f64,
}

/// A picture that has been drawn.
struct Shot {
    /// Names the picture, so that the window knows it again.
    key: u64,
    job: Job,
    /// Nothing if the page is broken.
    image: Option<Image>,
}

pub struct Pages {
    doc: Document,
    /// In points; empty while the document is being opened.
    sizes: Vec<(f32, f32)>,
    trouble: Option<Trouble>,
    view: (f64, f64),
    /// Pixels of the screen in a logical one.
    density: Cell<f64>,
    fit: Fit,
    places: Vec<Place>,
    total: f64,
    wide: f64,
    scroll: f64,
    side: f64,
    /// Where to go when the document has been opened.
    awaited: Option<f32>,
    whole: HashMap<usize, Shot>,
    parts: HashMap<usize, Shot>,
    keys: u64,
    asked: RefCell<Vec<Job>>,
    read: usize,
}

impl Pages {
    pub fn new(doc: Document) -> Pages {
        Pages {
            doc,
            sizes: Vec::new(),
            trouble: None,
            view: (0.0, 0.0),
            density: Cell::new(1.0),
            fit: Fit::Width,
            places: Vec::new(),
            total: 0.0,
            wide: 0.0,
            scroll: 0.0,
            side: 0.0,
            awaited: None,
            whole: HashMap::new(),
            parts: HashMap::new(),
            keys: 0,
            asked: Default::default(),
            read: 0,
        }
    }

    pub fn text(&self) -> &Arc<Text> {
        self.doc.text()
    }

    pub fn trouble(&self) -> Option<Trouble> {
        self.trouble
    }

    pub fn is_open(&self) -> bool {
        !self.sizes.is_empty()
    }

    pub fn is_busy(&self) -> bool {
        self.doc.is_busy()
    }

    pub fn count(&self) -> usize {
        self.sizes.len()
    }

    pub fn fit(&self) -> Fit {
        self.fit
    }

    pub fn set_density(&self, density: f32) {
        self.density.set(density.clamp(0.5, 8.0) as f64);
    }

    /// Takes what has become ready; tells whether there is anything new.
    pub fn refresh(&mut self) -> bool {
        let mut new = false;
        if self.sizes.is_empty() && self.trouble.is_none() {
            match self.doc.sizes() {
                None => return false,
                Some(Err(t)) => self.trouble = Some(t),
                Some(Ok(sizes)) => self.sizes = sizes.to_vec(),
            }
            self.arrange();
            if let Some(at) = self.awaited.take() {
                self.scroll_to(true, at);
            }
            new = true;
        }
        for picture in self.doc.take() {
            let job = picture.job;
            self.keys += 1;
            let image = picture.pixels.map(|p| {
                let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&p, job.width, job.height);
                Image::from_rgba8_premultiplied(pixels)
            });
            let shot = Shot { key: self.keys, job, image };
            // The parts are always sharper than the picture of the whole page.
            let limit = self.whole_job(job.page, f64::MAX).scale;
            let whole = job.scale <= limit * 1.005;
            self.asked.borrow_mut().clear();
            let shots = if whole { &mut self.whole } else { &mut self.parts };
            shots.insert(job.page, shot);
            new = true;
        }
        // Something may be marked in the text that has been read.
        let read = self.text().pages();
        let before = std::mem::replace(&mut self.read, read);
        new || self.visible().any(|n| (before..read).contains(&n))
    }

    /// The page in the middle of the window.
    pub fn page(&self) -> usize {
        self.page_at(self.scroll + self.view.1 / 2.0)
    }

    /// How large the page is shown, 1 is its real size.
    pub fn zoom(&self) -> f64 {
        self.places.get(self.page()).map_or(1.0, |p| p.scale / NATURAL)
    }

    /// Whether the page is only a picture, so that there is nothing to select.
    pub fn is_picture(&self) -> bool {
        self.text().page(self.page()).is_some_and(|(_, lines)| lines.is_empty())
    }

    fn page_at(&self, y: f64) -> usize {
        self.places.partition_point(|p| p.top <= y).saturating_sub(1)
    }

    fn arrange(&mut self) {
        let (w, h) = self.view;
        let (free_w, free_h) = ((w - 2.0 * MARGIN).max(20.0), (h - 2.0 * MARGIN).max(20.0));
        let sizes = self.sizes.iter().map(|(w, h)| (*w as f64, *h as f64));
        let mut top = MARGIN;
        self.places = sizes
            .map(|(width, height)| {
                let by_width = (free_w / width).min(LARGEST_FIT);
                let scale = match self.fit {
                    Fit::Width => by_width,
                    Fit::Page => by_width.min(free_h / height),
                    Fit::Scale(s) => s,
                };
                let (width, height) = (width * scale, height * scale);
                let place = Place { top, left: 0.0, scale, width, height };
                top += height + MARGIN;
                place
            })
            .collect();
        self.total = top;
        let widest = self.places.iter().fold(0.0, |a: f64, p| a.max(p.width));
        // Half a pixel does not make the page scroll sideways.
        self.wide = if widest + 2.0 * MARGIN > w + 0.5 { widest + 2.0 * MARGIN } else { w };
        for p in &mut self.places {
            p.left = (self.wide - p.width) / 2.0;
        }
        self.clamp();
    }

    fn clamp(&mut self) {
        self.scroll = self.scroll.clamp(0.0, (self.total - self.view.1).max(0.0));
        self.side = self.side.clamp(0.0, (self.wide - self.view.0).max(0.0));
    }

    /// Changes something so that the point of a page that is at (x, y) in the
    /// window stays there.
    fn keep(&mut self, x: f64, y: f64, change: impl FnOnce(&mut Self)) {
        let n = self.page_at(self.scroll + y);
        let point = self.places.get(n).map(|p| {
            ((self.side + x - p.left) / p.scale, (self.scroll + y - p.top) / p.scale)
        });
        change(self);
        self.arrange();
        if let (Some((px, py)), Some(p)) = (point, self.places.get(n)) {
            self.side = p.left + px * p.scale - x;
            self.scroll = p.top + py * p.scale - y;
        }
        self.clamp();
        self.tidy();
    }

    pub fn set_fit(&mut self, fit: Fit) {
        let n = self.page();
        self.keep(self.view.0 / 2.0, self.view.1 / 2.0, |p| p.fit = fit);
        if fit == Fit::Page {
            self.go(n);
        }
    }

    /// Zooms in or out; the place under the pointer or, without one, the middle
    /// of the window stays where it is.
    pub fn zoom_by(&mut self, factor: f64, at: Option<(f32, f32)>) {
        let (x, y) = at.map_or((self.view.0 / 2.0, self.view.1 / 2.0), |(x, y)| (x as f64, y as f64));
        let Some(place) = self.places.get(self.page_at(self.scroll + y)) else { return };
        let scale = (place.scale * factor).clamp(SMALLEST, LARGEST);
        self.keep(x, y, |p| p.fit = Fit::Scale(scale));
    }

    /// Shows a page from its beginning.
    fn go(&mut self, page: usize) {
        if let Some(p) = self.places.get(page) {
            self.scroll = p.top - MARGIN;
            self.clamp();
            self.tidy();
        }
    }

    /// The next or the previous screen. Whole pages follow one after another.
    pub fn turn(&mut self, forward: bool) {
        if self.fit == Fit::Page {
            let page = self.page();
            let next = if forward { page + 1 } else { page.saturating_sub(1) };
            return self.go(next.min(self.places.len().saturating_sub(1)));
        }
        let step = (self.view.1 - 24.0).max(24.0);
        self.scroll += if forward { step } else { -step };
        self.clamp();
        self.tidy();
    }

    /// The whole page as a picture, as sharp as it may be.
    fn whole_job(&self, page: usize, scale: f64) -> Job {
        let (w, h) = self.sizes[page];
        let (w, h) = (w as f64, h as f64);
        let scale = scale.min((PIXELS / (w * h)).sqrt()).min(SIDE / w.max(h));
        let side = |v: f64| (v * scale).round().max(1.0) as u32;
        Job { page, scale: scale as f32, x: 0, y: 0, width: side(w), height: side(h) }
    }

    /// The visible part of a page that is too large to be drawn as a whole.
    fn part_job(&self, page: usize, scale: f64) -> Option<Job> {
        let p = &self.places[page];
        let pixels = scale / p.scale;
        // What is seen, in pixels of the page.
        let range = |from: f64, view: f64, size: f64| {
            let (a, b) = ((from * pixels).max(0.0), ((from + view) * pixels).min(size * pixels));
            (a.floor(), b.ceil())
        };
        let (x0, x1) = range(self.side - p.left, self.view.0, p.width);
        let (y0, y1) = range(self.scroll - p.top, self.view.1, p.height);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        // An old picture is good as long as it covers all of that.
        if let Some(old) = self.parts.get(&page).map(|s| s.job).filter(|j| j.scale == scale as f32) {
            let covers = |at: u32, size: u32, a: f64, b: f64| at as f64 <= a && (at + size) as f64 >= b;
            if covers(old.x, old.width, x0, x1) && covers(old.y, old.height, y0, y1) {
                return Some(old);
            }
        }
        // Some more is drawn around, so that the page can be moved a little.
        let around = |a: f64, b: f64, size: f64| {
            let more = ((b - a) / 2.0).min(1000.0);
            let from = (a - more).max(0.0).floor();
            (from as u32, ((b + more).min(size.ceil()) - from).max(1.0) as u32)
        };
        let (x, width) = around(x0, x1, p.width * pixels);
        let (y, height) = around(y0, y1, p.height * pixels);
        Some(Job { page, scale: scale as f32, x, y, width, height })
    }

    /// The pages that are seen.
    fn visible(&self) -> Range<usize> {
        if self.places.is_empty() {
            return 0..0;
        }
        let end = self.places.partition_point(|p| p.top < self.scroll + self.view.1);
        self.page_at(self.scroll)..end.max(1)
    }

    /// Asks for the pictures that are missing and forgets those far away.
    fn ask(&self) {
        let density = self.density.get();
        let seen = self.visible();
        let mut jobs = Vec::new();
        let whole = |n: usize| {
            let job = self.whole_job(n, self.places[n].scale * density);
            (self.whole.get(&n).map(|s| s.job) != Some(job)).then_some(job)
        };
        jobs.extend(seen.clone().filter_map(whole));
        for n in seen.clone() {
            let scale = self.places[n].scale * density;
            if scale > self.whole_job(n, scale).scale as f64 * 1.01 {
                let job = self.part_job(n, scale);
                jobs.extend(job.filter(|j| self.parts.get(&n).map(|s| s.job) != Some(*j)));
            }
        }
        // The neighbours, so that they are ready when they are scrolled to.
        let next = Some(seen.end).filter(|n| *n < self.places.len());
        jobs.extend(next.into_iter().chain(seen.start.checked_sub(1)).filter_map(whole));
        if *self.asked.borrow() != jobs {
            self.doc.want(jobs.clone());
            *self.asked.borrow_mut() = jobs;
        }
    }

    /// Forgets the pictures that are far from what is seen.
    fn tidy(&mut self) {
        let seen = self.visible();
        let near = seen.start.saturating_sub(2)..seen.end + 2;
        self.whole.retain(|n, _| near.contains(n));
        self.parts.retain(|n, _| seen.contains(n));
    }

    fn message(&self, text: &str, y: f32, fonts: &dyn Fonts, scene: &mut Scene, tone: i32) {
        let face = Face { size: 13.0, bold: false, italic: false, mono: false };
        let x = (self.view.0 as f32 - fonts.width(face, text)) / 2.0;
        scene.text(text, x.max(8.0).round(), y.round(), face, tone);
    }

    /// The page under a point of the window and the place on it in points.
    fn point(&self, x: f32, y: f32) -> Option<(usize, f32, f32)> {
        let (x, y) = (x as f64 + self.side, y as f64 + self.scroll);
        let n = self.page_at(y);
        let p = self.places.get(n)?;
        Some((n, ((x - p.left) / p.scale) as f32, ((y - p.top) / p.scale) as f32))
    }

    /// Marks a part of a line.
    fn mark(&self, page: usize, line: &Line, part: (usize, usize), kind: i32, scene: &mut Scene) {
        let p = &self.places[page];
        for Rect { x, y, width, height } in line.boxes(part.0..part.1) {
            let at = |v: f32, from: f64| (v as f64 * p.scale + from) as f32;
            let (x, y) = (at(x, p.left - self.side), at(y, p.top - self.scroll));
            scene.rect(x, y, width * p.scale as f32, height * p.scale as f32, kind);
        }
    }
}

/// What is said about a document that cannot be shown.
pub fn describe(trouble: Trouble) -> String {
    match trouble {
        Trouble::Password => tr("The document is protected by a password"),
        Trouble::Damaged => tr("The document is damaged or has another format"),
        Trouble::TooLarge => tr("The document is too large to be shown page by page"),
        Trouble::Unreadable => tr("The document cannot be read"),
        Trouble::Unsupported => tr("Documents of the old Word and PowerPoint are not shown, only those of 2007 and later"),
    }
}

impl Content for Pages {
    fn resize(&mut self, width: f32, height: f32, _: f32, _: &dyn Fonts) {
        self.keep(0.0, 0.0, |p| p.view = (width as f64, height as f64));
    }

    fn paint(&self, marks: Marks, fonts: &dyn Fonts, scene: &mut Scene) {
        if let Some(t) = self.trouble {
            let y = self.view.1 as f32 / 2.0 - 10.0;
            return self.message(&describe(t), y, fonts, scene, tone::SECONDARY);
        }
        self.ask();
        // Pictures are put exactly on the pixels of the screen, so they are sharp.
        let density = self.density.get();
        let exact = |v: f64| (v * density).round() / density;
        for n in self.visible() {
            let p = &self.places[n];
            let (x, y) = (exact(p.left - self.side), exact(p.top - self.scroll));
            let whole = self.whole.get(&n);
            let (width, height) = (exact(p.width), exact(p.height));
            let place = |x: f64, y: f64, width: f64, height: f64| {
                (x as f32, y as f32, width as f32, height as f32)
            };
            scene.sheets.push(Sheet {
                // A page without a picture is white.
                key: whole.map_or(u64::MAX - n as u64, |s| s.key),
                image: whole.and_then(|s| s.image.clone()).unwrap_or_default(),
                place: place(x, y, width, height),
            });
            if whole.is_some_and(|s| s.image.is_none()) {
                let text = tr("This page cannot be shown");
                self.message(&text, (y + height / 2.0) as f32, fonts, scene, tone::PAPER);
            }
            let sharp = p.scale * density > self.whole_job(n, p.scale * density).scale as f64 * 1.01;
            let part = self.parts.get(&n).filter(|_| sharp);
            if let Some((s, image)) = part.and_then(|s| Some((s, s.image.clone()?))) {
                let size = |v: u32| v as f64 / s.job.scale as f64 * p.scale;
                scene.details.push(Sheet {
                    key: s.key,
                    image,
                    place: place(x + size(s.job.x), y + size(s.job.y), size(s.job.width), size(s.job.height)),
                });
            }
            let Some((first, lines)) = self.text().page(n) else { continue };
            for (i, line) in lines.iter().enumerate() {
                let (i, end) = (first + i, line.text.len());
                if let Some(needle) = marks.needle {
                    let places: Vec<_> = needle.all(&line.text).collect();
                    for part in found(&places, marks.selection, i, (0, end)) {
                        self.mark(n, line, part, kind::FOUND_ON_PAPER, scene);
                    }
                }
                if let Some((a, b, _)) = covered(marks.selection, i, 0, end).filter(|(a, b, _)| a < b) {
                    self.mark(n, line, (a, b), kind::SELECTED_ON_PAPER, scene);
                }
            }
        }
    }

    fn hit(&self, x: f32, y: f32, _: &dyn Fonts) -> Pos {
        let Some((page, x, y)) = self.point(x, y) else { return Pos::default() };
        // The text of the page may be still unknown.
        let Some((first, lines)) = self.text().page(page) else {
            return Pos::new(self.text().count(), 0);
        };
        let meant = nearest(&lines, x, y);
        meant.map_or(Pos::new(first, 0), |i| Pos::new(first + i, lines[i].at(x, y)))
    }

    fn scroll(&mut self, dx: f32, dy: f32) {
        self.side += dx as f64;
        self.scroll += dy as f64;
        self.clamp();
        self.tidy();
    }

    fn bars(&self) -> (Bar, Bar) {
        let bar = |at: f64, view: f64, total: f64| match total > view + 0.5 {
            true => Bar { at: (at / (total - view)) as f32, size: (view / total) as f32 },
            false => Bar::WHOLE,
        };
        if !self.is_open() {
            let at = self.awaited.unwrap_or(0.0);
            return (Bar { at, size: 1.0 }, Bar::WHOLE);
        }
        (bar(self.scroll, self.view.1, self.total), bar(self.side, self.view.0, self.wide))
    }

    fn scroll_to(&mut self, vertical: bool, at: f32) {
        let share = at.clamp(0.0, 1.0) as f64;
        if !self.is_open() {
            self.awaited = Some(at).filter(|_| vertical);
        } else if vertical {
            self.scroll = share * (self.total - self.view.1);
        } else {
            self.side = share * (self.wide - self.view.0);
        }
        self.clamp();
        self.tidy();
    }

    fn show(&mut self, place: Pos, _: &dyn Fonts) {
        let page = self.text().page_of(place.line);
        let (Some(line), Some(p)) = (self.text().get(place.line), self.places.get(page)) else { return };
        let end = line.text[place.at..].chars().next().map_or(place.at, |c| place.at + c.len_utf8());
        let Some(b) = line.boxes(place.at..end).first().copied() else { return };
        let (x, y) = (p.left + b.x as f64 * p.scale, p.top + b.y as f64 * p.scale);
        let (width, height) = (b.width as f64 * p.scale, b.height as f64 * p.scale);
        if y < self.scroll || y + height > self.scroll + self.view.1 {
            self.scroll = y - self.view.1 / 3.0;
        }
        if x < self.side || x + width > self.side + self.view.0 {
            self.side = x - self.view.0 / 3.0;
        }
        self.clamp();
        self.tidy();
    }

    fn top(&self) -> Pos {
        let Some((page, _, y)) = self.point(0.0, 0.0) else { return Pos::default() };
        let Some((first, lines)) = self.text().page(page) else {
            return Pos::new(self.text().count(), 0);
        };
        let below = |l: &Arc<Line>| l.boxes(0..l.text.len()).iter().any(|b| b.y + b.height > y);
        Pos::new(first + lines.iter().position(below).unwrap_or(lines.len()), 0)
    }
}

impl Lines for Pages {
    fn count(&self) -> usize {
        self.text().count()
    }

    fn line(&self, n: usize) -> String {
        self.text().line(n)
    }

    fn number(&self, n: usize) -> usize {
        self.text().number(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{tests::Fake, text};
    use commander_core::lines::Needle;
    use commander_pdf::sample;
    use std::time::{Duration, Instant};

    /// Waits for everything that was asked for.
    fn settle(p: &mut Pages) -> Scene {
        let start = Instant::now();
        loop {
            // Asked before, so that nothing is missed that becomes ready now.
            let busy = p.is_busy();
            p.refresh();
            let scene = paint(p, (Pos::default(), Pos::default()), None);
            if !busy && !p.is_busy() {
                return scene;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn paint(p: &Pages, selection: (Pos, Pos), needle: Option<&Needle>) -> Scene {
        let mut scene = Scene::default();
        p.paint(Marks { selection, needle }, &Fake, &mut scene);
        scene
    }

    fn pages(name: &str, width: u32, height: u32, texts: &[&str]) -> Pages {
        let path = std::env::temp_dir().join(format!("commander-gui-{}-{name}.pdf", std::process::id()));
        std::fs::write(&path, sample::pdf(width, height, texts)).unwrap();
        let mut p = Pages::new(Document::open(&path));
        p.resize(424.0, 624.0, 13.0, &Fake);
        settle(&mut p);
        std::fs::remove_file(path).unwrap();
        p
    }

    #[test]
    fn pages_lie_one_under_another() {
        let mut p = pages("lie", 200, 300, &["one", "two", "three"]);
        // 400 points wide are left, so the page is shown twice as large.
        assert_eq!((p.count(), p.page(), p.places[1].top), (3, 0, 624.0));
        let scene = settle(&mut p);
        assert_eq!(scene.sheets.len(), 1);
        assert_eq!(scene.sheets[0].place, (12.0, 12.0, 400.0, 600.0));
        assert!(scene.details.is_empty());
        assert!((p.zoom() - 1.5).abs() < 1e-6);
        p.scroll(0.0, 400.0);
        let scene = settle(&mut p);
        assert_eq!(scene.sheets.len(), 2);
        assert_eq!((p.page(), scene.sheets[1].place.1), (1, 224.0));
        assert_eq!(p.bars().1, Bar::WHOLE);
        p.scroll_to(true, 1.0);
        assert_eq!((p.page(), p.bars().0.at), (2, 1.0));
        p.resize(212.0, 312.0, 13.0, &Fake);
        assert_eq!(p.page(), 2);
        // Whole pages are turned one by one.
        p.set_fit(Fit::Page);
        p.scroll_to(true, 0.0);
        p.turn(true);
        assert_eq!((p.page(), p.scroll), (1, p.places[1].top - MARGIN));
        p.turn(false);
        p.turn(false);
        assert_eq!(p.scroll, 0.0);
    }

    #[test]
    fn zoom_keeps_the_place_and_draws_a_part() {
        let mut p = pages("zoom", 200, 300, &["one", "two"]);
        let before = p.point(100.0, 200.0).unwrap();
        for _ in 0..12 {
            p.zoom_by(1.25, Some((100.0, 200.0)));
        }
        let after = p.point(100.0, 200.0).unwrap();
        assert_eq!(before.0, after.0);
        assert!((before.1 - after.1).abs() < 0.01 && (before.2 - after.2).abs() < 0.01);
        let scene = settle(&mut p);
        let (sheet, part) = (scene.sheets[0].place, scene.details[0].place);
        assert!(sheet.2 > 5000.0 && part.2 < 1000.0, "{sheet:?} {part:?}");
        assert!(part.0 <= 0.0 && part.1 <= 0.0 && part.0 + part.2 >= 424.0 && part.1 + part.3 >= 624.0);
        // The same picture is used while it covers the window.
        let key = scene.details[0].key;
        p.scroll(20.0, 30.0);
        assert_eq!(settle(&mut p).details[0].key, key);
        p.scroll(600.0, 600.0);
        assert_ne!(settle(&mut p).details[0].key, key);
        p.zoom_by(1e-9, None);
        assert!((p.zoom() - 0.1).abs() < 1e-6);
        assert_eq!(settle(&mut p).details.len(), 0);
        p.set_fit(Fit::Width);
        assert!((p.zoom() - 1.5).abs() < 1e-6);
    }

    #[test]
    fn text_is_selected_and_found() {
        let mut p = pages("text", 200, 300, &["Hello world\nsecond line", "the World"]);
        // The first letter stands at (20, 40) and the page is twice as large.
        assert_eq!(p.hit(13.0, 90.0, &Fake), Pos::new(0, 0));
        assert_eq!(p.hit(400.0, 90.0, &Fake), Pos::new(0, 11));
        assert_eq!(p.hit(13.0, 500.0, &Fake), Pos::new(1, 0));
        let selection = (Pos::new(0, 6), Pos::new(1, 6));
        assert_eq!(text(&p, selection, 1000), "world\nsecond");
        let scene = paint(&p, selection, None);
        assert_eq!(scene.boxes.iter().filter(|b| b.kind == kind::SELECTED_ON_PAPER).count(), 2);
        let needle = Needle::new("world").unwrap();
        let marked = |s: Scene| s.boxes.iter().filter(|b| b.kind == kind::FOUND_ON_PAPER).count();
        assert_eq!(marked(paint(&p, (Pos::default(), Pos::default()), Some(&needle))), 1);
        p.show(Pos::new(2, 4), &Fake);
        // Nothing of the text of the first page is seen any more.
        assert_eq!((p.page(), p.number(2), p.top().line), (1, 2, 2));
        assert!(!p.is_picture());
    }

    #[test]
    fn a_broken_document_says_so() {
        let path = std::env::temp_dir().join(format!("commander-gui-{}-bad.pdf", std::process::id()));
        std::fs::write(&path, "%PDF-1.4 no").unwrap();
        let mut p = Pages::new(Document::open(&path));
        p.resize(400.0, 300.0, 13.0, &Fake);
        p.scroll_to(true, 0.5);
        assert_eq!(p.bars().0.at, 0.5);
        let scene = settle(&mut p);
        assert_eq!(p.trouble(), Some(Trouble::Damaged));
        assert!(scene.sheets.is_empty() && !scene.runs.is_empty());
        std::fs::remove_file(path).unwrap();
    }
}

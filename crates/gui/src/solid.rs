//! A three-dimensional model or a drawing. Its pictures are drawn in the
//! background; until a new one is ready, the old one stays.

use crate::page::{Bar, Content, Fonts, Marks, Pos, Scene, Sheet};
use commander_core::lines::Lines;
use commander_core::{format, tr};
use commander_model::{Camera, Info, Shot, Side, Stage, Style, Trouble};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::Cell;
use std::path::Path;

/// The sides in the order of the list in viewer.slint. What comes after them is
/// a view of one's own.
const SIDES: [Side; 7] =
    [Side::Isometric, Side::Front, Side::Back, Side::Left, Side::Right, Side::Top, Side::Bottom];

/// How far the arrows turn a model, in degrees, and how far they move a drawing.
const ANGLE: f64 = 15.0;
const WAY: f64 = 48.0;

/// What the mouse does with a model while a button is held down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grip {
    Move,
    Turn,
    Zoom,
}

pub struct Solid {
    stage: Stage,
    /// The file is for drawings.
    drawing: bool,
    info: Option<Info>,
    trouble: Option<Trouble>,
    view: (f64, f64),
    density: f32,
    dark: bool,
    camera: Option<Camera>,
    /// The number of the side in the list.
    side: usize,
    /// The whole model is shown, whatever the size of the window is.
    whole: bool,
    /// Nothing until somebody has decided it.
    edges: Option<bool>,
    asked: Cell<Option<Shot>>,
    shown: Option<(u64, Shot, Image)>,
}

impl Solid {
    pub fn open(path: &Path, kind: commander_model::Kind) -> Solid {
        Solid {
            stage: Stage::open(path, kind),
            drawing: kind == commander_model::Kind::Dxf,
            info: None,
            trouble: None,
            view: (0.0, 0.0),
            density: 1.0,
            dark: false,
            camera: None,
            side: 0,
            whole: true,
            edges: None,
            asked: Cell::new(None),
            shown: None,
        }
    }

    pub fn dress(&mut self, density: f32, dark: bool) {
        (self.density, self.dark) = (density.clamp(0.5, 8.0), dark);
    }

    /// Why there is nothing to be seen.
    pub fn trouble(&self) -> Option<String> {
        self.trouble.map(|t| describe(t, self.drawing))
    }

    pub fn is_drawing(&self) -> bool {
        self.drawing
    }

    /// A drawing on a sheet is only moved, there is nothing to be turned. Most of
    /// them are such, so this is expected until it has been read.
    pub fn is_flat(&self) -> bool {
        self.info.map_or(self.drawing, |i| i.flat.is_some())
    }

    pub fn is_busy(&self) -> bool {
        self.stage.is_busy()
    }

    pub fn side(&self) -> usize {
        self.side
    }

    /// Edges belong to exact models; the others show them only when asked.
    pub fn edges(&self) -> bool {
        self.edges.unwrap_or(self.info.is_some_and(|i| i.exact))
    }

    pub fn toggle_edges(&mut self) {
        // A sheet consists only of its lines.
        if !self.is_flat() {
            self.edges = Some(!self.edges());
        }
    }

    /// Takes what has become ready; tells whether there is anything new.
    pub fn refresh(&mut self) -> bool {
        let mut new = false;
        if self.info.is_none() && self.trouble.is_none() {
            match self.stage.info() {
                None => return false,
                Some(Err(t)) => self.trouble = Some(t),
                Some(Ok(info)) => self.info = Some(info),
            }
            self.look(self.side);
            if let Some(side) = self.info.and_then(|i| i.flat) {
                self.look(SIDES.iter().position(|s| *s == side).unwrap_or(0));
            }
            new = true;
        }
        if let Some((shot, pixels)) = self.stage.take() {
            let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&pixels, shot.width, shot.height);
            let key = self.shown.as_ref().map_or(0, |s| s.0) + 1;
            self.shown = Some((key, shot, Image::from_rgba8_premultiplied(pixels)));
            new = true;
        }
        new
    }

    /// Shows the model from one of the usual sides. The choice is remembered if
    /// the model is still being read.
    pub fn look(&mut self, side: usize) {
        let Some(from) = SIDES.get(side) else { return };
        (self.side, self.whole) = (side, true);
        if let Some(info) = self.info {
            self.camera = Some(Camera::new(*from, info.up, info.size, self.room()));
        }
    }

    /// The place for the model. Before the window is known it is only a guess.
    fn room(&self) -> (f64, f64) {
        (self.view.0.max(1.0), self.view.1.max(1.0))
    }

    /// Shows the whole model as it is turned now.
    pub fn fit(&mut self) {
        let room = self.room();
        self.whole = true;
        if let (Some(info), Some(camera)) = (self.info, &mut self.camera) {
            camera.fit(info.size, room);
        }
    }

    fn turn(&mut self, x: f64, y: f64) {
        if let Some(camera) = &mut self.camera {
            camera.turn(x.to_radians(), y.to_radians());
            self.side = SIDES.len();
        }
    }

    fn shift(&mut self, x: f64, y: f64) {
        if let Some(camera) = &mut self.camera {
            camera.shift(x, y);
            self.whole = false;
        }
    }

    /// An arrow was pressed. Models are turned; on a sheet one goes to the place
    /// the arrow points to, as in a text.
    pub fn step(&mut self, x: f64, y: f64) {
        match self.is_flat() {
            true => self.shift(-x * WAY, -y * WAY),
            false => self.turn(x * ANGLE, y * ANGLE),
        }
    }

    /// Makes the model larger; a place on the screen stays where it is.
    pub fn enlarge(&mut self, times: f64, at: Option<(f32, f32)>) {
        let (w, h) = self.view;
        let (x, y) = at.map_or((0.0, 0.0), |(x, y)| (x as f64 - w / 2.0, y as f64 - h / 2.0));
        if let (Some(info), Some(camera)) = (self.info, &mut self.camera) {
            camera.enlarge(times, x, y, info.size);
            self.whole = false;
        }
    }

    /// The mouse has been moved so far; `from` is where its button was pressed.
    pub fn drag(&mut self, grip: Grip, dx: f32, dy: f32, from: (f32, f32)) {
        match grip {
            Grip::Turn if !self.is_flat() => self.turn(dx as f64 * 0.45, dy as f64 * 0.45),
            // Up means nearer.
            Grip::Zoom => self.enlarge((-dy as f64 * 0.008).exp(), Some(from)),
            Grip::Turn | Grip::Move => self.shift(dx as f64, dy as f64),
        }
    }

    /// What the status bar tells about the model.
    pub fn describe(&self) -> Vec<String> {
        let Some(info) = self.info else {
            return if self.trouble.is_none() { vec![tr("Opening…")] } else { Vec::new() };
        };
        let mut out = Vec::new();
        if self.drawing {
            out.push(format!("{} {}", tr("Objects:"), format::grouped(info.objects as u64)));
        } else if info.triangles > 0 {
            out.push(format!("{} {}", tr("Triangles:"), format::grouped(info.triangles as u64)));
        }
        let k = info.unit.unwrap_or(1.0);
        let unit = if info.unit.is_some() { format!(" {}", tr("mm")) } else { String::new() };
        let [x, y, z] = [info.size.x, info.size.y, info.size.z].map(|v| short(v * k));
        let size = match info.flat {
            None => format!("{x} × {y} × {z}"),
            Some(Side::Top | Side::Bottom) => format!("{x} × {y}"),
            Some(Side::Left | Side::Right) => format!("{y} × {z}"),
            Some(_) => format!("{x} × {z}"),
        };
        out.push(format!("{} {size}{unit}", tr("Dimensions:")));
        if info.lost > 0 {
            let what = if self.drawing { tr("Unrecognized objects:") } else { tr("Unrecognized faces:") };
            out.push(format!("{what} {}", format::grouped(info.lost as u64)));
        }
        out
    }
}

/// Four digits are enough to know how large something is.
fn short(v: f64) -> String {
    if v.abs() >= 1e9 {
        return format!("{v:.3e}");
    }
    let digits = if v == 0.0 { 0 } else { (3 - v.abs().log10().floor() as i32).clamp(0, 6) as usize };
    let text = format!("{v:.digits$}");
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').into() } else { text }
}

fn describe(trouble: Trouble, drawing: bool) -> String {
    match trouble {
        Trouble::Damaged if drawing => tr("The drawing is damaged or has another format"),
        Trouble::TooLarge if drawing => tr("The drawing is too large to be shown"),
        Trouble::Unreadable if drawing => tr("The drawing cannot be read"),
        Trouble::Empty if drawing => tr("There is nothing in the drawing that could be shown"),
        Trouble::Damaged => tr("The model is damaged or has another format"),
        Trouble::TooLarge => tr("The model is too large to be shown"),
        Trouble::Unreadable => tr("The model cannot be read"),
        Trouble::Empty => tr("There is nothing in the model that could be shown"),
        Trouble::Unsupported => tr("Models of this version or with such compression are not shown"),
    }
}

impl Content for Solid {
    fn resize(&mut self, width: f32, height: f32, _: f32, _: &dyn Fonts) {
        self.view = (width as f64, height as f64);
        if self.whole {
            self.fit();
        }
    }

    fn paint(&self, _: Marks, _: &dyn Fonts, scene: &mut Scene) {
        let density = self.density as f64;
        if let (Some(camera), true) = (&self.camera, self.view.0 > 1.0) {
            let pixels = |v: f64| (v * density).round().clamp(1.0, 8192.0) as u32;
            let style = Style {
                edges: self.edges(),
                wire: if self.dark { [0xc8, 0xcd, 0xd4] } else { [0x50, 0x57, 0x60] },
                density: self.density,
            };
            let shot = Shot { camera: camera.scaled(density), width: pixels(self.view.0), height: pixels(self.view.1), style };
            if self.asked.replace(Some(shot)) != Some(shot) {
                self.stage.want(shot);
            }
        }
        if let Some((key, shot, image)) = &self.shown {
            let (w, h) = (shot.width as f64 / density, shot.height as f64 / density);
            // While the window changes its size the middle stays the middle.
            let exact = |v: f64| ((v * density).round() / density) as f32;
            let place = (exact((self.view.0 - w) / 2.0), exact((self.view.1 - h) / 2.0), w as f32, h as f32);
            scene.details.push(Sheet { key: *key, image: image.clone(), place });
        }
    }

    fn hit(&self, _: f32, _: f32, _: &dyn Fonts) -> Pos {
        Pos::default()
    }

    fn scroll(&mut self, _: f32, _: f32) {}

    fn bars(&self) -> (Bar, Bar) {
        (Bar::WHOLE, Bar::WHOLE)
    }

    fn scroll_to(&mut self, _: bool, _: f32) {}

    fn show(&mut self, _: Pos, _: &dyn Fonts) {}

    fn top(&self) -> Pos {
        Pos::default()
    }
}

/// There is no text in a model.
impl Lines for Solid {
    fn count(&self) -> usize {
        0
    }

    fn line(&self, _: usize) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::tests::Fake;
    use std::time::{Duration, Instant};

    /// Waits until the last picture has come.
    fn settle(s: &mut Solid) -> Scene {
        let start = Instant::now();
        loop {
            let busy = s.is_busy();
            s.refresh();
            let mut scene = Scene::default();
            s.paint(Marks { selection: Default::default(), needle: None }, &Fake, &mut scene);
            if !busy && !s.is_busy() {
                return scene;
            }
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn open(name: &str, text: &str) -> Solid {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        let mut s = Solid::open(&path, commander_model::kind(&path).unwrap());
        s.dress(1.5, false);
        s.resize(400.0, 300.0, 0.0, &Fake);
        settle(&mut s);
        s
    }

    #[test]
    fn a_model_is_moved_and_turned() {
        let mut s = open("a.off", "OFF\n4 4 0\n0 0 0\n9 0 0\n0 9 0\n0 0 9\n3 0 2 1\n3 0 1 3\n3 1 2 3\n3 0 3 2\n");
        let scene = settle(&mut s);
        let sheet = &scene.details[0];
        assert_eq!((sheet.image.size().width, sheet.place), (600, (0.0, 0.0, 400.0, 300.0)));
        assert_eq!((s.side(), s.edges(), s.is_flat(), s.trouble()), (0, false, false, None));
        assert!(s.describe()[1].ends_with(" 9 × 9 × 9"), "{:?}", s.describe());
        let key = sheet.key;
        s.drag(Grip::Turn, 30.0, 10.0, (0.0, 0.0));
        assert_eq!(s.side(), SIDES.len());
        s.drag(Grip::Zoom, 0.0, -50.0, (100.0, 100.0));
        s.drag(Grip::Move, 20.0, 0.0, (0.0, 0.0));
        s.toggle_edges();
        assert!(s.edges() && settle(&mut s).details[0].key > key);
        // The chosen view stays when the window is made larger.
        let camera = s.camera;
        s.resize(500.0, 300.0, 0.0, &Fake);
        assert_eq!(s.camera, camera);
        s.look(3);
        s.look(SIDES.len());
        assert_eq!(s.side(), 3);
    }

    #[test]
    fn what_is_no_model() {
        let s = open("a.obj", "just a text\n");
        assert_eq!((s.trouble, s.describe().len()), (Some(Trouble::Empty), 0));
    }

    #[test]
    fn a_drawing_is_only_moved() {
        let line = "0\nLINE\n8\n0\n10\n0\n20\n0\n11\n90\n21\n50\n0\nOLE2FRAME\n8\n0\n";
        let mut s = open("a.dxf", &format!("0\nSECTION\n2\nENTITIES\n{line}0\nENDSEC\n0\nEOF\n"));
        assert!(s.is_drawing() && s.is_flat() && s.side() == 5);
        let texts = s.describe();
        assert!(texts.len() == 3 && texts[0].ends_with(" 1") && texts[1].ends_with(" 90 × 50") && texts[2].ends_with(" 1"), "{texts:?}");
        // Both buttons move it, and an arrow goes to where it points.
        let mut same = s.camera.unwrap();
        s.drag(Grip::Turn, 10.0, 5.0, (0.0, 0.0));
        same.shift(10.0, 5.0);
        assert_eq!(s.camera, Some(same));
        s.drag(Grip::Move, 38.0, -5.0, (0.0, 0.0));
        s.step(1.0, 0.0);
        same.shift(38.0, -5.0);
        same.shift(-WAY, 0.0);
        s.toggle_edges();
        assert_eq!((s.camera, s.side(), s.edges()), (Some(same), 5, false));
        assert!(open("b.dxf", "0\nSECTION\n2\nENTITIES\n0\nENDSEC\n0\nEOF\n").trouble().is_some());
    }

    #[test]
    fn sizes_are_short() {
        let sizes = [12.0, 0.123456, 1234.56, 9.99996, 0.0, 100.0, 2.5e30].map(short);
        assert_eq!(sizes, ["12", "0.1235", "1235", "10", "0", "100", "2.500e30"]);
    }
}

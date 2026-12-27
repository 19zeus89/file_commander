//! Reads a model and draws it in the background.

use crate::draw::{draw, Camera, Side, Style};
use crate::geom::V3;
use crate::mesh::{creases, Model};
use crate::{read, Kind, Trouble};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What is told about a model.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub triangles: usize,
    pub size: V3,
    /// Millimetres in a unit, if the file tells it.
    pub unit: Option<f64>,
    /// The direction that is up.
    pub up: V3,
    /// Its edges are a part of the drawing.
    pub exact: bool,
    /// How many faces or parts of a drawing could not be recognized.
    pub lost: usize,
    /// The parts of a drawing; none in other models.
    pub objects: usize,
    /// A drawing on a sheet is seen only from this side.
    pub flat: Option<Side>,
}

/// A picture that is wanted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    /// For the pixels of the screen.
    pub camera: Camera,
    pub width: u32,
    pub height: u32,
    pub style: Style,
}

#[derive(Default)]
struct State {
    info: Option<Result<Info, Trouble>>,
    wanted: Option<Shot>,
    done: Option<(Shot, Vec<u8>)>,
    busy: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    /// Nobody needs the model any more.
    stop: AtomicBool,
    /// Another picture is wanted, the fine one is of no use.
    hurry: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A model with a thread of its own. It ends when this is dropped.
pub struct Stage {
    shared: Arc<Shared>,
}

/// Fine pictures that take less than this are drawn at once.
const QUICK: Duration = Duration::from_millis(22);

impl Stage {
    pub fn open(path: &Path, kind: Kind) -> Stage {
        let shared = Arc::new(Shared::default());
        shared.lock().busy = true;
        let (mine, path) = (shared.clone(), PathBuf::from(path));
        let run = move || {
            let work = || run(&mine, &path, kind);
            // A broken file must not leave the window waiting.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_err() {
                let mut state = mine.lock();
                state.busy = false;
                state.wanted = None;
                if state.info.is_none() {
                    state.info = Some(Err(Trouble::Damaged));
                }
            }
        };
        if std::thread::Builder::new().name("model".into()).stack_size(16 << 20).spawn(run).is_err() {
            shared.lock().info = Some(Err(Trouble::Unreadable));
        }
        Stage { shared }
    }

    /// Nothing until the model has been read.
    pub fn info(&self) -> Option<Result<Info, Trouble>> {
        self.shared.lock().info
    }

    /// Only the last picture that is wanted will be drawn.
    pub fn want(&self, shot: Shot) {
        let mut state = self.shared.lock();
        if matches!(state.info, Some(Err(_))) {
            return;
        }
        state.wanted = Some(shot);
        state.busy = true;
        self.shared.hurry.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }

    /// The last picture that is ready: its colours are multiplied with their
    /// opacity. A finer one may follow.
    pub fn take(&self) -> Option<(Shot, Vec<u8>)> {
        self.shared.lock().done.take()
    }

    pub fn is_busy(&self) -> bool {
        let state = self.shared.lock();
        state.busy || state.done.is_some()
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.hurry.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

fn run(shared: &Shared, path: &Path, kind: Kind) {
    let model = match read(path, kind, &shared.stop) {
        Ok(model) => model,
        Err(trouble) => {
            let mut state = shared.lock();
            state.info = Some(Err(trouble));
            state.busy = false;
            return;
        }
    };
    {
        let Model { size, unit, up, exact, lost, objects, flat, .. } = model;
        let mut state = shared.lock();
        state.info = Some(Ok(Info { triangles: model.triangles.len(), size, unit, up, exact, lost, objects, flat }));
        state.busy = state.wanted.is_some();
    }
    let mut edges: Option<Vec<[u32; 2]>> = None;
    // How long a fine picture takes.
    let mut usual = Duration::ZERO;
    loop {
        let shot = {
            let mut state = shared.lock();
            loop {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(shot) = state.wanted.take() {
                    shared.hurry.store(false, Ordering::Relaxed);
                    break shot;
                }
                state.busy = false;
                state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        let lines: &[[u32; 2]] = match shot.style.edges {
            // The lines of a file belong to it, the others are found once.
            true if model.exact => &model.lines,
            true => edges.get_or_insert_with(|| [creases(&model), model.lines.clone()].concat()),
            // A drawing consists of its lines.
            false if model.triangles.is_empty() || model.objects > 0 => &model.lines,
            false => &[],
        };
        let size = (shot.width as usize, shot.height as usize);
        let show = |pixels: Option<Vec<u8>>| {
            if let Some(pixels) = pixels {
                shared.lock().done = Some((shot, pixels));
            }
        };
        if usual > QUICK {
            show(draw(&model, lines, &shot.camera, size, &shot.style, false, &shared.stop));
            // While the model is being moved nobody sees the details.
            let state = shared.lock();
            let still = |s: &mut State| s.wanted.is_none() && !shared.stop.load(Ordering::Relaxed);
            drop(shared.wake.wait_timeout_while(state, Duration::from_millis(60), still));
            if shared.hurry.load(Ordering::Relaxed) {
                continue;
            }
        }
        let start = Instant::now();
        let fine = draw(&model, lines, &shot.camera, size, &shot.style, true, &shared.hurry);
        if fine.is_some() || start.elapsed() > usual {
            usual = start.elapsed();
        }
        show(fine);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::Side;

    fn wait<T>(mut ready: impl FnMut() -> Option<T>) -> T {
        for _ in 0..2000 {
            if let Some(t) = ready() {
                return t;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("nothing has come");
    }

    #[test]
    fn a_model_is_read_and_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.stl");
        std::fs::write(&path, "solid a\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 4 0 0\nvertex 0 4 0\nendloop\nendfacet\nendsolid a\n").unwrap();
        let stage = Stage::open(&path, crate::kind(&path).unwrap());
        let info = wait(|| stage.info()).unwrap();
        assert_eq!((info.triangles, info.unit, info.exact), (1, None, false));
        let camera = Camera::new(Side::Top, info.up, info.size, (64.0, 48.0));
        let style = Style { edges: true, wire: [0; 3], density: 1.0 };
        let shot = Shot { camera, width: 64, height: 48, style };
        stage.want(shot);
        let (done, pixels) = wait(|| stage.take());
        assert_eq!((done, pixels.len()), (shot, 64 * 48 * 4));
        // The lower left half of the square is covered.
        let opaque = |x: usize, y: usize| pixels[(y * 64 + x) * 4 + 3] == 255;
        assert!(opaque(25, 30) && !opaque(42, 10));
        wait(|| (!stage.is_busy()).then_some(()));
    }

    #[test]
    fn a_broken_file_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.step");
        std::fs::write(&path, "nothing at all").unwrap();
        let stage = Stage::open(&path, Kind::Step);
        assert_eq!(wait(|| stage.info()).err(), Some(Trouble::Damaged));
        assert!(!stage.is_busy());
    }
}

//! Small pictures of what is in the files. They are made in the background, only for
//! files that are on the screen, and the last ones that were asked for come first.

use crate::app::App;
use commander_core::entry::Kind;
use commander_core::kinds::FileKind;
use commander_core::Entry;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};

/// What all pictures together may take. Those on the screen never need more than the
/// screen itself has pixels.
const MEMORY: usize = 96 << 20;
/// Files without a picture are remembered, too.
const KNOWN: usize = 20_000;
/// More cannot be on the screen; the older ones are asked for again if they come back.
const WAITING: usize = 400;
const WORKERS: usize = 2;
/// Choices for the side.
pub const SIZES: [u32; 5] = [64, 96, 128, 192, 256];

/// Red, green, blue and opacity, which the colours are already multiplied with.
pub struct Small {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Names the picture of a file: its time, its size and where it is. Empty if there
/// cannot be one.
pub fn id(e: &Entry) -> String {
    let kind = FileKind::of(e);
    // The system knows what other programs have to say about their files.
    let possible = match kind {
        FileKind::Pictures => true,
        FileKind::Video | FileKind::Documents | FileKind::Models | FileKind::Music => cfg!(windows),
        _ => false,
    };
    if !possible || e.size == 0 || !matches!(e.kind, Kind::File | Kind::LinkFile) || !crate::icons::is_here(e) {
        return String::new();
    }
    let time = e.modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_millis());
    format!("{time}.{}\n{}", e.size, e.path.display())
}

fn make(path: &Path, side: u32) -> Option<Small> {
    // In a folder of the network the system would leave a file with its pictures.
    #[cfg(windows)]
    if !commander_core::drives::is_network(path) {
        if let Some(small) = crate::shell::thumbnail(path, side) {
            return Some(small);
        }
    }
    let (width, height, mut rgba) = commander_office::thumbnail(path, side)?;
    for p in rgba.chunks_exact_mut(4).filter(|p| p[3] != 255) {
        let a = p[3] as u16;
        p[..3].iter_mut().for_each(|c| *c = ((*c as u16 * a + 127) / 255) as u8);
    }
    Some(Small { width, height, rgba })
}

type Queue = Arc<(Mutex<Vec<(String, u32)>>, Condvar)>;

fn work(queue: Queue) {
    #[cfg(windows)]
    crate::shell::begin_thread();
    loop {
        let next = {
            let wait = queue.1.wait_while(queue.0.lock().unwrap(), |q| q.is_empty());
            wait.unwrap().pop()
        };
        let Some((id, side)) = next else { continue };
        let path = Path::new(id.split_once('\n').map_or("", |i| i.1));
        let small = make(path, side);
        crate::app::post(move |app| app.thumbs.answer(app, id, side, small));
    }
}

enum Known {
    Waiting,
    /// There is none.
    Nothing,
    Here { image: Image, width: u32, height: u32, used: u64 },
}

#[derive(Default)]
pub struct Thumbs {
    known: RefCell<HashMap<String, Known>>,
    memory: Cell<usize>,
    /// Counts the questions, to tell what was not needed for the longest time.
    clock: Cell<u64>,
    side: Cell<u32>,
    queue: OnceCell<Queue>,
}

impl Thumbs {
    /// The picture and its size in pixels, if it is ready.
    pub fn get(&self, id: &str, side: u32) -> Option<(Image, u32, u32)> {
        if id.is_empty() {
            return None;
        }
        let mut known = self.known.borrow_mut();
        if self.side.replace(side) != side || known.len() > KNOWN {
            known.clear();
            self.memory.set(0);
        }
        self.clock.set(self.clock.get() + 1);
        match known.get_mut(id) {
            Some(Known::Here { image, width, height, used }) => {
                *used = self.clock.get();
                return Some((image.clone(), *width, *height));
            }
            Some(_) => return None,
            None => {}
        }
        known.insert(id.into(), Known::Waiting);
        let queue = self.queue.get_or_init(|| {
            let queue = Queue::default();
            for _ in 0..WORKERS {
                let queue = queue.clone();
                std::thread::spawn(move || work(queue));
            }
            queue
        });
        let mut waiting = queue.0.lock().unwrap();
        if waiting.len() >= WAITING {
            for (old, _) in waiting.drain(..WAITING / 2) {
                known.remove(&old);
            }
        }
        waiting.push((id.into(), side));
        queue.1.notify_one();
        None
    }

    /// Nobody waits for the files of the folder that was shown before.
    pub fn cancel(&self) {
        if let Some(queue) = self.queue.get() {
            let mut known = self.known.borrow_mut();
            for (id, _) in queue.0.lock().unwrap().drain(..) {
                known.remove(&id);
            }
        }
    }

    fn answer(&self, app: &Rc<App>, id: String, side: u32, small: Option<Small>) {
        if side != self.side.get() {
            return;
        }
        let new = match small {
            None => Known::Nothing,
            Some(s) => {
                let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&s.rgba, s.width, s.height);
                let image = Image::from_rgba8_premultiplied(pixels);
                self.memory.set(self.memory.get() + s.rgba.len());
                Known::Here { image, width: s.width, height: s.height, used: self.clock.get() }
            }
        };
        let found = matches!(new, Known::Here { .. });
        let old = self.known.borrow_mut().insert(id, new);
        if let Some(Known::Here { width, height, .. }) = old {
            self.memory.set(self.memory.get() - (width * height * 4) as usize);
        }
        self.make_room();
        if found {
            app.icons.show(app);
        }
    }

    fn make_room(&self) {
        if self.memory.get() <= MEMORY {
            return;
        }
        let mut known = self.known.borrow_mut();
        let mut times: Vec<u64> =
            known.values().filter_map(|k| if let Known::Here { used, .. } = k { Some(*used) } else { None }).collect();
        let half = times.len() / 2;
        let limit = *times.select_nth_unstable(half).1;
        let mut memory = 0;
        known.retain(|_, k| match k {
            Known::Here { used, width, height, .. } => {
                let stay = *used >= limit;
                memory += if stay { (*width * *height * 4) as usize } else { 0 };
                stay
            }
            _ => true,
        });
        self.memory.set(memory);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_files_have_one() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [("a.png", "x"), ("empty.png", ""), ("a.rs", "x"), ("a.zip", "x")] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let has = |name: &str| !id(&Entry::from_path(&dir.path().join(name)).unwrap()).is_empty();
        assert!(has("a.png") && !has("empty.png") && !has("a.rs") && !has("a.zip"));
        assert_eq!(id(&Entry::from_path(dir.path()).unwrap()), "");
    }

    #[test]
    fn pictures_of_files() {
        let dir = tempfile::tempdir().unwrap();
        // Two halves: a transparent one and a red one.
        let mut picture = image_of(300, 150);
        picture.extend(&[]);
        let path = dir.path().join("half.bmp");
        std::fs::write(&path, picture).unwrap();
        #[cfg(windows)]
        crate::shell::begin_thread();
        let small = make(&path, 100).unwrap();
        assert_eq!((small.width, small.height), (100, 50));
        assert_eq!(small.rgba.len(), 100 * 50 * 4);
        assert!(small.rgba.chunks_exact(4).all(|p| p[0] > 240 && p[1] < 15 && p[3] == 255), "{:?}", &small.rgba[..8]);
        std::fs::write(&path, "nothing").unwrap();
        assert!(make(&path, 100).is_none());
    }

    /// A red BMP file.
    fn image_of(width: u32, height: u32) -> Vec<u8> {
        let line = (width as usize * 3).next_multiple_of(4);
        let size = line * height as usize;
        let mut out = b"BM".to_vec();
        out.extend(((54 + size) as u32).to_le_bytes());
        out.extend([0; 4]);
        out.extend(54u32.to_le_bytes());
        out.extend(40u32.to_le_bytes());
        out.extend(width.to_le_bytes());
        out.extend(height.to_le_bytes());
        out.extend([1, 0, 24, 0]);
        out.extend([0; 24]);
        let mut row = [0, 0, 255].repeat(width as usize);
        row.resize(line, 0);
        out.extend(row.repeat(height as usize));
        out
    }
}

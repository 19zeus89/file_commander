use crate::mask::MaskList;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Clone, Debug)]
pub struct Params {
    pub roots: Vec<PathBuf>,
    pub masks: String,
    /// Text to be found inside the files.
    pub text: String,
    pub text_case: bool,
    pub text_regex: bool,
    pub subdirs: bool,
    pub hidden: bool,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub newer: Option<SystemTime>,
    pub older: Option<SystemTime>,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub found: Vec<PathBuf>,
    pub scanned: u64,
    pub current: String,
    pub finished: bool,
}

/// A search running in the background.
pub struct Search {
    status: Arc<Mutex<Status>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Search {
    pub fn start(p: Params) -> Result<Search, String> {
        let content = match p.text.is_empty() {
            true => None,
            false => Some(content_pattern(&p)?),
        };
        let status = Arc::new(Mutex::new(Status::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut w = Walker {
            masks: MaskList::new(&p.masks, false),
            params: p,
            content,
            status: status.clone(),
            cancel: cancel.clone(),
            buf: Vec::new(),
        };
        std::thread::spawn(move || {
            for root in w.params.roots.clone() {
                w.dir(&root);
            }
            let mut s = w.status.lock().unwrap();
            s.finished = true;
            s.current.clear();
        });
        Ok(Search { status, cancel })
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Results starting from index `from`; the rest of the status as is.
    pub fn poll(&self, from: usize) -> Status {
        let s = self.status.lock().unwrap();
        Status {
            found: s.found.get(from..).unwrap_or_default().to_vec(),
            scanned: s.scanned,
            current: s.current.clone(),
            finished: s.finished,
        }
    }
}

const CHUNK: usize = 1 << 20;
/// Longest match that can cross a chunk boundary.
const OVERLAP: usize = 4096;

struct Walker {
    params: Params,
    masks: MaskList,
    content: Option<regex::bytes::Regex>,
    status: Arc<Mutex<Status>>,
    cancel: Arc<AtomicBool>,
    buf: Vec<u8>,
}

impl Walker {
    fn dir(&mut self, dir: &Path) {
        let Ok(items) = fs::read_dir(dir) else { return };
        self.status.lock().unwrap().current = dir.display().to_string();
        let mut subdirs = Vec::new();
        for item in items.flatten() {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let Ok(meta) = item.metadata() else { continue };
            let name = item.file_name().to_string_lossy().into_owned();
            let path = item.path();
            let real_dir = meta.is_dir() && !meta.file_type().is_symlink();
            let entry = crate::Entry::from_meta(name, path.clone(), &meta);
            if entry.hidden && !self.params.hidden {
                continue;
            }
            self.status.lock().unwrap().scanned += 1;
            if self.accept(&entry) {
                self.status.lock().unwrap().found.push(path.clone());
            }
            if real_dir && self.params.subdirs {
                subdirs.push(path);
            }
        }
        for d in subdirs {
            self.dir(&d);
        }
    }

    fn accept(&mut self, e: &crate::Entry) -> bool {
        let p = &self.params;
        if !self.masks.matches(&e.name) {
            return false;
        }
        let sized = p.min_size.is_some() || p.max_size.is_some();
        if e.is_dir() && (sized || self.content.is_some()) {
            return false;
        }
        if p.min_size.is_some_and(|m| e.size < m) || p.max_size.is_some_and(|m| e.size > m) {
            return false;
        }
        if p.newer.is_some_and(|t| e.modified < Some(t))
            || p.older.is_some_and(|t| e.modified > Some(t))
        {
            return false;
        }
        self.content.is_none() || self.contains(&e.path)
    }

    fn contains(&mut self, path: &Path) -> bool {
        let Some(re) = &self.content else { return true };
        let Ok(mut f) = File::open(path) else { return false };
        self.buf.clear();
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return false;
            }
            let keep = self.buf.len().min(OVERLAP);
            self.buf.drain(..self.buf.len() - keep);
            match (&mut f).take(CHUNK as u64).read_to_end(&mut self.buf) {
                Ok(0) | Err(_) => return false,
                Ok(_) => {}
            }
            if re.is_match(&self.buf) {
                return true;
            }
        }
    }
}

/// Matches the text in UTF-8, UTF-16 and the legacy Cyrillic/Latin code pages
/// at once. A regular expression is applied to UTF-8 only.
fn content_pattern(p: &Params) -> Result<regex::bytes::Regex, String> {
    if p.text_regex {
        return regex::bytes::RegexBuilder::new(&p.text)
            .case_insensitive(!p.text_case)
            .multi_line(true)
            .build()
            .map_err(|e| e.to_string());
    }
    let mut variants: Vec<String> = Vec::new();
    let mut add = |encode: &dyn Fn(char) -> Option<Vec<u8>>| {
        let mut pattern = String::new();
        for c in p.text.chars() {
            let mut forms = vec![c];
            if !p.text_case {
                forms.extend(c.to_lowercase());
                forms.extend(c.to_uppercase());
            }
            let mut codes: Vec<String> = Vec::new();
            for f in forms {
                let Some(bytes) = encode(f) else { return };
                let code: String = bytes.iter().map(|b| format!("\\x{b:02x}")).collect();
                if !codes.contains(&code) {
                    codes.push(code);
                }
            }
            pattern += &format!("(?:{})", codes.join("|"));
        }
        if !variants.contains(&pattern) {
            variants.push(pattern);
        }
    };
    add(&|c| Some(c.to_string().into_bytes()));
    add(&|c| Some(c.encode_utf16(&mut [0; 2]).iter().flat_map(|u| u.to_le_bytes()).collect()));
    for enc in [encoding_rs::WINDOWS_1251, encoding_rs::IBM866, encoding_rs::WINDOWS_1252] {
        add(&|c| {
            let text = c.to_string();
            let (bytes, _, failed) = enc.encode(&text);
            (!failed).then(|| bytes.into_owned())
        });
    }
    regex::bytes::RegexBuilder::new(&variants.join("|"))
        .unicode(false)
        .size_limit(50 << 20)
        .build()
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(root: &Path) -> Params {
        Params {
            roots: vec![root.to_path_buf()],
            masks: String::new(),
            text: String::new(),
            text_case: false,
            text_regex: false,
            subdirs: true,
            hidden: true,
            min_size: None,
            max_size: None,
            newer: None,
            older: None,
        }
    }

    fn run(p: Params) -> Vec<String> {
        let s = Search::start(p).unwrap();
        while !s.poll(0).finished {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let mut names: Vec<String> = s
            .poll(0)
            .found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn names_sizes_contents() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("sub")).unwrap();
        let w = |n: &str, d: &[u8]| fs::write(t.path().join(n), d).unwrap();
        w("a.txt", "Привет, мир".as_bytes());
        w("b.txt", &encoding_rs::WINDOWS_1251.encode("скажи ПРИВЕТ").0);
        w("sub/c.txt", &"xпривет".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
        w("d.bin", &[0; 100]);

        let p = Params { masks: "*.txt".into(), ..params(t.path()) };
        assert_eq!(run(p), ["a.txt", "b.txt", "c.txt"]);
        let p = Params { text: "привет".into(), ..params(t.path()) };
        assert_eq!(run(p.clone()), ["a.txt", "b.txt", "c.txt"]);
        assert_eq!(run(Params { text_case: true, ..p.clone() }), ["c.txt"]);
        assert_eq!(run(Params { subdirs: false, ..p }), ["a.txt", "b.txt"]);
        let p = Params { min_size: Some(100), ..params(t.path()) };
        assert_eq!(run(p), ["d.bin"]);
        let p = Params { text: "прив.т".into(), text_regex: true, ..params(t.path()) };
        assert_eq!(run(p), ["a.txt"]);
    }

    #[test]
    fn match_across_chunks() {
        let t = tempfile::tempdir().unwrap();
        let mut data = vec![b'.'; CHUNK - 3];
        data.extend(b"needle");
        fs::write(t.path().join("big"), data).unwrap();
        assert_eq!(run(Params { text: "needle".into(), ..params(t.path()) }), ["big"]);
    }
}

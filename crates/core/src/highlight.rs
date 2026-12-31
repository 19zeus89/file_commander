//! Colours of source code. They are found in the background from the first line
//! on, because the meaning of a line depends on everything above it. The text
//! itself can be shown at once.

use crate::lines::Lines;
use crate::view::FileView;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

/// Larger files stay without colours.
pub const LIMIT: u64 = 4 << 20;
/// Longer lines are left out: nobody has written them by hand.
const LONG: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Comment,
    Text,
    Number,
    Keyword,
    Function,
    Type,
    /// A key of a table of settings or an attribute of a tag.
    Name,
    Wrong,
}

/// The bytes where another colour begins.
pub type Tones = Vec<(usize, Tone)>;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// The most special scope that is known decides.
static SCOPES: LazyLock<Vec<(Scope, Tone)>> = LazyLock::new(|| {
    use Tone::*;
    let list = [
        ("comment", Comment),
        ("meta.mapping.key", Name),
        ("support.type.property-name", Name),
        ("entity.other.attribute-name", Name),
        ("entity.name.tag", Keyword),
        ("entity.name.function", Function),
        ("support.function", Function),
        ("variable.function", Function),
        ("support.macro", Function),
        ("entity.name.section", Keyword),
        ("entity.name.heading", Keyword),
        ("markup.heading", Keyword),
        ("markup.raw", Text),
        ("markup.inserted", Comment),
        ("markup.deleted", Wrong),
        ("entity.name", Type),
        ("entity.other.inherited-class", Type),
        ("support.type", Type),
        ("support.class", Type),
        ("storage.type.numeric", Number),
        ("constant.numeric", Number),
        ("constant.character", Text),
        ("constant.other.color", Number),
        ("constant", Keyword),
        ("keyword.operator.word", Keyword),
        ("keyword.operator.logical.python", Keyword),
        ("keyword.operator", Normal),
        ("keyword.other.unit", Number),
        ("keyword", Keyword),
        ("storage", Keyword),
        ("variable.language", Keyword),
        // Code inside of a string or of another language.
        ("meta.interpolation", Normal),
        ("meta.template.expression", Normal),
        ("meta.embedded", Normal),
        ("source", Normal),
        ("string", Text),
    ];
    list.into_iter().map(|(s, t)| (Scope::new(s).expect("a scope"), t)).collect()
});

fn tone(stack: &ScopeStack) -> Tone {
    let known = |s: &Scope| SCOPES.iter().find(|(p, _)| p.is_prefix_of(*s)).map(|k| k.1);
    stack.scopes.iter().rev().find_map(known).unwrap_or(Tone::Normal)
}

/// Languages that are close enough to a known one.
fn relative(ext: &str) -> &str {
    match ext {
        "lpr" | "pp" | "dpr" | "lfm" => "pas",
        "jsx" | "mjs" | "cjs" => "js",
        "mts" | "cts" => "ts",
        "jsonc" | "jsonl" | "ndjson" | "geojson" | "webmanifest" | "ipynb" | "gltf" => "json",
        "xaml" | "axaml" | "csproj" | "vcxproj" | "props" | "targets" | "lpi" | "lpk" | "resx" => "xml",
        "ino" => "cpp",
        "cfg" | "conf" | "editorconfig" => "ini",
        "markdown" | "mdown" | "mkd" | "mdx" => "md",
        _ => ext,
    }
}

fn syntax(path: &Path, first: &str) -> Option<&'static SyntaxReference> {
    let set = &*SYNTAXES;
    let name = path.file_name()?.to_string_lossy();
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    set.find_syntax_by_extension(&name)
        .or_else(|| set.find_syntax_by_extension(&ext))
        .or_else(|| set.find_syntax_by_extension(relative(&ext)))
        // A line like "#!/bin/sh".
        .or_else(|| set.find_syntax_by_first_line(first))
        .filter(|s| s.name != "Plain Text")
}

struct Painter {
    state: ParseState,
    stack: ScopeStack,
}

impl Painter {
    fn new(syntax: &SyntaxReference) -> Painter {
        Painter { state: ParseState::new(syntax), stack: ScopeStack::new() }
    }

    fn line(&mut self, line: &str) -> Tones {
        let mut out = Tones::new();
        // Without the state of the parser the colours are only less exact.
        let Ok(ops) = self.state.parse_line(&format!("{line}\n"), &SYNTAXES) else { return out };
        let mut last = Tone::Normal;
        let mut from = 0;
        let mut now = tone(&self.stack);
        for (at, op) in ops {
            if at > from && now != last {
                out.push((from, now));
                last = now;
            }
            from = at;
            if self.stack.apply(&op).is_err() {
                return out;
            }
            now = tone(&self.stack);
        }
        if from < line.len() && now != last {
            out.push((from, now));
        }
        out
    }
}

#[derive(Default)]
struct Shared {
    lines: Mutex<Vec<Tones>>,
    /// Lines whose colours are known; `usize::MAX` when there is nothing to
    /// wait for.
    done: AtomicUsize,
    stop: AtomicBool,
}

/// The colours of a file, line by line as `FileView` has them.
pub struct Highlight(Arc<Shared>);

impl Drop for Highlight {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

impl Highlight {
    /// Nothing for files that have no colours for sure.
    pub fn start(file: &FileView) -> Option<Highlight> {
        if file.binary || file.size > LIMIT {
            return None;
        }
        let file = file.share().ok()?;
        let shared = Arc::<Shared>::default();
        let s = shared.clone();
        std::thread::spawn(move || {
            paint(&file, &s);
            s.done.store(usize::MAX, Ordering::Release);
        });
        Some(Highlight(shared))
    }

    /// Whether the colours of a line are known already.
    pub fn is_known(&self, n: usize) -> bool {
        n < self.0.done.load(Ordering::Acquire)
    }

    pub fn is_done(&self) -> bool {
        self.is_known(usize::MAX - 1)
    }

    pub fn tones(&self, n: usize) -> Tones {
        self.0.lines.lock().unwrap().get(n).cloned().unwrap_or_default()
    }
}

fn paint(file: &FileView, shared: &Shared) {
    let Some(syntax) = syntax(&file.typed(), &file.line(0)) else { return };
    let mut painter = Painter::new(syntax);
    let mut inside = false;
    let mut n = 0;
    while !shared.stop.load(Ordering::Relaxed) {
        // The last line may still grow while the file is being counted.
        let ready = file.is_indexed();
        if n + 1 >= file.count() && !(ready && n < file.count()) {
            if ready {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        // Pieces of a line that is too long for the viewer.
        let more = file.is_continued(n);
        let line = if more || inside { String::new() } else { file.line(n) };
        let tones = if line.is_empty() && (more || inside) || line.len() > LONG {
            Tones::new()
        } else {
            painter.line(&line)
        };
        inside = more;
        shared.lines.lock().unwrap().push(tones);
        n += 1;
        shared.done.store(n, Ordering::Release);
    }
}

/// Loads the languages, which takes a moment the first time.
pub fn prepare() {
    LazyLock::force(&SYNTAXES);
}

/// The state of the parser before a line, and up to where the colours of the lines
/// below would be right if it came to the same state again.
struct Mark {
    line: usize,
    end: usize,
    state: ParseState,
    stack: ScopeStack,
}

/// So many lines are between two marks.
const APART: usize = 32;

/// The colours of a text that is being changed. After a change only the lines whose
/// colours may be others are looked at again.
pub struct Colours {
    lines: Vec<Tones>,
    /// In the order of the lines; the first one is that of the line 0.
    marks: Vec<Mark>,
    /// The colours of so many lines are right, and the parser is before the next one.
    valid: usize,
    painter: Painter,
}

impl Colours {
    /// Nothing if the language is not known. `count`: how many lines there are.
    pub fn new(name: &Path, first: &str, count: usize) -> Option<Colours> {
        let painter = Painter::new(syntax(name, first)?);
        let start = Mark { line: 0, end: 0, state: painter.state.clone(), stack: painter.stack.clone() };
        Some(Colours { lines: vec![Tones::new(); count], marks: vec![start], valid: 0, painter })
    }

    pub fn tones(&self, n: usize) -> &[(usize, Tone)] {
        self.lines.get(n).map_or(&[], Vec::as_slice)
    }

    /// `old` lines from `first` on have been replaced by `new` others.
    pub fn change(&mut self, first: usize, old: usize, new: usize) {
        let first = first.min(self.lines.len());
        let old = old.min(self.lines.len() - first);
        let behind = first + old;
        for m in self.marks.iter_mut().filter(|m| m.line <= self.valid) {
            m.end = self.valid;
        }
        // The old colours of the same line are better than none until it is its turn.
        let mut lines: Vec<Tones> = self.lines[first..behind].iter().take(new).cloned().collect();
        lines.resize(new, Tones::new());
        self.lines.splice(first..behind, lines);
        self.marks.retain(|m| m.line <= first || m.line >= behind);
        for m in &mut self.marks {
            if m.line > first || m.line >= behind && m.line > 0 && old > 0 {
                m.line = m.line - old + new;
                m.end = (m.end.max(behind) - old + new).max(m.line);
            } else {
                m.end = m.end.min(first);
            }
        }
        if self.valid > first {
            self.go_to(first);
        }
    }

    /// Puts the parser to the last mark that is not behind a line.
    fn go_to(&mut self, line: usize) {
        let mark = self.marks.iter().rev().find(|m| m.line <= line).unwrap_or(&self.marks[0]);
        self.painter.state = mark.state.clone();
        self.painter.stack = mark.stack.clone();
        self.valid = mark.line;
    }

    /// Goes on until `stop`; tells whether there is more to do.
    pub fn work(&mut self, line: impl Fn(usize) -> String, stop: impl Fn() -> bool) -> bool {
        while self.valid < self.lines.len() {
            let n = self.valid;
            // The first of the marks that are not before this line.
            let i = self.marks.partition_point(|m| m.line < n);
            match self.marks.get(i).filter(|m| m.line == n) {
                Some(m) if m.end > n && m.state == self.painter.state && m.stack == self.painter.stack => {
                    // Everything is as before from here on.
                    let end = m.end.min(self.lines.len());
                    let before = self.marks.iter().rev().find(|m| m.line <= end).map_or(0, |m| m.line);
                    if end == self.lines.len() || before > n {
                        self.go_to(end);
                        if end == self.lines.len() {
                            self.valid = end;
                            return false;
                        }
                        self.marks.iter_mut().filter(|m| m.line <= end).for_each(|m| m.end = 0);
                        continue;
                    }
                }
                Some(_) => {
                    let m = &mut self.marks[i];
                    (m.state, m.stack, m.end) = (self.painter.state.clone(), self.painter.stack.clone(), 0);
                }
                None if n - self.marks[i.max(1) - 1].line >= APART => {
                    let (state, stack) = (self.painter.state.clone(), self.painter.stack.clone());
                    self.marks.insert(i, Mark { line: n, end: 0, state, stack });
                }
                None => {}
            }
            let text = line(n);
            self.lines[n] = if text.len() > LONG { Tones::new() } else { self.painter.line(&text) };
            self.valid += 1;
            if stop() {
                break;
            }
        }
        self.valid < self.lines.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After any changes the colours are those of a text that has just been opened.
    #[test]
    fn a_text_that_is_being_changed() {
        let source: Vec<String> = include_str!("fsutil.rs").lines().take(700).map(str::to_string).collect();
        let name = Path::new("a.rs");
        let whole = |lines: &[String]| {
            let mut c = Colours::new(name, &lines[0], lines.len()).unwrap();
            assert!(!c.work(|n| lines[n].clone(), || false));
            c.lines
        };
        let mut lines = source.clone();
        let mut c = Colours::new(name, &lines[0], lines.len()).unwrap();
        let mut seed = 7u32;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize % n.max(1)
        };
        for step in 0..60 {
            let first = random(lines.len());
            let old = random(4).min(lines.len() - first);
            let kinds = ["/*", "*/", "let a = \"b\";", "\"", "fn x() {", "", "// c"];
            let new: Vec<String> = (0..random(4)).map(|_| kinds[random(kinds.len())].to_string()).collect();
            c.change(first, old, new.len());
            lines.splice(first..first + old, new);
            // Often another change comes before everything has been looked at.
            let some = std::cell::Cell::new(random(500));
            let stop = || some.replace(some.get().saturating_sub(1)) == 0;
            if c.work(|n| lines[n].clone(), stop) && step % 3 == 0 {
                assert!(!c.work(|n| lines[n].clone(), || false));
            }
            if step % 3 == 0 || step == 59 {
                c.work(|n| lines[n].clone(), || false);
                let right = whole(&lines);
                let wrong = (0..lines.len()).find(|n| c.lines[*n] != right[*n]);
                assert_eq!((c.lines.len(), wrong), (right.len(), None), "step {step}");
            }
        }
        // A letter in the middle costs only a few lines.
        let mut c = Colours::new(name, &source[0], source.len()).unwrap();
        c.work(|n| source[n].clone(), || false);
        c.change(300, 1, 1);
        let seen = std::cell::Cell::new(0);
        let count = |n: usize| {
            seen.set(seen.get() + 1);
            source[n].clone()
        };
        assert!(!c.work(count, || false));
        assert!(seen.get() <= 3 * APART, "{}", seen.get());
    }

    fn colours(name: &str, text: &str) -> Vec<Vec<(String, Tone)>> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        let file = FileView::open(&path).unwrap();
        let h = Highlight::start(&file).unwrap();
        while !h.is_done() {
            std::thread::sleep(Duration::from_millis(2));
        }
        let line = |n| {
            let (text, tones) = (file.line(n), h.tones(n));
            let end = |i: usize| tones.get(i + 1).map_or(text.len(), |t| t.0);
            let piece = |(i, t): (usize, &(usize, Tone))| (text[t.0..end(i)].trim().into(), t.1);
            tones.iter().enumerate().map(piece).collect()
        };
        (0..file.count()).map(line).collect()
    }

    fn has(line: &[(String, Tone)], text: &str, tone: Tone) {
        assert!(line.contains(&(text.into(), tone)), "{text}: {line:?}");
    }

    #[test]
    fn code() {
        let c = colours("a.rs", "/* long\nкомментарий */ let x = 12;\nfn go() { \"да\" }\n");
        has(&c[0], "/* long", Tone::Comment);
        has(&c[1], "комментарий */", Tone::Comment);
        has(&c[1], "let", Tone::Keyword);
        has(&c[1], "12", Tone::Number);
        has(&c[2], "go", Tone::Function);
        has(&c[2], "\"да\"", Tone::Text);
        has(&colours("a.py", "def f(): # no\n")[0], "# no", Tone::Comment);
        has(&colours("run", "#!/bin/bash\nif true; then\n")[1], "if", Tone::Keyword);
    }

    #[test]
    fn languages() {
        let known = [
            "rs", "c", "h", "cpp", "hpp", "cs", "java", "kt", "py", "js", "jsx", "ts", "tsx", "go",
            "rb", "php", "pas", "lpr", "lua", "pl", "swift", "html", "css", "scss", "xml", "json",
            "yaml", "toml", "sql", "sh", "vue", "xaml", "ini", "bat", "ps1", "diff", "md", "cmake",
        ];
        let lost: Vec<_> =
            known.iter().filter(|e| syntax(Path::new(&format!("a.{e}")), "").is_none()).collect();
        assert!(lost.is_empty(), "{lost:?}");
        for name in ["Makefile", "Dockerfile", "CMakeLists.txt", "A.RS"] {
            assert!(syntax(Path::new(name), "").is_some(), "{name}");
        }
        assert!(syntax(Path::new("a.txt"), "just words").is_none());
    }

    #[test]
    fn no_colours() {
        assert!(colours("a.txt", "if 1\n").iter().all(Vec::is_empty));
        // The line after a very long one is coloured again.
        let text = format!("let a = \"{}\";\nlet b = 1;\n", "x".repeat(LONG));
        let c = colours("a.rs", &text);
        assert!(c[0].is_empty());
        let next = c.iter().find(|l| !l.is_empty()).unwrap();
        has(next, "let", Tone::Keyword);
    }

    /// `cargo test --release -p commander-core speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn speed() {
        let source = include_str!("ops.rs");
        for (name, text) in [("a.rs", source.repeat((1 << 20) / source.len() + 1))] {
            let t = std::time::Instant::now();
            LazyLock::force(&SYNTAXES);
            println!("load {:?}", t.elapsed());
            let t = std::time::Instant::now();
            let n = colours(name, &text).len();
            println!("{name}: {n} lines, {} KB in {:?}", text.len() >> 10, t.elapsed());
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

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

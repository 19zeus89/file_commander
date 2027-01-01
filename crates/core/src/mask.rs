//! File masks: `*.txt;*.doc|*.bak` — separated by `;`, exclusions after `|`.

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Any,
    One,
    Ch(char),
}

#[derive(Clone, Debug)]
pub struct Mask {
    toks: Vec<Tok>,
    case: bool,
    /// `*.` means "no extension", as in the original program.
    no_ext: bool,
}

impl Mask {
    pub fn new(pattern: &str, case: bool) -> Self {
        // DOS habit: `*.*` means every file, even one without a dot.
        let no_ext = pattern == "*.";
        let pattern = if pattern == "*.*" { "*" } else { pattern };
        let mut toks = Vec::new();
        for c in pattern.chars() {
            let t = match c {
                '*' => Tok::Any,
                '?' => Tok::One,
                c if case => Tok::Ch(c),
                c => Tok::Ch(fold(c)),
            };
            if t == Tok::Any && toks.last() == Some(&Tok::Any) {
                continue;
            }
            toks.push(t);
        }
        Mask { toks, case, no_ext }
    }

    pub fn matches(&self, name: &str) -> bool {
        if self.no_ext {
            return !name.trim_start_matches('.').contains('.');
        }
        let text: Vec<char> = if self.case {
            name.chars().collect()
        } else {
            name.chars().map(fold).collect()
        };
        let (mut t, mut p) = (0, 0);
        let mut star: Option<(usize, usize)> = None;
        while t < text.len() {
            match self.toks.get(p) {
                Some(Tok::Any) => {
                    star = Some((p, t));
                    p += 1;
                }
                Some(Tok::One) => {
                    t += 1;
                    p += 1;
                }
                Some(Tok::Ch(c)) if *c == text[t] => {
                    t += 1;
                    p += 1;
                }
                _ => match star {
                    Some((sp, st)) => {
                        p = sp + 1;
                        t = st + 1;
                        star = Some((sp, st + 1));
                    }
                    None => return false,
                },
            }
        }
        self.toks[p..].iter().all(|t| *t == Tok::Any)
    }
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

#[derive(Clone, Debug)]
pub struct MaskList {
    include: Vec<Mask>,
    exclude: Vec<Mask>,
}

impl MaskList {
    pub fn new(text: &str, case: bool) -> Self {
        let (inc, exc) = text.split_once('|').unwrap_or((text, ""));
        let parse = |s: &str| {
            s.split(';')
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(|m| Mask::new(m, case))
                .collect::<Vec<_>>()
        };
        MaskList { include: parse(inc), exclude: parse(exc) }
    }

    /// An empty include part accepts everything.
    pub fn matches(&self, name: &str) -> bool {
        (self.include.is_empty() || self.include.iter().any(|m| m.matches(name)))
            && !self.exclude.iter().any(|m| m.matches(name))
    }
}

/// Applies a target mask such as `*.bak` or `new_*.*` to a file name. Unlike in
/// DOS and in the original, letters of the mask do not eat letters of the
/// name: `old_*.*` makes `old_photo.jpg`, not `old_o.jpg`.
pub fn apply_rename_mask(name: &str, mask: &str) -> String {
    fn part(src: &str, mask: &str) -> String {
        let src: Vec<char> = src.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        for c in mask.chars() {
            match c {
                '*' => {
                    out.extend(&src[i.min(src.len())..]);
                    i = src.len();
                }
                '?' => {
                    out.extend(src.get(i));
                    i += 1;
                }
                c => out.push(c),
            }
        }
        out
    }
    let (stem, ext) = crate::entry::split_ext(name);
    match mask.rfind('.') {
        Some(dot) => {
            let e = part(ext, &mask[dot + 1..]);
            // The dot at the end of a name makes room for the one of the mask.
            let n = part(if e.is_empty() { stem } else { stem.strip_suffix('.').unwrap_or(stem) }, &mask[..dot]);
            if e.is_empty() { n } else { format!("{n}.{e}") }
        }
        None => part(name, mask),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        let m = |p: &str, n: &str| Mask::new(p, false).matches(n);
        assert!(m("*.txt", "Readme.TXT"));
        assert!(!m("*.txt", "readme.txt.bak"));
        assert!(m("*.*", "Makefile"));
        assert!(m("a?c*", "abcdef"));
        assert!(!m("a?c", "ac"));
        assert!(m("*a*b*c", "xxaxxbxxbc"));
        assert!(m("ФАЙЛ*", "файл.txt"));
        assert!(m("*.", "Makefile"));
        assert!(!m("*.", "a.txt"));
        assert!(!Mask::new("*.TXT", true).matches("a.txt"));
    }

    #[test]
    fn lists_with_exclusion() {
        let m = MaskList::new("*.rs; *.toml|test*", false);
        assert!(m.matches("main.rs"));
        assert!(m.matches("Cargo.toml"));
        assert!(!m.matches("tests.rs"));
        assert!(!m.matches("a.c"));
        assert!(MaskList::new("", false).matches("anything"));
        assert!(!MaskList::new("|*.bak", false).matches("x.bak"));
    }

    #[test]
    fn rename_masks() {
        assert_eq!(apply_rename_mask("photo.jpg", "*.bak"), "photo.bak");
        assert_eq!(["*.*", "*.bak", "new *.*"].map(|m| apply_rename_mask("dot.", m)), ["dot.", "dot.bak", "new dot."]);
        assert_eq!(apply_rename_mask("photo.jpg", "old_*.*"), "old_photo.jpg");
        assert_eq!(apply_rename_mask("photo.jpg", "x.txt"), "x.txt");
        assert_eq!(apply_rename_mask("Makefile", "*.*"), "Makefile");
    }
}

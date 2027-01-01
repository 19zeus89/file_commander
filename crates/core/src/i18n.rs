//! Translations. The program itself knows only English; every other language is a
//! file `lang/<code>.json`, where the English text is the key:
//!
//! ```json
//! { "name": "Deutsch", "formats": { "decimal": "," }, "strings": { "Copy": "Kopieren" } }
//! ```

use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};

/// How numbers and dates are written. What is missing is written as in English.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Formats {
    pub decimal: String,
    pub thousands: String,
    /// "dd.mm.yyyy"
    pub date: String,
    /// The names of the months after the number of a day.
    pub months: Vec<String>,
    pub short_months: Vec<String>,
    /// From Sunday on.
    pub days: Vec<String>,
    pub short_days: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Translation {
    #[serde(skip)]
    pub code: String,
    /// How the language calls itself.
    pub name: String,
    pub formats: Formats,
    pub strings: HashMap<String, String>,
}

impl Translation {
    fn find(&self, text: &str) -> Option<&str> {
        self.strings.get(text).map(String::as_str).filter(|t| !t.is_empty())
    }

    pub fn tr(&self, text: &str) -> String {
        self.find(text).unwrap_or(text).to_string()
    }
}

/// `None` is English.
static CURRENT: RwLock<Option<&'static Translation>> = RwLock::new(None);

pub struct Language {
    pub code: String,
    pub name: String,
}

/// The order in lists; other languages follow by their codes.
const ORDER: [&str; 14] = ["en", "uk", "ru", "de", "fr", "es", "it", "pl", "pt", "ro", "bg", "vi", "zh", "ja"];

/// English and all languages that have a file. They are looked for once.
pub fn languages() -> &'static [Language] {
    static ALL: OnceLock<Vec<Language>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut found = BTreeMap::from([("en".to_string(), "English".to_string())]);
        for dir in folders() {
            for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = file.path();
                let code = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                if path.extension().is_some_and(|e| e == "json") && !found.contains_key(&code) {
                    if let Some(t) = read(&path) {
                        found.insert(code, t.name);
                    }
                }
            }
        }
        let mut all: Vec<Language> = found.into_iter().map(|(code, name)| Language { code, name }).collect();
        all.sort_by_key(|l| ORDER.iter().position(|o| *o == l.code).unwrap_or(ORDER.len()));
        all
    })
}

/// Where the files may be; the user's own ones come first.
fn folders() -> Vec<PathBuf> {
    let mut out = vec![crate::config::Config::dir().join("lang")];
    let exe = std::env::current_exe().and_then(|e| e.canonicalize()).unwrap_or_default();
    if let Some(dir) = exe.parent() {
        out.push(dir.join("lang"));
        #[cfg(target_os = "macos")]
        out.push(dir.join("../Resources/lang"));
        #[cfg(all(unix, not(target_os = "macos")))]
        out.push(dir.join("../share/commander/lang"));
    }
    // The program is tried out from the folder of the sources.
    #[cfg(debug_assertions)]
    out.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lang"));
    out
}

fn read(path: &Path) -> Option<Translation> {
    let text = std::fs::read_to_string(path).ok()?;
    let t: Translation = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    (!t.name.is_empty()).then_some(t)
}

/// The file of a language. It is read once and stays in the memory: texts of it
/// may be anywhere.
pub fn translation(code: &str) -> Option<&'static Translation> {
    static READ: Mutex<BTreeMap<String, Option<&'static Translation>>> = Mutex::new(BTreeMap::new());
    // The code comes from the settings and must not lead to another folder.
    if code == "en" || code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let mut all = READ.lock().unwrap();
    *all.entry(code.to_string()).or_insert_with(|| {
        let mut t = folders().iter().find_map(|d| read(&d.join(format!("{code}.json"))))?;
        t.code = code.to_string();
        Some(Box::leak(Box::new(t)))
    })
}

/// "auto" follows the system. Returns the code of the language that is used now:
/// it is English if there is no file.
pub fn set_language(code: &str) -> &'static str {
    let found = match code {
        "auto" | "" => {
            // "pt-BR" is better than "pt", if somebody has made it.
            let full = sys_locale::get_locale().unwrap_or_default().replace('_', "-");
            translation(&full).or_else(|| translation(&system_language()))
        }
        code => translation(code),
    };
    *CURRENT.write().unwrap() = found;
    found.map_or("en", |t| &t.code)
}

/// Two-letter code of the system language.
pub fn system_language() -> String {
    sys_locale::get_locale().unwrap_or_default().chars().take(2).collect::<String>().to_lowercase()
}

/// How the current language writes numbers and dates; `None` is English.
pub fn formats() -> Option<&'static Formats> {
    (*CURRENT.read().unwrap()).map(|t| &t.formats)
}

/// The translation, if there is one.
pub fn find(text: &str) -> Option<&'static str> {
    let now = *CURRENT.read().unwrap();
    now.and_then(|t| t.find(text))
}

pub fn tr(text: &str) -> String {
    find(text).unwrap_or(text).to_string()
}

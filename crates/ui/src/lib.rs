//! Generated code of the interface. It is a crate of its own so that changes
//! in the logic do not recompile it.
slint::include_modules!();

use std::borrow::Cow;

/// Finds the translation of an English text.
pub type Find = fn(&str) -> Option<&'static str>;

struct Translator(Find);

impl tr::Translator for Translator {
    fn translate<'a>(&'a self, text: &'a str, _: Option<&'a str>) -> Cow<'a, str> {
        (self.0)(text).unwrap_or(text).into()
    }

    // No text of the interface has a plural of its own.
    fn ntranslate<'a>(&'a self, n: u64, one: &'a str, many: &'a str, _: Option<&'a str>) -> Cow<'a, str> {
        let text = if n == 1 { one } else { many };
        (self.0)(text).unwrap_or(text).into()
    }
}

/// All texts of the markup are asked again, so this is also what has to be called
/// after another language was chosen. There has to be a window already.
pub fn translate_with(find: Find) {
    let none = || Err(slint::PlatformError::NoPlatform);
    let set = i_slint_core::with_global_context(none, |c| c.set_external_translator(Some(Box::new(Translator(find)))));
    debug_assert!(set.is_ok(), "translations need a window");
}

/// The fonts for Chinese, Japanese and Korean characters. One font seldom has
/// all of them, and many look different in each language, so the one for the
/// language of the program comes first and the others fill its gaps.
pub fn east_asian_fonts(language: &str) {
    use slint::fontique_012::{fontique, shared_collection};
    const CHINESE: [&str; 3] = ["Microsoft YaHei UI", "PingFang SC", "Noto Sans CJK SC"];
    const JAPANESE: [&str; 3] = ["Yu Gothic UI", "Hiragino Sans", "Noto Sans CJK JP"];
    const KOREAN: [&str; 3] = ["Malgun Gothic", "Apple SD Gothic Neo", "Noto Sans CJK KR"];
    let mut fonts = shared_collection();
    for script in [b"Hani", b"Hira", b"Kana", b"Bopo", b"Hang"] {
        let order = match script {
            b"Hira" | b"Kana" => [JAPANESE, CHINESE, KOREAN],
            b"Hang" => [KOREAN, CHINESE, JAPANESE],
            _ if language == "ja" => [JAPANESE, CHINESE, KOREAN],
            _ => [CHINESE, JAPANESE, KOREAN],
        };
        let mut found: Vec<_> = order.as_flattened().iter().filter_map(|f| fonts.family_id(f)).collect();
        let key = fontique::FallbackKey::new(fontique::Script::from_bytes(*script), None);
        for other in fonts.fallback_families(key) {
            if !found.contains(&other) {
                found.push(other);
            }
        }
        fonts.set_fallbacks(key, found.into_iter());
    }
}

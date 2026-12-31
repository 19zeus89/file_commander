//! Slint asks an object with this trait for translations. The published crate
//! `tr` is made for gettext, and nothing else of it is needed here.

use std::borrow::Cow;

pub trait Translator: Send + Sync {
    fn translate<'a>(&'a self, string: &'a str, context: Option<&'a str>) -> Cow<'a, str>;

    fn ntranslate<'a>(
        &'a self,
        n: u64,
        singular: &'a str,
        plural: &'a str,
        context: Option<&'a str>,
    ) -> Cow<'a, str>;
}

//! Markdown for the viewer: a flat list of paragraphs that knows nothing about
//! fonts and windows.

use pulldown_cmark::{
    Alignment, BlockQuoteKind, Event, Options, Parser, Tag, TagEnd, TextMergeStream,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<Rc<str>>,
    /// The span is a picture, its text is the description.
    pub image: Option<Rc<str>>,
}

/// A piece of the text of a paragraph; the pieces follow one another.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub from: usize,
    pub to: usize,
    pub style: Style,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Heading(u8),
    Code,
    Rule,
    /// Cells follow one another, row by row; the row 0 is the header.
    Cell { table: usize, row: usize, column: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nest {
    Quote,
    List,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Marker {
    Bullet,
    Number(u64),
    Task(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Para {
    pub kind: Kind,
    pub text: String,
    pub spans: Vec<Span>,
    /// What it is inside of, from the outside in.
    pub nest: Vec<Nest>,
    pub marker: Option<Marker>,
    /// An item of a list without empty lines between the items.
    pub tight: bool,
}

#[derive(Debug, Default)]
pub struct Doc {
    pub paras: Vec<Para>,
    /// Alignment of the columns.
    pub tables: Vec<Vec<Align>>,
    /// Names for links inside of the document and their paragraphs.
    pub anchors: HashMap<String, usize>,
}

pub fn is_markdown(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    matches!(ext.as_deref(), Some("md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdwn" | "mdx"))
}

/// Where a link of a document leads.
#[derive(Debug, PartialEq)]
pub enum Target {
    Web(String),
    File(PathBuf),
    Anchor(String),
}

impl Target {
    /// `None` for everything that a document has no business opening.
    pub fn of(link: &str, document: &Path) -> Option<Target> {
        let link = link.trim();
        if let Some(name) = link.strip_prefix('#') {
            return Some(Target::Anchor(percent(name)));
        }
        let scheme = link.split_once(':').map(|(s, _)| s.to_ascii_lowercase());
        match scheme.as_deref() {
            Some("http" | "https" | "mailto") => return Some(Target::Web(link.to_string())),
            // "C:" is a drive.
            Some(s) if s.len() > 1 && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) => {
                return None;
            }
            _ => {}
        }
        let path = percent(link.split(['#', '?']).next().unwrap_or_default());
        // A network path would make Windows sign in on somebody's server as
        // soon as the document is shown.
        let network = |c: char| c == '/' || c == '\\';
        if path.is_empty() || (path.starts_with(network) && path[1..].starts_with(network)) {
            return None;
        }
        Some(Target::File(document.parent()?.join(path)))
    }
}

fn percent(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        let hex = tail.get(..2).and_then(|h| std::str::from_utf8(h).ok());
        match hex.filter(|_| b == b'%').and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(x) => {
                out.push(x);
                rest = &tail[2..];
            }
            None => {
                out.push(b);
                rest = tail;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// The name GitHub gives to a heading.
fn slug(title: &str) -> String {
    title
        .trim()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

impl Doc {
    pub fn parse(source: &str) -> Doc {
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_GFM
            | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
        let mut b = Builder::default();
        for e in TextMergeStream::new(Parser::new_ext(source, options)) {
            b.event(e);
        }
        b.flush();
        b.doc
    }

    /// What separates a paragraph from the next one in copied text.
    pub fn joint(&self, i: usize) -> &'static str {
        let (Some(a), Some(b)) = (self.paras.get(i), self.paras.get(i + 1)) else { return "" };
        match (a.kind, b.kind) {
            (Kind::Cell { table: t, row: r, .. }, Kind::Cell { table, row, .. }) if t == table => {
                if r == row { "\t" } else { "\n" }
            }
            _ if a.tight => "\n",
            _ => "\n\n",
        }
    }
}

#[derive(Default)]
struct Builder {
    doc: Doc,
    text: String,
    spans: Vec<Span>,
    kind: Option<Kind>,
    bold: usize,
    italic: usize,
    strike: usize,
    code: usize,
    links: Vec<Rc<str>>,
    /// The picture whose description is being read.
    image: Option<(Rc<str>, String)>,
    nest: Vec<Nest>,
    /// Numbers of the lists that are open.
    lists: Vec<Option<u64>>,
    marker: Option<Marker>,
    /// Paragraphs inside of the items mean that the list is a loose one.
    loose: bool,
    /// A block of HTML is collected as a whole.
    html: Option<String>,
    /// Inside of <script> and the like.
    skip: Option<String>,
}

impl Builder {
    fn flush(&mut self) {
        let kind = self.kind.take().unwrap_or(Kind::Text);
        let end = match kind {
            Kind::Code => self.text.strip_suffix('\n').map_or(self.text.len(), str::len),
            _ => self.text.trim_end().len(),
        };
        self.text.truncate(end);
        for s in &mut self.spans {
            s.to = s.to.min(end);
        }
        self.spans.retain(|s| s.from < s.to);
        let empty = self.text.is_empty();
        let always = matches!(kind, Kind::Rule | Kind::Code | Kind::Cell { .. });
        if empty && self.marker.is_none() && !always {
            return;
        }
        if let (Kind::Heading(_), false) = (kind, empty) {
            let name = slug(&self.text);
            let free = (0..)
                .map(|n| if n == 0 { name.clone() } else { format!("{name}-{n}") })
                .find(|n| !self.doc.anchors.contains_key(n));
            self.anchor(free.unwrap_or(name));
        }
        self.doc.paras.push(Para {
            kind,
            text: std::mem::take(&mut self.text),
            spans: std::mem::take(&mut self.spans),
            nest: self.nest.clone(),
            marker: self.marker.take(),
            tight: !self.lists.is_empty() && !self.loose,
        });
    }

    /// The next paragraph gets a name.
    fn anchor(&mut self, name: String) {
        let at = self.doc.paras.len();
        self.doc.anchors.entry(name).or_insert(at);
    }

    fn style(&self) -> Style {
        Style {
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            code: self.code > 0,
            link: self.links.last().cloned(),
            image: None,
        }
    }

    fn push(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        let from = self.text.len();
        self.text += text;
        let to = self.text.len();
        match self.spans.last_mut() {
            Some(s) if s.style == style && style.image.is_none() => s.to = to,
            _ => self.spans.push(Span { from, to, style }),
        }
    }

    /// Text in which addresses become links by themselves.
    fn prose(&mut self, text: &str) {
        static URL: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r#"\b(https?://|www\.)[^\s<>"`]+"#).unwrap());
        if let Some((_, alt)) = &mut self.image {
            *alt += text;
            return;
        }
        let style = self.style();
        if style.link.is_some() || style.code || self.kind == Some(Kind::Code) {
            return self.push(text, style);
        }
        let mut done = 0;
        for m in URL.find_iter(text) {
            let mut url = m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '*', '_']);
            // The bracket belongs to the sentence unless the address has its pair.
            while url.ends_with(')') && url.matches(')').count() > url.matches('(').count() {
                url = &url[..url.len() - 1];
            }
            let full = if url.starts_with("www.") { format!("https://{url}") } else { url.into() };
            self.push(&text[done..m.start()], style.clone());
            self.push(url, Style { link: Some(full.into()), ..style.clone() });
            done = m.start() + url.len();
        }
        self.push(&text[done..], style);
    }

    fn picture(&mut self, source: Rc<str>, alt: &str) {
        let name = || source.rsplit(['/', '\\']).next().unwrap_or_default().to_string();
        let alt = alt.split_whitespace().collect::<Vec<_>>().join(" ");
        let alt = if alt.is_empty() { name() } else { alt };
        let alt = if alt.is_empty() { "…".to_string() } else { alt };
        self.push(&alt, Style { image: Some(source), ..self.style() });
    }

    fn event(&mut self, e: Event) {
        if let Some(html) = &mut self.html {
            match e {
                Event::Html(t) | Event::Text(t) | Event::InlineHtml(t) => *html += &t,
                Event::SoftBreak | Event::HardBreak => html.push('\n'),
                Event::End(TagEnd::HtmlBlock) => {
                    let html = self.html.take().unwrap_or_default();
                    self.html(&html);
                    // A picture or a caption of its own.
                    if self.links.is_empty() {
                        self.flush();
                    }
                }
                _ => {}
            }
            return;
        }
        match e {
            Event::Start(t) => self.start(t),
            Event::End(t) => self.end(t),
            Event::Text(t) => self.prose(&t),
            Event::Code(t) => {
                if self.image.is_some() {
                    return self.prose(&t);
                }
                self.code += 1;
                let style = self.style();
                self.push(&t, style);
                self.code -= 1;
            }
            Event::Html(t) | Event::InlineHtml(t) => self.html(&t),
            Event::SoftBreak => self.prose(" "),
            Event::HardBreak => self.prose("\n"),
            Event::Rule => {
                self.flush();
                self.kind = Some(Kind::Rule);
                self.flush();
            }
            Event::TaskListMarker(on) => self.marker = Some(Marker::Task(on)),
            Event::FootnoteReference(name) => {
                let link = Some(format!("#footnote-{name}").into());
                self.push(&format!("[{name}]"), Style { link, ..self.style() });
            }
            Event::InlineMath(t) | Event::DisplayMath(t) => self.prose(&t),
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {
                self.loose = true;
                self.flush();
            }
            Tag::Heading { level, .. } => {
                self.flush();
                self.kind = Some(Kind::Heading(level as u8));
            }
            Tag::BlockQuote(kind) => {
                self.flush();
                self.nest.push(Nest::Quote);
                let title = match kind {
                    Some(BlockQuoteKind::Note) => "Note",
                    Some(BlockQuoteKind::Tip) => "Tip",
                    Some(BlockQuoteKind::Important) => "Important",
                    Some(BlockQuoteKind::Warning) => "Warning",
                    Some(BlockQuoteKind::Caution) => "Caution",
                    None => return,
                };
                self.push(title, Style { bold: true, ..Default::default() });
                self.flush();
            }
            Tag::CodeBlock(_) | Tag::MetadataBlock(_) => {
                self.flush();
                self.kind = Some(Kind::Code);
            }
            Tag::HtmlBlock => self.html = Some(String::new()),
            Tag::List(first) => {
                self.flush();
                self.lists.push(first);
                self.loose = false;
            }
            Tag::Item => {
                self.flush();
                self.nest.push(Nest::List);
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        Marker::Number(*n - 1)
                    }
                    _ => Marker::Bullet,
                });
            }
            Tag::FootnoteDefinition(name) => {
                self.flush();
                self.anchor(format!("footnote-{name}"));
                self.push(&format!("[{name}] "), Style::default());
            }
            Tag::Table(align) => {
                self.flush();
                let align = align.iter().map(|a| match a {
                    Alignment::Center => Align::Center,
                    Alignment::Right => Align::Right,
                    _ => Align::Left,
                });
                self.doc.tables.push(align.collect());
            }
            Tag::TableHead | Tag::TableRow => {}
            Tag::TableCell => {
                let table = self.doc.tables.len() - 1;
                let (row, column) = match self.doc.paras.last().map(|p| p.kind) {
                    Some(Kind::Cell { table: t, row, column }) if t == table => {
                        let wrap = column + 1 >= self.doc.tables[table].len();
                        if wrap { (row + 1, 0) } else { (row, column + 1) }
                    }
                    _ => (0, 0),
                };
                self.kind = Some(Kind::Cell { table, row, column });
            }
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => self.links.push(dest_url.as_ref().into()),
            Tag::Image { dest_url, .. } => {
                self.image = Some((dest_url.as_ref().into(), String::new()));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock | TagEnd::TableCell => {
                self.flush()
            }
            TagEnd::MetadataBlock(_) | TagEnd::FootnoteDefinition => self.flush(),
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.nest.pop();
            }
            TagEnd::Item => {
                self.flush();
                self.nest.pop();
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                // Whatever follows the list is apart from it.
                if let (true, Some(p)) = (self.lists.is_empty(), self.doc.paras.last_mut()) {
                    p.tight = false;
                }
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image => {
                if let Some((source, alt)) = self.image.take() {
                    self.picture(source, &alt);
                }
            }
            _ => {}
        }
    }

    /// The part of HTML that people put into their documents; unknown tags
    /// are dropped and their text stays.
    fn html(&mut self, html: &str) {
        let mut rest = html;
        while !rest.is_empty() {
            if let Some(name) = self.skip.clone() {
                let end = format!("</{name}");
                let Some(at) = rest.to_ascii_lowercase().find(&end) else { return };
                rest = &rest[at..];
                self.skip = None;
            }
            if let Some(tail) = rest.strip_prefix("<!--") {
                rest = tail.find("-->").map_or("", |i| &tail[i + 3..]);
                continue;
            }
            let is_tag = rest.starts_with('<')
                && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c));
            if is_tag {
                let Some(end) = tag_end(rest) else { return };
                self.tag(&rest[1..end]);
                rest = &rest[end + 1..];
                continue;
            }
            let skip = rest.starts_with('<') as usize;
            let end = rest[skip..].find('<').map_or(rest.len(), |i| i + skip);
            let text = entities(&rest[..end]);
            let mut words = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let gap = !self.text.is_empty() && !self.text.ends_with(char::is_whitespace);
            if text.starts_with(char::is_whitespace) && gap {
                words.insert(0, ' ');
            }
            if text.ends_with(char::is_whitespace) && !words.trim().is_empty() {
                words.push(' ');
            }
            self.prose(&words);
            rest = &rest[end..];
        }
    }

    fn tag(&mut self, tag: &str) {
        let close = tag.starts_with('/');
        let body = tag.trim_start_matches('/');
        let name = body
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let count = |n: &mut usize| *n = if close { n.saturating_sub(1) } else { *n + 1 };
        if let Some(id) = attribute(body, "id").or_else(|| attribute(body, "name")) {
            self.anchor(id);
        }
        match name.as_str() {
            "br" => self.prose("\n"),
            "hr" => self.event(Event::Rule),
            "img" => {
                let source = attribute(body, "src").unwrap_or_default();
                let alt = attribute(body, "alt").unwrap_or_default();
                self.picture(source.as_str().into(), &alt);
            }
            "a" if close => {
                self.links.pop();
            }
            // An anchor without an address still has a closing tag.
            "a" => self.links.push(attribute(body, "href").unwrap_or_default().as_str().into()),
            "b" | "strong" | "summary" | "th" | "dt" => {
                if name == "summary" && !close {
                    self.flush();
                }
                count(&mut self.bold);
                if name == "summary" && close {
                    self.flush();
                }
            }
            "i" | "em" | "cite" => count(&mut self.italic),
            "s" | "del" | "strike" => count(&mut self.strike),
            "code" | "kbd" | "tt" | "samp" => count(&mut self.code),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                if !close {
                    self.kind = Some(Kind::Heading(name.as_bytes()[1] - b'0'));
                }
            }
            "script" | "style" if !close => self.skip = Some(name),
            "p" | "div" | "ul" | "ol" | "table" | "tr" | "details" | "center" | "dd" | "section"
            | "picture" => self.flush(),
            "li" => {
                self.flush();
                if close {
                    if self.nest.last() == Some(&Nest::List) {
                        self.nest.pop();
                    }
                } else {
                    self.nest.push(Nest::List);
                    self.marker = Some(Marker::Bullet);
                }
            }
            "td" => self.prose(" "),
            _ => {}
        }
    }
}

/// The ">" that closes a tag, not one inside of an attribute.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '>' => return Some(i),
            None => {}
        }
    }
    None
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    static ATTRIBUTE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"\s([A-Za-z-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap()
    });
    ATTRIBUTE.captures_iter(tag).find(|c| c[1].eq_ignore_ascii_case(name)).and_then(|c| {
        let value = c.get(2).or(c.get(3)).or(c.get(4))?;
        Some(entities(value.as_str()))
    })
}

fn entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    [("&nbsp;", "\u{a0}"), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"),
     ("&copy;", "©"), ("&mdash;", "—"), ("&ndash;", "–"), ("&amp;", "&")]
        .iter()
        .fold(s.to_string(), |s, (from, to)| s.replace(from, to))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(d: &Doc) -> Vec<&str> {
        d.paras.iter().map(|p| p.text.as_str()).collect()
    }

    #[test]
    fn paragraphs_and_styles() {
        let d = Doc::parse("# Заголовок\n\nОбычный **жирный *и курсив*** `код`,\nдальше ~~нет~~.  \nстрока\n\n---\n");
        assert_eq!(texts(&d), ["Заголовок", "Обычный жирный и курсив код, дальше нет.\nстрока", ""]);
        assert_eq!(d.paras[0].kind, Kind::Heading(1));
        assert_eq!(d.paras[2].kind, Kind::Rule);
        let p = &d.paras[1];
        let find = |t: &str| {
            let at = p.text.find(t).unwrap();
            p.spans.iter().find(|s| s.from <= at && at < s.to).unwrap().style.clone()
        };
        assert!(find("жирный").bold && !find("жирный").italic);
        assert!(find("курсив").bold && find("курсив").italic);
        assert!(find("код").code && find("нет").strike);
        assert_eq!(find("строка"), Style::default());
        // The spans cover the text without holes.
        assert!(p.spans.windows(2).all(|w| w[0].to == w[1].from));
        assert_eq!((p.spans[0].from, p.spans.last().unwrap().to), (0, p.text.len()));
        assert_eq!(d.anchors["заголовок"], 0);
    }

    #[test]
    fn lists_quotes_and_code() {
        let d = Doc::parse("1. one\n2. two\n   - [x] done\n   - [ ] not\n\n> quote\n> - item\n\n```rust\nfn a() {\n\n}\n```\n");
        assert_eq!(texts(&d), ["one", "two", "done", "not", "quote", "item", "fn a() {\n\n}"]);
        let markers: Vec<_> = d.paras.iter().map(|p| p.marker.clone()).collect();
        assert_eq!(markers[1], Some(Marker::Number(2)));
        assert_eq!(markers[2], Some(Marker::Task(true)));
        assert_eq!(markers[3], Some(Marker::Task(false)));
        assert_eq!(d.paras[2].nest, [Nest::List, Nest::List]);
        assert_eq!(d.paras[5].nest, [Nest::Quote, Nest::List]);
        assert_eq!(d.paras[6].kind, Kind::Code);
        assert!(d.paras[6].nest.is_empty());
        assert_eq!((d.joint(0), d.joint(3)), ("\n", "\n\n"));
    }

    #[test]
    fn tables() {
        let d = Doc::parse("|a|b|\n|:-:|--:|\n|1|**2**|\n|3|\n\nafter");
        assert_eq!(d.tables, [[Align::Center, Align::Right]]);
        assert_eq!(texts(&d), ["a", "b", "1", "2", "3", "", "after"]);
        assert_eq!(d.paras[3].kind, Kind::Cell { table: 0, row: 1, column: 1 });
        assert_eq!(d.paras[5].kind, Kind::Cell { table: 0, row: 2, column: 1 });
        assert_eq!((d.joint(0), d.joint(1), d.joint(5)), ("\t", "\n", "\n\n"));
    }

    #[test]
    fn links_and_pictures() {
        let d = Doc::parse("[text](a%20b.md) ![alt *x*](pic.png) see https://example.com/a_b_c (www.test.org).");
        let link = |t: &str| {
            let p = &d.paras[0];
            let s = p.spans.iter().find(|s| &p.text[s.from..s.to] == t).unwrap_or_else(|| panic!("{t}"));
            (s.style.link.clone(), s.style.image.clone())
        };
        assert_eq!(link("text").0.as_deref(), Some("a%20b.md"));
        assert_eq!(link("alt x").1.as_deref(), Some("pic.png"));
        assert_eq!(link("https://example.com/a_b_c").0.as_deref(), Some("https://example.com/a_b_c"));
        assert_eq!(link("www.test.org").0.as_deref(), Some("https://www.test.org"));
    }

    #[test]
    fn html_inside() {
        let d = Doc::parse(concat!(
            "<h1 align=\"center\">\n  <img src='logo.svg' alt=\"Logo\"> Name &amp; co\n</h1>\n\n",
            "<!-- hidden -->\n\nbefore<br/>after <b>bold</b> 1 < 2\n\n",
            "<script>alert('<b>')</script>\n\n<ul><li>first</li><li>second</li></ul>\n",
        ));
        assert_eq!(texts(&d), ["Logo Name & co", "before\nafter bold 1 < 2", "first", "second"]);
        assert_eq!(d.paras[0].kind, Kind::Heading(1));
        assert_eq!(d.paras[0].spans[0].style.image.as_deref(), Some("logo.svg"));
        assert!(d.paras[1].spans.iter().any(|s| s.style.bold));
        // Broken HTML does no harm.
        for s in ["<", "<a", "<a href=\"", "<!--", "<script>", "</", "<p><", "<b>x", "<ж>"] {
            Doc::parse(s);
            Doc::parse(&format!("text {s}\n\n{s}\n"));
        }
    }

    #[test]
    fn where_links_lead() {
        let doc = Path::new("dir").join("readme.md");
        let of = |l| Target::of(l, &doc);
        assert_eq!(of("https://a.b/c"), Some(Target::Web("https://a.b/c".into())));
        assert_eq!(of("#part-1"), Some(Target::Anchor("part-1".into())));
        assert_eq!(of("a%20b.md#x"), Some(Target::File(Path::new("dir").join("a b.md"))));
        for bad in ["file:///c:/x", "ms-settings:x", "javascript:x", r"\\host\share\a.png", "//host/a.png", "/\\host/a", "%5C%5Chost/a", ""] {
            assert_eq!(of(bad), None, "{bad}");
        }
    }
}

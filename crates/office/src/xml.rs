//! A small tree of the elements of an XML file. Names are kept without their
//! prefixes: which letters stand for a namespace is up to the program that
//! wrote the file, but in office files the names do not get mixed up.

use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::Reader;

/// Elements deeper than this are left out.
const DEEPEST: usize = 400;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub name: Box<str>,
    /// With their prefixes.
    attributes: Vec<(Box<str>, Box<str>)>,
    pub children: Vec<Node>,
    pub text: String,
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// The attributes of an element with their full names.
pub fn attributes(e: &BytesStart) -> Vec<(Box<str>, Box<str>)> {
    e.attributes()
        .with_checks(false)
        .flatten()
        .map(|a| {
            let name = String::from_utf8_lossy(a.key.as_ref()).into();
            let raw = String::from_utf8_lossy(&a.value);
            let value = quick_xml::escape::unescape(&raw).map_or_else(|_| raw.as_ref().into(), |v| v.as_ref().into());
            (name, value)
        })
        .collect()
}

/// What a reference like `&amp;` or `&#1071;` stands for.
pub fn reference(r: &BytesRef) -> String {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return c.to_string();
    }
    let name = r.decode().unwrap_or_default();
    resolve_predefined_entity(&name).unwrap_or_default().to_string()
}

/// XML files are nearly always in UTF-8, but may be in UTF-16, too.
pub fn decode(data: &[u8]) -> std::borrow::Cow<'_, str> {
    encoding_rs::UTF_8.decode(data).0
}

impl Node {
    /// Reads as much as there is: what stands before a mistake is not lost.
    pub fn parse(data: &[u8]) -> Option<Node> {
        let text = decode(data);
        let mut reader = Reader::from_str(&text);
        reader.config_mut().check_end_names = false;
        let mut open: Vec<Node> = vec![Node::default()];
        // Elements that are too deep.
        let mut below = 0usize;
        let new = |e: &BytesStart| Node {
            name: String::from_utf8_lossy(e.local_name().as_ref()).into(),
            attributes: attributes(e),
            ..Default::default()
        };
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) if open.len() < DEEPEST => open.push(new(&e)),
                Ok(Event::Start(_)) => below += 1,
                Ok(Event::Empty(e)) if below == 0 => open.last_mut()?.children.push(new(&e)),
                Ok(Event::End(_)) if below > 0 => below -= 1,
                Ok(Event::End(_)) => {
                    let done = open.pop()?;
                    match open.last_mut() {
                        Some(parent) => parent.children.push(done),
                        None => return None,
                    }
                }
                Ok(Event::Text(t)) if below == 0 => {
                    open.last_mut()?.text += &t.xml10_content().unwrap_or_default();
                }
                Ok(Event::CData(t)) if below == 0 => {
                    open.last_mut()?.text += &t.decode().unwrap_or_default();
                }
                Ok(Event::GeneralRef(r)) if below == 0 => open.last_mut()?.text += &reference(&r),
                Ok(Event::Eof) | Err(_) => break,
                Ok(_) => {}
            }
        }
        while open.len() > 1 {
            let done = open.pop()?;
            open.last_mut()?.children.push(done);
        }
        open.pop()?.children.into_iter().next()
    }

    /// An element with one attribute.
    pub fn with(name: &str, attribute: &str, value: &str) -> Node {
        Node { name: name.into(), attributes: vec![(attribute.into(), value.into())], ..Default::default() }
    }

    /// Something around one element.
    pub fn parent(name: &str, child: Node) -> Node {
        Node { name: name.into(), children: vec![child], ..Default::default() }
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.attributes.push((name.into(), value.into()));
    }

    pub fn is(&self, name: &str) -> bool {
        &*self.name == name
    }

    /// The first child with this name.
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.is(name))
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.is(name))
    }

    /// A child of a child and so on.
    pub fn at(&self, path: &[&str]) -> Option<&Node> {
        path.iter().try_fold(self, |node, name| node.child(name))
    }

    /// The nearest element with this name inside of this one.
    pub fn find(&self, name: &str) -> Option<&Node> {
        self.child(name).or_else(|| self.children.iter().find_map(|c| c.find(name)))
    }

    /// An attribute without a prefix or, if there is none, with any prefix.
    pub fn attr(&self, name: &str) -> Option<&str> {
        let plain = self.attributes.iter().find(|(n, _)| &**n == name);
        plain.or_else(|| self.attributes.iter().find(|(n, _)| local(n) == name)).map(|(_, v)| &**v)
    }

    /// An attribute that names another part of the file, as `r:id`.
    pub fn link(&self, name: &str) -> Option<&str> {
        self.attributes.iter().find(|(n, _)| n.contains(':') && local(n) == name).map(|(_, v)| &**v)
    }

    pub fn number(&self, name: &str) -> Option<f32> {
        self.attr(name)?.trim().parse().ok().filter(|v: &f32| v.is_finite())
    }

    /// The attribute `val` of a child, which is how most properties are written.
    pub fn val(&self, child: &str) -> Option<&str> {
        self.child(child)?.attr("val")
    }

    /// A property that is on if it is there, unless it says that it is off.
    pub fn flag(&self, child: &str) -> Option<bool> {
        let node = self.child(child)?;
        Some(!matches!(node.attr("val"), Some("0" | "false" | "off" | "none")))
    }

    /// All text inside.
    #[cfg(test)]
    pub fn content(&self) -> String {
        self.children.iter().fold(self.text.clone(), |s, c| s + &c.content())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trees() {
        let n = Node::parse(
            b"<?xml version='1.0'?><w:a w:x='1' id='2' r:id='rId3'><w:b w:val='0'/><w:c>1 &lt; 2 &#x416;</w:c>\
              <w:b w:val='5'/><d><e><f/></e></d></w:a>",
        )
        .unwrap();
        assert!(n.is("a"));
        assert_eq!((n.attr("x"), n.attr("id"), n.link("id")), (Some("1"), Some("2"), Some("rId3")));
        assert_eq!(n.child("c").unwrap().text, "1 < 2 Ж");
        assert_eq!(n.all("b").count(), 2);
        assert_eq!((n.val("b"), n.flag("b"), n.flag("d"), n.flag("z")), (Some("0"), Some(false), Some(true), None));
        assert!(n.at(&["d", "e", "f"]).is_some() && n.find("f").is_some());
    }

    #[test]
    fn broken_and_deep() {
        assert_eq!(Node::parse(b"no xml"), None);
        let cut = Node::parse(b"<a><b>text</b><c><d>more").unwrap();
        assert_eq!(cut.content(), "textmore");
        let deep = "<a>".repeat(100_000);
        assert!(Node::parse(deep.as_bytes()).is_some());
        let wide = format!("{}<x/>{}", "<a>".repeat(600), "</a>".repeat(600));
        assert!(Node::parse(wide.as_bytes()).is_some());
    }
}

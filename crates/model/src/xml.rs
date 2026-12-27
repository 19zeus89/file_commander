//! XML as a tree, without the prefixes of the names.

use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

#[derive(Debug, Default)]
pub struct Node {
    pub name: Box<str>,
    attrs: Vec<(Box<str>, Box<str>)>,
    pub text: String,
    pub children: Vec<Node>,
}

pub fn local(name: &[u8]) -> &[u8] {
    name.iter().position(|b| *b == b':').map_or(name, |i| &name[i + 1..])
}

fn open(tag: &BytesStart) -> Node {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into();
    let mut attrs = tag.attributes();
    let attrs = attrs.with_checks(false).flatten();
    let value = |a: &Attribute| a.normalized_value(XmlVersion::Implicit1_0).map(|v| v.into()).unwrap_or_default();
    let attrs = attrs.map(|a| (text(local(a.key.as_ref())), value(&a)));
    Node { name: text(local(tag.name().as_ref())), attrs: attrs.collect(), ..Default::default() }
}

impl Node {
    /// The main element. What was cut off is as good as closed.
    pub fn parse(data: &[u8]) -> Option<Node> {
        let mut reader = Reader::from_reader(data);
        reader.config_mut().check_end_names = false;
        let mut path = vec![Node::default()];
        while let Ok(event) = reader.read_event() {
            match event {
                Event::Start(tag) if path.len() < 200 => path.push(open(&tag)),
                Event::Empty(tag) => path.last_mut()?.children.push(open(&tag)),
                Event::End(_) if path.len() > 1 => {
                    let done = path.pop()?;
                    path.last_mut()?.children.push(done);
                }
                Event::Text(t) => path.last_mut()?.text += &String::from_utf8_lossy(&t),
                Event::Eof => break,
                _ => {}
            }
        }
        while path.len() > 1 {
            let done = path.pop()?;
            path.last_mut()?.children.push(done);
        }
        path.pop()?.children.into_iter().next()
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|a| &*a.0 == name).map(|a| &*a.1)
    }

    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| &*c.name == name)
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| &*c.name == name)
    }

    /// Goes through everything inside.
    pub fn walk<'a>(&'a self, visit: &mut impl FnMut(&'a Node)) {
        visit(self);
        self.children.iter().for_each(|c| c.walk(visit));
    }

    pub fn attrs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.attrs.iter().map(|a| (&*a.0, &*a.1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trees() {
        let n = Node::parse(b"<?xml version='1.0'?><!-- a --><x:a id='1&lt;2'><b>1 2</b><b/><c><d>").unwrap();
        assert_eq!((&*n.name, n.attr("id"), n.all("b").count()), ("a", Some("1<2"), 2));
        assert_eq!((n.child("b").unwrap().text.as_str(), n.child("c").unwrap().children.len()), ("1 2", 1));
        assert!(Node::parse(b"no tags").is_none());
    }
}

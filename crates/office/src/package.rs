//! An office file is a ZIP archive of parts that refer to each other.

use crate::media::{self, Media, Source};
use crate::metafile;
use crate::xml::Node;
use crate::Trouble;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use zip::ZipArchive;

/// A part that becomes larger than this is not read: a small file could fill
/// the whole memory otherwise.
const XML_LIMIT: u64 = 128 << 20;
pub const PART_LIMIT: u64 = 512 << 20;
const METAFILE_LIMIT: u64 = 64 << 20;

/// Where a reference of a part leads.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    /// The name of the part or, if it is `external`, an address.
    pub target: String,
    /// The last word of its type, as `image` or `hyperlink`.
    pub kind: String,
    pub external: bool,
}

pub type Links = HashMap<String, Link>;

pub type Archive = Mutex<ZipArchive<BufReader<File>>>;

/// Reads a file of an archive if it is not too large.
pub fn read(archive: &Archive, number: usize, limit: u64) -> Option<Vec<u8>> {
    let mut archive = archive.lock().unwrap_or_else(PoisonError::into_inner);
    let file = archive.by_index(number).ok()?;
    let mut data = Vec::with_capacity(file.size().min(limit).min(1 << 24) as usize);
    // What can be read of a damaged part is better than nothing.
    let read = file.take(limit).read_to_end(&mut data);
    (read.is_ok() || !data.is_empty()).then_some(data)
}

/// The pictures of a document in the order they were found in.
#[derive(Default)]
struct Album {
    sources: Vec<Source>,
    known: HashMap<String, Option<usize>>,
}

pub struct Package {
    archive: Arc<Archive>,
    media: Arc<Media>,
    album: RefCell<Album>,
    /// Names in small letters without the first `/` and their numbers.
    names: HashMap<String, usize>,
}

fn normal(name: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

impl Package {
    pub fn open(path: &Path) -> Result<Package, Trouble> {
        let mut file = File::open(path).map_err(|_| Trouble::Unreadable)?;
        let mut head = [0; 8];
        let _ = file.read(&mut head);
        if head == crate::OLE {
            // A document with a password is hidden in a file of the old kind.
            return Err(Trouble::Password);
        }
        let archive = ZipArchive::new(BufReader::new(file)).map_err(|_| Trouble::Damaged)?;
        let names = (0..archive.len())
            .filter_map(|i| Some((normal(&archive.name_for_index(i)?.ok()?).to_lowercase(), i)))
            .collect();
        let archive = Arc::new(Mutex::new(archive));
        Ok(Package { media: Media::new(archive.clone()), archive, album: Default::default(), names })
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.contains_key(&normal(name).to_lowercase())
    }

    fn part(&self, name: &str, limit: u64) -> Option<Vec<u8>> {
        let number = *self.names.get(&normal(name).to_lowercase())?;
        let size = self.archive.lock().unwrap_or_else(PoisonError::into_inner).by_index(number).ok()?.size();
        // Half of an XML file is of no use.
        if size > limit { None } else { read(&self.archive, number, limit) }
    }

    /// Reads a part of any size piece by piece; tells whether there is one.
    pub fn stream(&self, name: &str, read: &mut dyn FnMut(&mut dyn BufRead)) -> bool {
        let Some(number) = self.names.get(&normal(name).to_lowercase()) else { return false };
        let mut archive = self.archive.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(file) = archive.by_index(*number) else { return false };
        read(&mut BufReader::with_capacity(1 << 16, file));
        true
    }

    /// The number of a picture, if it is one that can be shown. It is not read
    /// before it is seen.
    pub fn picture(&self, name: &str) -> Option<usize> {
        let name = normal(name).to_lowercase();
        if let Some(known) = self.album.borrow().known.get(&name) {
            return *known;
        }
        let source = self.names.get(&name).and_then(|n| {
            let head = read(&self.archive, *n, 1 << 16)?;
            media::look(&head).or_else(|| media::look(&read(&self.archive, *n, PART_LIMIT)?)).map(|size| self.media.source(*n, size))
        });
        let mut album = self.album.borrow_mut();
        let number = source.map(|s| {
            album.sources.push(s);
            album.sources.len() - 1
        });
        album.known.insert(name, number);
        number
    }

    /// The same picture with other colours.
    pub fn changed(&self, picture: usize, change: &str, clear: bool) -> usize {
        if change.is_empty() {
            return picture;
        }
        let mut album = self.album.borrow_mut();
        let source = album.sources[picture].clone();
        let key = format!("{} {change}", source.key);
        if let Some(Some(known)) = album.known.get(&key) {
            return *known;
        }
        album.sources.push(Source { key: key.clone(), alpha: source.alpha || clear, ..source });
        let number = album.sources.len() - 1;
        album.known.insert(key, Some(number));
        number
    }

    /// Adds a picture that is a part of another file.
    pub fn keep(&self, data: Vec<u8>) -> Option<usize> {
        let source = self.media.keep(data)?;
        let mut album = self.album.borrow_mut();
        album.sources.push(source);
        Some(album.sources.len() - 1)
    }

    /// A picture that consists of drawing commands.
    pub fn metafile(&self, name: &str) -> Option<Vec<u8>> {
        let mut data = self.part(name, METAFILE_LIMIT)?;
        if data.starts_with(&[0x1f, 0x8b]) {
            let mut plain = Vec::new();
            let _ = flate2::read::GzDecoder::new(&data[..]).take(METAFILE_LIMIT).read_to_end(&mut plain);
            data = plain;
        }
        metafile::is_metafile(&data).then_some(data)
    }

    /// The size of a picture in pixels.
    pub fn size(&self, picture: usize) -> (u32, u32) {
        self.album.borrow().sources.get(picture).map_or((0, 0), |s| (s.width, s.height))
    }

    /// The pictures that were found and what they are read with later.
    pub fn pictures(self) -> (Vec<Source>, Arc<Media>) {
        (self.album.into_inner().sources, self.media)
    }

    pub fn xml(&self, name: &str) -> Option<Node> {
        Node::parse(&self.part(name, XML_LIMIT)?)
    }

    /// The references of a part, or of the whole file if the name is empty.
    pub fn links(&self, part: &str) -> Links {
        let (folder, file) = part.rsplit_once('/').unwrap_or(("", part));
        let Some(list) = self.xml(&format!("{folder}/_rels/{file}.rels")) else { return Links::new() };
        list.all("Relationship")
            .filter_map(|r| {
                let target = r.attr("Target")?;
                let external = r.attr("TargetMode") == Some("External");
                let target = match target {
                    t if external => t.to_string(),
                    t if t.starts_with('/') => normal(t),
                    t => normal(&format!("{folder}/{t}")),
                };
                let kind = r.attr("Type")?.rsplit('/').next()?.to_string();
                Some((r.attr("Id")?.to_string(), Link { target, kind, external }))
            })
            .collect()
    }

    /// The part everything begins with.
    pub fn main(&self) -> Option<String> {
        self.links("").into_values().find(|l| l.kind == "officeDocument" && !l.external).map(|l| l.target)
    }
}

/// The part of a certain kind that a document refers to.
pub fn of_kind<'a>(links: &'a Links, kind: &str) -> Option<&'a str> {
    links.values().find(|l| l.kind == kind && !l.external).map(|l| l.target.as_str())
}

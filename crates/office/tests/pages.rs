//! Whole documents, from the file to the text of its pages.

use commander_office::{load, pages, Kind, Picture, Trouble};
use commander_pdf::{set_loader, Document, Job, Made, Outside};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Once;
use std::time::{Duration, Instant};

fn zip(dir: &tempfile::TempDir, name: &str, parts: &[(&str, &[u8])]) -> PathBuf {
    let path = dir.path().join(name);
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    for (name, data) in parts {
        zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
    path
}

/// A document of Word with these paragraphs and one picture `rId9`.
fn word(dir: &tempfile::TempDir, body: &str) -> PathBuf {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0])).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let main = format!(
        "<w:document><w:body>{body}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/>\
         <w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body></w:document>"
    );
    let rels = r#"<Relationships><Relationship Id="rId1" Type="x/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let links = r#"<Relationships><Relationship Id="rId9" Type="x/image" Target="media/a.png"/></Relationships>"#;
    zip(
        dir,
        "a.docx",
        &[
            ("_rels/.rels", rels.as_bytes()),
            ("word/document.xml", main.as_bytes()),
            ("word/_rels/document.xml.rels", links.as_bytes()),
            ("word/media/a.png", &png.into_inner()),
        ],
    )
}

fn open(path: PathBuf, kind: Kind) -> Document {
    static LOADER: Once = Once::new();
    LOADER.call_once(|| {
        set_loader(|key| {
            Some(match load(key)? {
                Picture::Jpeg(data) => Outside::Jpeg(data),
                Picture::Pixels { data, alpha, width, height } => Outside::Pixels { data, alpha, width, height },
            })
        });
    });
    let paper = pages(&path, kind, &|| false).unwrap();
    let doc = Document::make(move |_| Ok(Made { data: paper.pdf, keep: paper.media }));
    let start = Instant::now();
    while !doc.text().is_complete() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(1));
    }
    doc
}

fn text(doc: &Document, page: usize) -> String {
    doc.text().page(page).unwrap().1.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
}

/// The colour in the middle of a rectangle of a page, in points.
fn pixel(doc: &Document, page: usize, x: u32, y: u32) -> [u8; 3] {
    let (w, h) = doc.sizes().unwrap().unwrap()[page];
    doc.want(vec![Job { page, scale: 1.0, x: 0, y: 0, width: w as u32, height: h as u32 }]);
    let start = Instant::now();
    loop {
        if let Some(p) = doc.take().pop() {
            let at = (y * p.job.width + x) as usize * 4;
            return p.pixels.unwrap()[at..at + 3].try_into().unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn paragraph(text: &str) -> String {
    format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>")
}

#[test]
fn a_text_document() {
    let dir = tempfile::tempdir().unwrap();
    let picture = r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="1270000" cy="1270000"/><a:graphic><a:graphicData>
        <pic:pic><pic:blipFill><a:blip r:embed="rId9"/></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="1270000"/></a:xfrm>
        <a:prstGeom prst="rect"/></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#;
    let table = format!("<w:tbl><w:tr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr></w:tbl>", paragraph("left"), paragraph("right"));
    let body = format!("{picture}{}<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>{table}{}", paragraph("Первая страница"), paragraph("The end"));
    let doc = open(word(&dir, &body), Kind::Word);
    let sizes = doc.sizes().unwrap().unwrap().to_vec();
    assert_eq!(sizes.len(), 2);
    assert!((sizes[0].0 - 595.3).abs() < 0.1 && (sizes[0].1 - 841.9).abs() < 0.1);
    assert_eq!(text(&doc, 0), "Первая страница");
    assert!(["left", "right", "The end"].iter().all(|t| text(&doc, 1).contains(t)));
    // The picture is 100 points wide and stands at the margins.
    assert_eq!((pixel(&doc, 0, 100, 100), pixel(&doc, 0, 300, 100)), ([255, 0, 0], [255, 255, 255]));
}

#[test]
fn pages_are_filled() {
    let dir = tempfile::tempdir().unwrap();
    let body: String = (0..300).map(|i| paragraph(&format!("line {i}"))).collect();
    let doc = open(word(&dir, &body), Kind::Word);
    let count = doc.sizes().unwrap().unwrap().len();
    assert!((4..12).contains(&count), "{count}");
    let lines: Vec<String> = (0..count).flat_map(|p| text(&doc, p).lines().map(str::to_string).collect::<Vec<_>>()).collect();
    assert_eq!(lines, (0..300).map(|i| format!("line {i}")).collect::<Vec<_>>());
}

#[test]
fn unknown_objects_are_marked() {
    let dir = tempfile::tempdir().unwrap();
    let object = r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="2540000" cy="1270000"/><a:graphic><a:graphicData><x:something/>
        </a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#;
    let doc = open(word(&dir, object), Kind::Word);
    assert_eq!(text(&doc, 0), "Unrecognized object");
}

#[test]
fn slides() {
    let dir = tempfile::tempdir().unwrap();
    let rels = |id: &str, kind: &str, target: &str| format!("<Relationship Id=\"{id}\" Type=\"x/{kind}\" Target=\"{target}\"/>");
    let slide = |text: &str| {
        format!(
            "<p:sld><p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val=\"00FF00\"/></a:solidFill></p:bgPr></p:bg><p:spTree><p:sp><p:spPr>\
             <a:xfrm><a:off x=\"1270000\" y=\"1270000\"/><a:ext cx=\"5080000\" cy=\"1270000\"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/>\
             <a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"
        )
    };
    let main = r#"<p:presentation><p:sldIdLst><p:sldId id="1" r:id="rId1"/><p:sldId id="2" r:id="rId2"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#;
    let links = format!("<Relationships>{}{}</Relationships>", rels("rId1", "slide", "slides/slide1.xml"), rels("rId2", "slide", "slides/slide2.xml"));
    let top = format!("<Relationships>{}</Relationships>", rels("rId1", "officeDocument", "ppt/presentation.xml"));
    let path = zip(
        &dir,
        "a.pptx",
        &[
            ("_rels/.rels", top.as_bytes()),
            ("ppt/presentation.xml", main.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", links.as_bytes()),
            ("ppt/slides/slide1.xml", slide("One").as_bytes()),
            ("ppt/slides/slide2.xml", slide("Два").as_bytes()),
        ],
    );
    let doc = open(path, Kind::Slides);
    assert_eq!(doc.sizes().unwrap().unwrap(), [(720.0, 540.0), (720.0, 540.0)]);
    assert_eq!((text(&doc, 0).as_str(), text(&doc, 1).as_str()), ("One", "Два"));
    assert_eq!(pixel(&doc, 1, 5, 5), [0, 255, 0]);
}

/// A text without a place in the file is shown where there is room for it.
#[test]
fn texts_without_a_place() {
    let dir = tempfile::tempdir().unwrap();
    let rels = |id: &str, kind: &str, target: &str| format!("<Relationship Id=\"{id}\" Type=\"x/{kind}\" Target=\"{target}\"/>");
    let shape = |props: &str, text: &str| {
        format!("<p:sp>{props}<p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz=\"2000\"/><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>")
    };
    let title = "<p:nvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr><p:spPr/>";
    let there = "<p:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"9144000\" cy=\"1270000\"/></a:xfrm></p:spPr>";
    let slide = |shapes: &str| format!("<p:sld><p:cSld><p:spTree>{shapes}</p:spTree></p:cSld></p:sld>");
    let first = slide(&(shape(there, "Placed") + &shape(title, "Title") + &shape("<p:spPr/>", "Free")));
    let second = slide(&shape(there, "Fine"));
    let main = r#"<p:presentation><p:sldIdLst><p:sldId id="1" r:id="rId1"/><p:sldId id="2" r:id="rId2"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#;
    let links = format!("<Relationships>{}{}</Relationships>", rels("rId1", "slide", "slides/slide1.xml"), rels("rId2", "slide", "slides/slide2.xml"));
    let top = format!("<Relationships>{}</Relationships>", rels("rId1", "officeDocument", "ppt/presentation.xml"));
    let path = zip(
        &dir,
        "a.pptx",
        &[
            ("_rels/.rels", top.as_bytes()),
            ("ppt/presentation.xml", main.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", links.as_bytes()),
            ("ppt/slides/slide1.xml", first.as_bytes()),
            ("ppt/slides/slide2.xml", second.as_bytes()),
        ],
    );
    assert_eq!(pages(&path, Kind::Slides, &|| false).unwrap().guessed, [1]);
    let doc = open(path, Kind::Slides);
    let words = text(&doc, 0);
    let lines: Vec<&str> = words.split_whitespace().collect();
    assert_eq!((lines, text(&doc, 1).as_str()), (vec!["Placed", "Title", "Free"], "Fine"));
}

/// Gradients, transparent colours of pictures and shadows are as in PowerPoint.
#[test]
fn colours_of_slides() {
    let dir = tempfile::tempdir().unwrap();
    let rels = |id: &str, kind: &str, target: &str| format!("<Relationship Id=\"{id}\" Type=\"x/{kind}\" Target=\"{target}\"/>");
    let place = |x: u32, y: u32, w: u32, h: u32| {
        let [x, y, w, h] = [x, y, w, h].map(|v| v * 12_700);
        format!("<a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{w}\" cy=\"{h}\"/></a:xfrm><a:prstGeom prst=\"rect\"/>")
    };
    let flow = |way: &str| {
        format!("<a:gradFill><a:gsLst><a:gs pos=\"0\"><a:srgbClr val=\"000000\"/></a:gs><a:gs pos=\"100000\"><a:srgbClr val=\"FFFFFF\"/></a:gs></a:gsLst>{way}</a:gradFill>")
    };
    let path = |kind: &str| flow(&format!("<a:path path=\"{kind}\"><a:fillToRect l=\"100000\" b=\"100000\"/></a:path>"));
    let shape = |x: u32, fill: &str| format!("<p:sp><p:spPr>{}{fill}</p:spPr></p:sp>", place(x, 0, 200, 100));
    let clear = "<a:clrChange><a:clrFrom><a:srgbClr val=\"FF0000\"/></a:clrFrom><a:clrTo><a:srgbClr val=\"FF0000\"><a:alpha val=\"0\"/></a:srgbClr></a:clrTo></a:clrChange>";
    let picture = |x: u32, change: &str| {
        format!("<p:pic><p:blipFill><a:blip r:embed=\"rId9\">{change}</a:blip><a:stretch/></p:blipFill><p:spPr>{}</p:spPr></p:pic>", place(x, 200, 50, 50))
    };
    let shadow = "<a:effectLst><a:outerShdw dist=\"127000\" dir=\"2700000\"><a:srgbClr val=\"00FF00\"/></a:outerShdw></a:effectLst>";
    let words = format!(
        "<p:sp><p:spPr>{}</p:spPr><p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz=\"2000\">{shadow}</a:rPr><a:t>Once</a:t></a:r></a:p></p:txBody></p:sp>",
        place(0, 300, 400, 50)
    );
    let slide = format!(
        "<p:sld><p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val=\"0000FF\"/></a:solidFill></p:bgPr></p:bg><p:spTree>{}{}{}{}{}{words}</p:spTree></p:cSld></p:sld>",
        shape(0, &path("rect")),
        shape(200, &path("circle")),
        shape(400, &flow("<a:lin ang=\"2700000\" scaled=\"1\"/>")),
        picture(0, ""),
        picture(100, clear)
    );
    let main = r#"<p:presentation><p:sldIdLst><p:sldId id="1" r:id="rId1"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#;
    let links = format!("<Relationships>{}</Relationships>", rels("rId1", "slide", "slides/slide1.xml"));
    let own = format!("<Relationships>{}</Relationships>", rels("rId9", "image", "../media/a.png"));
    let top = format!("<Relationships>{}</Relationships>", rels("rId1", "officeDocument", "ppt/presentation.xml"));
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0])).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let path = zip(
        &dir,
        "a.pptx",
        &[
            ("_rels/.rels", top.as_bytes()),
            ("ppt/presentation.xml", main.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", links.as_bytes()),
            ("ppt/slides/slide1.xml", slide.as_bytes()),
            ("ppt/slides/_rels/slide1.xml.rels", own.as_bytes()),
            ("ppt/media/a.png", &png.into_inner()),
        ],
    );
    let doc = open(path, Kind::Slides);
    assert_eq!(text(&doc, 0), "Once");
    // The numbers were measured in PowerPoint; 186 is the middle of black and white.
    for (x, y, value) in [
        (1, 1, 255), (100, 1, 186), (198, 1, 0), (198, 50, 186), (100, 50, 186), (100, 98, 255), (198, 98, 255),
        (201, 1, 255), (300, 1, 186), (397, 2, 15), (398, 50, 186), (201, 98, 255),
        (401, 1, 0), (598, 1, 186), (500, 50, 186), (401, 98, 186), (598, 98, 255),
    ] {
        let [r, g, b] = pixel(&doc, 0, x, y);
        assert!(r == g && g == b && r.abs_diff(value) <= 12, "{x} {y}: {r} {g} {b} instead of {value}");
    }
    assert_eq!((pixel(&doc, 0, 25, 225), pixel(&doc, 0, 125, 225)), ([255, 0, 0], [0, 0, 255]));
}

#[test]
fn a_presentation_without_slides() {
    let dir = tempfile::tempdir().unwrap();
    let main = br#"<p:presentation><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#;
    let doc = open(zip(&dir, "a.pptx", &[("ppt/presentation.xml", main)]), Kind::Slides);
    assert_eq!(doc.sizes().unwrap().unwrap(), [(720.0, 540.0)]);
    assert_eq!(text(&doc, 0), "The presentation has no slides");
}

#[test]
fn files_that_are_no_documents() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, data: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, data).unwrap();
        pages(&path, Kind::Word, &|| false).err()
    };
    assert_eq!(write("text.docx", b"only text"), Some(Trouble::Damaged));
    assert_eq!(write("secret.docx", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1 more"), Some(Trouble::Password));
    assert_eq!(pages(&dir.path().join("none.docx"), Kind::Word, &|| false).err(), Some(Trouble::Unreadable));
    let empty = zip(&dir, "empty.docx", &[("a.txt", b"a")]);
    assert_eq!(pages(&empty, Kind::Slides, &|| false).err(), Some(Trouble::Damaged));
}

#[test]
fn endless_documents_are_cut_with_a_note() {
    let dir = tempfile::tempdir().unwrap();
    let body = "<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>".repeat(5100);
    let doc = open(word(&dir, &body), Kind::Word);
    assert_eq!(doc.sizes().unwrap().unwrap().len(), 5001);
    assert_eq!(text(&doc, 5000), "Only the first 5000 pages of the document are shown");
}

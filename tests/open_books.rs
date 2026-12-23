//! End-to-end tests: generate a small EPUB and a small MOBI in a temp dir,
//! open them through the same code path the app uses, and check the model.

use std::io::{Cursor, Write};
use std::path::Path;

const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x62, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn write_epub(path: &Path) {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("mimetype", options).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();

    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("META-INF/container.xml", options).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/content.opf", options).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>Fixture EPUB</dc:title>
    <dc:creator opf:role="aut">Fixture Author</dc:creator>
    <dc:identifier id="uid">fixture-epub-1</dc:identifier>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="pic" href="images/pic.png" media-type="image/png"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/toc.ncx", options).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <head><meta name="dtb:uid" content="fixture-epub-1"/></head>
  <docTitle><text>Fixture EPUB</text></docTitle>
  <navMap>
    <navPoint id="n1" playOrder="1">
      <navLabel><text>Chapter One</text></navLabel>
      <content src="text/ch1.xhtml"/>
    </navPoint>
    <navPoint id="n2" playOrder="2">
      <navLabel><text>Chapter Two</text></navLabel>
      <content src="text/ch2.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/text/ch1.xhtml", options).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>One</title></head>
<body>
  <h1>Chapter One</h1>
  <p>Opening paragraph with <b>bold</b> and a <a href="ch2.xhtml">link onward</a>.</p>
  <p><img src="../images/pic.png" alt="A pixel"/></p>
</body>
</html>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/text/ch2.xhtml", options).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Two</title></head>
<body>
  <h2>Chapter Two</h2>
  <ul><li>first</li><li>second</li></ul>
</body>
</html>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/images/pic.png", options).unwrap();
    zip.write_all(TINY_PNG).unwrap();

    let cursor = zip.finish().unwrap();
    std::fs::write(path, cursor.into_inner()).unwrap();
}

fn be16(v: u16) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}

fn be32(v: u32) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}

fn write_mobi(path: &Path) {
    let title = "Fixture MOBI Book";
    let html = format!(
        "{title}<html><body><h1>Part One</h1><p>MOBI text one.</p><mbp:pagebreak/><h1>Part Two</h1><p>MOBI text two.</p></body></html>"
    );
    let html_bytes = html.as_bytes();

    let mut record0 = Vec::new();
    // PalmDOC header
    record0.extend(be16(1)); // no compression
    record0.extend(be16(0));
    record0.extend(be32(html_bytes.len() as u32 + title.len() as u32));
    record0.extend(be16(1)); // record count
    record0.extend(be16(4096));
    record0.extend(be16(0)); // encryption
    record0.extend(be16(0));
    // MOBI header
    record0.extend(b"MOBI");
    record0.extend(be32(232));
    let mut body = vec![0u8; 224];
    let put = |body: &mut Vec<u8>, off: usize, v: u32| {
        body[off..off + 4].copy_from_slice(&v.to_be_bytes());
    };
    put(&mut body, 0, 2); // book
    put(&mut body, 4, 65001); // utf-8
    put(&mut body, 8, 1234); // id
    put(&mut body, 12, 6); // version
    for off in [16, 20, 24, 28] {
        put(&mut body, off, 0xFFFF_FFFF);
    }
    for off in [32, 36, 40, 44, 48, 52] {
        put(&mut body, off, 0xFFFF_FFFF);
    }
    put(&mut body, 56, 1); // first non-book index
    put(&mut body, 60, 248); // name offset (start of the title text)
    put(&mut body, 64, title.len() as u32);
    put(&mut body, 84, 0xFFFF_FFFF); // first image index
    put(&mut body, 88, 0xFFFF_FFFF); // first huff record
    put(&mut body, 104, 0); // exth flags
    put(&mut body, 144, 0xFFFF_FFFF); // drm offset
    put(&mut body, 148, 0xFFFF_FFFF); // drm count
    put(&mut body, 152, 0xFFFF_FFFF); // drm size
    put(&mut body, 156, 0xFFFF_FFFF); // drm flags
    body[168..170].copy_from_slice(&0u16.to_be_bytes()); // first content record
    body[170..172].copy_from_slice(&0u16.to_be_bytes()); // last content record
    put(&mut body, 176, 0xFFFF_FFFF); // fcis
    put(&mut body, 184, 0xFFFF_FFFF); // flis
    put(&mut body, 208, 0xFFFF_FFFF); // data section count
    put(&mut body, 220, 0xFFFF_FFFF); // first index record
    record0.extend(body);
    record0.extend_from_slice(html_bytes);

    let record0_offset: u32 = 76 + 2 + 8 + 2;
    let mut file = Vec::new();
    let mut name = [0u8; 32];
    name[..12].copy_from_slice(b"Fixture MOBI");
    file.extend(name);
    file.extend(be16(0)); // attributes
    file.extend(be16(0)); // version
    file.extend(be32(0));
    file.extend(be32(0));
    file.extend(be32(0));
    file.extend(be32(0));
    file.extend(be32(0)); // app info
    file.extend(be32(0)); // sort info
    file.extend(b"BOOK");
    file.extend(b"MOBI");
    file.extend(be32(1)); // seed
    file.extend(be32(0)); // next record list
    file.extend(be16(1)); // num records
    file.extend(be32(record0_offset));
    file.push(0);
    file.extend(&[0u8, 0, 0]); // attributes + unique id
    file.extend(be16(0)); // padding
    assert_eq!(file.len() as u32, record0_offset);
    file.extend(record0);

    std::fs::write(path, file).unwrap();
}

#[test]
fn opens_generated_epub() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.epub");
    write_epub(&path);

    let book = epub_reader::book::open(&path).expect("book opens");
    assert_eq!(book.title, "Fixture EPUB");
    assert_eq!(book.author.as_deref(), Some("Fixture Author"));
    assert_eq!(book.chapters.len(), 2);
    assert!(book.chapters[0].html.contains("Chapter One"));
    assert_eq!(book.toc.len(), 2);
    assert_eq!(book.toc[0].label, "Chapter One");
    assert_eq!(book.toc[0].chapter, 0);
    assert_eq!(book.toc[1].chapter, 1);
    assert_eq!(
        book.assets.get("OEBPS/images/pic.png").as_deref(),
        Some(TINY_PNG)
    );
    assert_eq!(book.chapter_paths[0], "OEBPS/text/ch1.xhtml");
}

#[test]
fn opens_generated_kepub_extension() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.kepub.epub");
    write_epub(&path);
    let book = epub_reader::book::open(&path).expect("book opens");
    assert_eq!(book.title, "Fixture EPUB");
}

#[test]
fn opens_generated_mobi() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.mobi");
    write_mobi(&path);

    let book = epub_reader::book::open(&path).expect("book opens");
    assert_eq!(book.title, "Fixture MOBI Book");
    assert_eq!(book.chapters.len(), 2);
    assert!(book.chapters[0].html.contains("MOBI text one"));
    assert!(book.chapters[1].html.contains("MOBI text two"));
    assert_eq!(book.toc.len(), 2);
    assert_eq!(book.toc[0].label, "Part One");
}

#[test]
fn rejects_garbage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("junk.epub");
    std::fs::write(&path, b"this is not a book at all").unwrap();
    assert!(epub_reader::book::open(&path).is_err());
}

/// Write an EPUB with its package file in `OEBPS/`. `manifest` and `spine` are
/// the inner XML of those elements; `files` are paths relative to `OEBPS/`.
fn write_custom_epub(
    path: &Path,
    version: &str,
    title: &str,
    manifest: &str,
    spine: &str,
    files: &[(&str, &[u8])],
) {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("mimetype", options).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    zip.start_file("META-INF/container.xml", options).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .unwrap();
    zip.start_file("OEBPS/content.opf", options).unwrap();
    let opf = format!(
        r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="{version}" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{title}</dc:title>
    <dc:identifier id="uid">fixture</dc:identifier>
  </metadata>
  <manifest>{manifest}</manifest>
  <spine toc="ncx">{spine}</spine>
</package>"#
    );
    zip.write_all(opf.as_bytes()).unwrap();
    for (name, bytes) in files {
        zip.start_file(format!("OEBPS/{name}"), options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    let cursor = zip.finish().unwrap();
    std::fs::write(path, cursor.into_inner()).unwrap();
}

/// Manifest and spine entries for XHTML chapters with ids `c0`, `c1` and so on.
fn chapter_items(hrefs: &[&str]) -> (String, String) {
    let mut manifest = String::new();
    let mut spine = String::new();
    for (i, href) in hrefs.iter().enumerate() {
        manifest.push_str(&format!(
            r#"<item id="c{i}" href="{href}" media-type="application/xhtml+xml"/>"#
        ));
        spine.push_str(&format!(r#"<itemref idref="c{i}"/>"#));
    }
    (manifest, spine)
}

fn nav_point(order: usize, label: &str, src: &str, children: &str) -> String {
    format!(
        r#"<navPoint id="n{order}" playOrder="{order}"><navLabel><text>{label}</text></navLabel><content src="{src}"/>{children}</navPoint>"#
    )
}

/// Open an EPUB 2 whose contents come from an NCX holding `nav_points`.
fn open_with_ncx(
    hrefs: &[&str],
    files: &[(&str, &[u8])],
    nav_points: &str,
) -> epub_reader::book::Book {
    let (mut manifest, spine) = chapter_items(hrefs);
    manifest.push_str(r#"<item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>"#);
    let ncx = format!(
        r#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1"><navMap>{nav_points}</navMap></ncx>"#
    );
    let mut files = files.to_vec();
    files.push(("toc.ncx", ncx.as_bytes()));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_custom_epub(&path, "2.0", "T", &manifest, &spine, &files);
    epub_reader::book::open(&path).expect("book opens")
}

/// Open an EPUB 3 whose only contents are the navigation document `nav`.
fn open_with_nav(hrefs: &[&str], nav: &str) -> epub_reader::book::Book {
    let (mut manifest, spine) = chapter_items(hrefs);
    manifest.push_str(
        r#"<item id="nav" href="nav/nav.xhtml" properties="nav" media-type="application/xhtml+xml"/>"#,
    );
    let mut files: Vec<(&str, &[u8])> = hrefs.iter().map(|h| (*h, PAGE)).collect();
    files.push(("nav/nav.xhtml", nav.as_bytes()));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_custom_epub(&path, "3.0", "T", &manifest, &spine, &files);
    epub_reader::book::open(&path).expect("book opens")
}

const PAGE: &[u8] = b"<html><body><p>Text</p></body></html>";

/// The fragments of the contents entries, in reading order.
fn fragments(nodes: &[epub_reader::book::TocNode]) -> Vec<Option<&str>> {
    let mut out = Vec::new();
    for node in nodes {
        out.push(node.fragment.as_deref());
        out.extend(fragments(&node.children));
    }
    out
}

/// Contents as `(depth, label, chapter)` rows, in reading order.
fn rows(nodes: &[epub_reader::book::TocNode]) -> Vec<(usize, &str, usize)> {
    let mut out = Vec::new();
    for node in nodes {
        out.push((0, node.label.as_str(), node.chapter));
        out.extend(
            rows(&node.children)
                .into_iter()
                .map(|(depth, label, chapter)| (depth + 1, label, chapter)),
        );
    }
    out
}

#[test]
fn contents_resolve_for_chapters_beside_the_package_file() {
    let book = open_with_ncx(
        &["ch1.xhtml", "ch2.xhtml"],
        &[("ch1.xhtml", PAGE), ("ch2.xhtml", PAGE)],
        &(nav_point(1, "One", "ch1.xhtml", "") + &nav_point(2, "Two", "ch2.xhtml#top", "")),
    );
    assert_eq!(rows(&book.toc), [(0, "One", 0), (0, "Two", 1)]);
}

#[test]
fn contents_tell_apart_files_with_the_same_name() {
    let book = open_with_ncx(
        &["p1/ch1.xhtml", "p2/ch1.xhtml"],
        &[("p1/ch1.xhtml", PAGE), ("p2/ch1.xhtml", PAGE)],
        &(nav_point(1, "Part 1", "p1/ch1.xhtml", "") + &nav_point(2, "Part 2", "p2/ch1.xhtml", "")),
    );
    assert_eq!(rows(&book.toc), [(0, "Part 1", 0), (0, "Part 2", 1)]);
}

#[test]
fn contents_match_percent_encoded_paths() {
    let book = open_with_ncx(
        &["a/x%20y.xhtml", "b/x%20y.xhtml"],
        &[("a/x y.xhtml", PAGE), ("b/x y.xhtml", PAGE)],
        &nav_point(1, "B", "b/x%20y.xhtml", ""),
    );
    assert_eq!(rows(&book.toc), [(0, "B", 1)]);
}

#[test]
fn unresolved_contents_parent_keeps_its_children() {
    let children = nav_point(2, "Child", "ch2.xhtml", "");
    let book = open_with_ncx(
        &["ch1.xhtml", "ch2.xhtml"],
        &[("ch1.xhtml", PAGE), ("ch2.xhtml", PAGE)],
        &(nav_point(1, "Part", "gone.xhtml", &children)
            + &nav_point(3, "Nothing", "also-gone.xhtml", "")),
    );
    assert_eq!(rows(&book.toc), [(0, "Part", 1), (1, "Child", 1)]);
}

#[test]
fn contents_come_from_the_nav_document_without_an_ncx() {
    let nav = r##"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><title/></head>
<body>
  <nav epub:type="landmarks"><ol><li><a href="../ch1.xhtml">Landmark</a></li></ol></nav>
  <nav epub:type="toc"><h1>Contents</h1><ol>
    <li><a href="../ch1.xhtml">  Chapter
      <em>One</em> </a></li>
    <li><span>Part</span><ol>
      <li><a href="../text%20two/ch1.xhtml#s">Two</a></li>
      <li><a href="gone.xhtml">Gone</a></li>
    </ol></li>
  </ol></nav>
</body>
</html>"##;
    let book = open_with_nav(&["ch1.xhtml", "text%20two/ch1.xhtml"], nav);
    assert_eq!(
        rows(&book.toc),
        [(0, "Chapter One", 0), (0, "Part", 1), (1, "Two", 1)]
    );
}

#[test]
fn contents_keep_the_place_inside_a_chapter() {
    let long = "x".repeat(10_000);
    let children = nav_point(3, "Inside", "ch2.xhtml#s%C4%81", "");
    let points = nav_point(1, "One", "ch1.xhtml", "")
        + &nav_point(2, "Part", "gone.xhtml#lost", &children)
        + &nav_point(4, "Empty", "ch2.xhtml#", "")
        + &nav_point(5, "Long", &format!("ch2.xhtml#{long}"), "");
    let book = open_with_ncx(
        &["ch1.xhtml", "ch2.xhtml"],
        &[("ch1.xhtml", PAGE), ("ch2.xhtml", PAGE)],
        &points,
    );
    // An entry that leads nowhere takes the place of the one inside it.
    let expected = [None, Some("sā"), Some("sā"), None, None];
    assert_eq!(fragments(&book.toc), expected);

    let nav = r##"<html><body><nav epub:type="toc"><ol>
        <li><a href="../ch1.xhtml">One</a></li>
        <li><span>Part</span><ol><li><a href="../ch1.xhtml#s%20t">Inside</a></li></ol></li>
    </ol></nav></body></html>"##;
    let book = open_with_nav(&["ch1.xhtml"], nav);
    assert_eq!(fragments(&book.toc), [None, Some("s t"), Some("s t")]);
}

#[test]
fn nav_contents_are_limited_in_depth_and_size() {
    let deep = "<li><a href=\"../ch1.xhtml\">deep</a><ol>".repeat(900);
    let nav = format!(r#"<html><body><nav epub:type="toc"><ol>{deep}</ol></nav></body></html>"#);
    let book = open_with_nav(&["ch1.xhtml"], &nav);
    assert_eq!(rows(&book.toc).len(), 32);

    for tag in ["<div>", "<div/>"] {
        let nav = format!("<html><body>{}", tag.repeat(100_000));
        assert!(open_with_nav(&["ch1.xhtml"], &nav).toc.is_empty());
    }

    let wide = "<li><a href=\"../ch1.xhtml\">wide</a></li>".repeat(10_050);
    let nav = format!(r#"<html><body><nav epub:type="toc"><ol>{wide}</ol></nav></body></html>"#);
    let book = open_with_nav(&["ch1.xhtml"], &nav);
    assert_eq!(book.toc.len(), 10_000);
}

#[test]
fn chapters_in_other_encodings_are_kept() {
    let text = "<html><body><p>Caf\u{e9}</p></body></html>";
    let mut le = vec![0xFF, 0xFE];
    le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    let mut be = vec![0xFE, 0xFF];
    be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    let latin1: &[u8] = b"<html><body><p>Caf\xe9 au lait</p></body></html>";
    let book = open_with_ncx(
        &["le.xhtml", "be.xhtml", "latin1.xhtml"],
        &[
            ("le.xhtml", &le),
            ("be.xhtml", &be),
            ("latin1.xhtml", latin1),
        ],
        "",
    );
    assert_eq!(book.chapters.len(), 3);
    assert_eq!(book.chapters[0].html, text);
    assert_eq!(book.chapters[1].html, text);
    assert!(book.chapters[2].html.contains("au lait"));
}

#[test]
fn unreadable_chapter_keeps_its_place() {
    let book = open_with_ncx(
        &["missing.xhtml", "ch2.xhtml"],
        &[("ch2.xhtml", PAGE)],
        &nav_point(1, "Two", "ch2.xhtml", ""),
    );
    assert_eq!(book.chapters.len(), 2);
    assert!(book.chapters[0].html.contains("could not be read"));
    assert_eq!(book.chapter_paths[0], "OEBPS/missing.xhtml");
    assert_eq!(rows(&book.toc), [(0, "Two", 1)]);
}

#[test]
fn rejects_an_epub_with_only_binary_chapters() {
    // Stands in for an encrypted chapter.
    let noise: Vec<u8> = (0..=255u8).cycle().skip(128).take(4096).collect();
    let (manifest, spine) = chapter_items(&["ch1.xhtml"]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_custom_epub(
        &path,
        "2.0",
        "T",
        &manifest,
        &spine,
        &[("ch1.xhtml", &noise)],
    );
    assert!(epub_reader::book::open(&path).is_err());
}

#[test]
fn blank_title_falls_back_to_the_file_name() {
    let (manifest, spine) = chapter_items(&["ch1.xhtml"]);
    let dir = tempfile::tempdir().unwrap();
    for (name, title) in [("empty", ""), ("spaces", "   ")] {
        let path = dir.path().join(format!("{name}.epub"));
        write_custom_epub(
            &path,
            "2.0",
            title,
            &manifest,
            &spine,
            &[("ch1.xhtml", PAGE)],
        );
        assert_eq!(epub_reader::book::open(&path).unwrap().title, name);
    }
}

#[test]
fn recognises_books_without_a_usual_extension() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["mobi-book", "mobi-book.bin"] {
        let path = dir.path().join(name);
        write_mobi(&path);
        let book = epub_reader::book::open(&path).expect("MOBI opens");
        assert_eq!(book.format, epub_reader::book::Format::Mobi);
    }
    let path = dir.path().join("epub-book");
    write_epub(&path);
    let book = epub_reader::book::open(&path).expect("EPUB opens");
    assert_eq!(book.format, epub_reader::book::Format::Epub);
}

/// Try to open a one-page EPUB 2 with this title and this NCX file.
fn try_ncx(
    title: &str,
    ncx: &str,
) -> Result<epub_reader::book::Book, epub_reader::book::BookError> {
    let (mut manifest, spine) = chapter_items(&["ch1.xhtml"]);
    manifest.push_str(r#"<item id="ncx" href="toc.xml" media-type="text/xml"/>"#);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    let files = [("ch1.xhtml", PAGE), ("toc.xml", ncx.as_bytes())];
    write_custom_epub(&path, "2.0", title, &manifest, &spine, &files);
    epub_reader::book::open(&path)
}

#[test]
fn deeply_nested_files_are_refused() {
    let deep = "<a>".repeat(50_000);
    assert!(try_ncx("T", &format!("<ncx><navMap>{deep}")).is_err());
    assert!(try_ncx(&deep, "<ncx/>").is_err());
}

/// Open a book whose only chapter has this body, and convert the chapter.
fn chapter_blocks(body: &str) -> String {
    let page = format!("<html><body>{body}</body></html>");
    let book = open_with_ncx(&["ch1.xhtml"], &[("ch1.xhtml", page.as_bytes())], "");
    let blocks = epub_reader::render::parse_blocks(&book.chapters[0].html);
    format!("{blocks:?}")
}

#[test]
fn chapters_may_leave_out_end_tags() {
    let rows: String = (0..1_100).map(|i| format!("<tr><td>text {i}.")).collect();
    let items: String = (0..1_100).map(|i| format!("<li><p>text {i}.")).collect();
    let crossed: String = (0..2_100)
        .map(|i| format!("<b><i>text {i}.</b></i>"))
        .collect();
    for (body, count) in [
        (format!("<table>{rows}</table>"), 1_100),
        (format!("<ul>{items}</ul>"), 1_100),
        (format!("<p>{crossed}</p>"), 2_100),
    ] {
        let blocks = chapter_blocks(&body);
        for i in 0..count {
            assert!(blocks.contains(&format!("text {i}.")), "{i} of {count}");
        }
    }
}

#[test]
fn a_deeply_nested_chapter_does_not_stop_the_book() {
    let started = std::time::Instant::now();
    for tag in ["<div>", "<b>", "<table><tr><td>"] {
        chapter_blocks(&format!("before{}", tag.repeat(20_000)));
    }
    assert!(started.elapsed().as_secs() < 20);
}

/// Open a one-page book whose spine names `toc.xml` as its contents.
fn try_spine_toc(
    media_type: &str,
    toc: &str,
) -> Result<epub_reader::book::Book, epub_reader::book::BookError> {
    let (mut manifest, spine) = chapter_items(&["ch1.xhtml"]);
    // `write_custom_epub` always writes `toc="ncx"`, so close the spine early.
    manifest.push_str(&format!(
        r#"<item id="contents" href="toc.xml" media-type="{media_type}"/></manifest>
        <spine toc="contents">{spine}</spine><manifest>"#
    ));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    let files = [("ch1.xhtml", PAGE), ("toc.xml", toc.as_bytes())];
    write_custom_epub(&path, "2.0", "T", &manifest, "", &files);
    epub_reader::book::open(&path)
}

#[test]
fn contents_come_from_the_file_the_spine_names() {
    let point = nav_point(1, "One", "ch1.xhtml", "");
    let ncx = format!("<ncx><navMap>{point}</navMap></ncx>");
    let book = try_spine_toc("text/xml", &ncx).expect("book opens");
    assert_eq!(rows(&book.toc), [(0, "One", 0)]);

    // Checked like any other NCX.
    let deep = "<a>".repeat(50_000);
    assert!(try_spine_toc("text/xml", &deep).is_err());
    let entities = r#"<!DOCTYPE ncx [<!ENTITY a "<b>">]><ncx/>"#;
    assert!(try_spine_toc("text/xml", entities).is_err());
    // A page named there by mistake is not an NCX, and may be any HTML.
    assert!(try_spine_toc("application/xhtml+xml", &deep).is_ok());
}

/// Write a one-page book with these pictures, the first of them its cover.
fn write_picture_book(path: &Path, pictures: &[(&str, &[u8])]) {
    let (mut manifest, spine) = chapter_items(&["ch1.xhtml"]);
    let mut files = vec![("ch1.xhtml", PAGE)];
    for (i, (name, bytes)) in pictures.iter().enumerate() {
        let properties = if i == 0 { "cover-image" } else { "" };
        manifest.push_str(&format!(
            r#"<item id="p{i}" href="{name}" media-type="image/png" properties="{properties}"/>"#
        ));
        files.push((name, bytes));
    }
    write_custom_epub(path, "3.0", "T", &manifest, &spine, &files);
}

#[test]
fn the_cover_leads_to_its_picture() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_picture_book(&path, &[("b.png", TINY_PNG), ("a.png", b"other")]);
    let book = epub_reader::book::open(&path).expect("book opens");
    let mut keys: Vec<&String> = book.assets.keys().collect();
    keys.sort_unstable();
    assert_eq!(keys, ["OEBPS/a.png", "OEBPS/b.png", "cover:__"]);
    let cover = book.assets.get(epub_reader::book::COVER_KEY);
    assert_eq!(cover.as_deref(), Some(TINY_PNG));
}

#[test]
fn pictures_fail_cleanly_when_the_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    let open = || {
        write_picture_book(&path, &[("a.png", TINY_PNG), ("b.png", TINY_PNG)]);
        epub_reader::book::open(&path).expect("book opens")
    };
    let length = {
        open();
        std::fs::metadata(&path).unwrap().len() as usize
    };
    for changed in [
        Vec::new(),
        vec![0; length],
        vec![0xFF; length],
        b"PK\x03\x04".repeat(length / 4),
    ] {
        let book = open();
        assert!(book.assets.get("OEBPS/a.png").is_some());
        std::fs::write(&path, changed).unwrap();
        // The first is still in memory.
        assert!(book.assets.get("OEBPS/a.png").is_some());
        assert_eq!(book.assets.get("OEBPS/b.png"), None);
    }
}

#[test]
fn a_damaged_ncx_does_not_stop_the_book() {
    for ncx in ["", "not XML", "\u{0}\u{1}", "<ncx><navMap>"] {
        let book = try_ncx("T", ncx).expect("book opens");
        assert!(book.toc.is_empty());
    }
}

#[test]
fn ncx_contents_are_limited_in_depth_and_size() {
    let open = |points: &str| {
        try_ncx("T", &format!("<ncx><navMap>{points}</navMap></ncx>")).expect("book opens")
    };
    let deep = (0..60).fold(String::new(), |inner, i| {
        nav_point(i, "deep", "ch1.xhtml", &inner)
    });
    assert_eq!(rows(&open(&deep).toc).len(), 32);

    // The names match nothing until the last step of the search.
    let wide: String = (0..10_050)
        .map(|i| nav_point(i, "wide", "x/ch1.xhtml", ""))
        .collect();
    assert_eq!(open(&wide).toc.len(), 10_000);
}

#[test]
fn long_titles_and_labels_are_shortened() {
    let long = "ā".repeat(100_000);
    let ncx = format!(
        "<ncx><navMap>{}</navMap></ncx>",
        nav_point(1, &long, "ch1.xhtml", "")
    );
    let book = try_ncx(&long, &ncx).expect("book opens");
    for text in [&book.title, &book.toc[0].label] {
        assert_eq!(text.chars().count(), 300);
        assert!(text.ends_with('…'));
    }
}

#[test]
fn an_image_in_the_spine_resolves_to_its_asset() {
    let manifest = r#"<item id="p" href="img/a%20%26b.png" media-type="image/png"/>"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    let files = [("img/a &b.png", TINY_PNG)];
    write_custom_epub(
        &path,
        "2.0",
        "T",
        manifest,
        r#"<itemref idref="p"/>"#,
        &files,
    );
    let book = epub_reader::book::open(&path).expect("book opens");
    let chapter = &book.chapters[0];
    let src = chapter.html.split('"').nth(1).unwrap();
    assert_eq!(src, "/OEBPS/img/a%20%26b.png");
    let key = epub_reader::book::resolve_href(&chapter.base, src);
    assert!(book.assets.contains_key(&key), "{key}");
}

//! Runs the whole interface for a few frames without a window, on each screen.

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use egui::{Context, Pos2, RawInput, Rect, Shape, Vec2};
use epub_reader::state::{State, Typeface};
use epub_reader::ui::ReaderApp;

const FRAMES: usize = 6;

/// A two-chapter EPUB with a contents list.
fn write_epub(path: &Path) {
    let files = [
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
        ),
        (
            "content.opf",
            r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Fixture</dc:title>
    <dc:identifier id="uid">fixture</dc:identifier>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="c2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx"><itemref idref="c1"/><itemref idref="c2"/></spine>
</package>"#,
        ),
        (
            "toc.ncx",
            r#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1"><navMap>
  <navPoint id="n1" playOrder="1"><navLabel><text>First entry</text></navLabel><content src="c1.xhtml"/></navPoint>
  <navPoint id="n2" playOrder="2"><navLabel><text>Second entry</text></navLabel><content src="c2.xhtml"/></navPoint>
</navMap></ncx>"#,
        ),
        (
            "c1.xhtml",
            "<html><body><h1>Opening heading</h1><p>Some <b>bold</b> text.</p></body></html>",
        ),
        (
            "c2.xhtml",
            "<html><body><h1>Closing heading</h1><ul><li>item</li></ul></body></html>",
        ),
    ];
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, text) in files {
        zip.start_file(name, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    std::fs::write(path, zip.finish().unwrap().into_inner()).unwrap();
}

/// An app that keeps its state in `dir`, never in the real settings.
fn app_in(dir: &Path, typeface: Typeface) -> (Context, ReaderApp) {
    let ctx = Context::default();
    let mut state = State::load_from_folder(dir);
    state.typeface = typeface;
    let app = ReaderApp::from_state(&ctx, state, None);
    (ctx, app)
}

fn collect_text(shape: &Shape, out: &mut Vec<String>) {
    match shape {
        Shape::Text(text) => out.push(text.galley.text().to_owned()),
        Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect_text(shape, out)),
        _ => {}
    }
}

/// Run a few frames, then return the text painted in the last one.
fn painted_text(ctx: &Context, app: &mut ReaderApp, size: Vec2) -> String {
    let mut text = Vec::new();
    for _ in 0..FRAMES {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
        // egui insists that new textures are dealt with.
        output.textures_delta.clear();
        text.clear();
        for clipped in &output.shapes {
            collect_text(&clipped.shape, &mut text);
        }
    }
    text.join("\n")
}

/// Run `check` for both typefaces at a wide and a narrow window size, with an
/// empty folder each time.
fn for_each_setup(check: impl Fn(&Path, Typeface, Vec2)) {
    for typeface in [Typeface::Sans, Typeface::Serif] {
        for size in [Vec2::new(1100.0, 760.0), Vec2::new(520.0, 480.0)] {
            let dir = tempfile::tempdir().unwrap();
            check(dir.path(), typeface, size);
        }
    }
}

fn book_in(dir: &Path) -> PathBuf {
    let path = dir.join("fixture.epub");
    write_epub(&path);
    path
}

#[track_caller]
fn assert_painted(text: &str, wanted: &[&str]) {
    for wanted in wanted {
        assert!(text.contains(wanted), "{wanted:?} is missing from:\n{text}");
    }
}

#[test]
fn home_screen_draws() {
    for_each_setup(|dir, typeface, size| {
        let (ctx, mut app) = app_in(dir, typeface);
        let text = painted_text(&ctx, &mut app, size);
        assert_painted(&text, &["A quiet place to read."]);
        assert!(!text.contains("RECENT"));
    });
}

#[test]
fn about_screen_draws() {
    for_each_setup(|dir, typeface, size| {
        let (ctx, mut app) = app_in(dir, typeface);
        app.show_about();
        let text = painted_text(&ctx, &mut app, size);
        assert_painted(&text, &["epub-reader", env!("CARGO_PKG_VERSION")]);
    });
}

#[test]
fn reader_draws_with_and_without_panels() {
    for_each_setup(|dir, typeface, size| {
        let (ctx, mut app) = app_in(dir, typeface);
        app.try_open_book(book_in(dir), &ctx).unwrap();
        let text = painted_text(&ctx, &mut app, size);
        assert_painted(&text, &["Opening heading"]);
        assert!(!text.contains("Second entry") && !text.contains("TYPEFACE"));

        assert!(app.set_contents_open(true));
        app.set_settings_open(true);
        let text = painted_text(&ctx, &mut app, size);
        assert_painted(&text, &["Opening heading", "Second entry", "TYPEFACE"]);

        assert!(app.show_chapter(1));
        assert!(app.scroll_to_fraction(1.0));
        let text = painted_text(&ctx, &mut app, size);
        assert_painted(&text, &["Closing heading"]);
        assert!(!app.show_chapter(2));
    });
}

#[test]
fn state_is_kept_in_the_given_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Serif);
    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    app.show_home();
    let text = painted_text(&ctx, &mut app, Vec2::new(1100.0, 760.0));
    assert_painted(&text, &["RECENT", "Fixture"]);

    let saved = State::load_from_folder(dir.path());
    assert_eq!(saved.recents.len(), 1);
    assert_eq!(saved.typeface, Typeface::Serif);
}

#[test]
fn a_bad_book_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("junk.epub");
    std::fs::write(&path, b"not a book").unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    assert!(app.try_open_book(path, &ctx).is_err());
    assert!(!app.set_contents_open(true));
    assert!(!app.show_chapter(0));
    assert!(!app.scroll_to_fraction(0.5));
}

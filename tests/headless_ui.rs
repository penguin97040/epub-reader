//! Runs the whole interface for a few frames without a window, on each screen.

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use egui::epaint::TextShape;
use egui::{Color32, Context, Event, FullOutput, Pos2, RawInput, Rect, Shape, Theme, Vec2};
use epub_reader::state::{State, Typeface};
use epub_reader::theme;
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

/// One frame, with `input` completed by the screen size.
fn frame(ctx: &Context, app: &mut ReaderApp, size: Vec2, mut input: RawInput) -> FullOutput {
    input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, size));
    let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
    output.textures_delta.clear();
    output
}

/// The first painted text that reads exactly `wanted`.
#[track_caller]
fn find_text<'a>(output: &'a FullOutput, wanted: &str) -> &'a TextShape {
    let found = output
        .shapes
        .iter()
        .find_map(|clipped| match &clipped.shape {
            Shape::Text(text) if text.galley.text() == wanted => Some(text),
            _ => None,
        });
    found.unwrap_or_else(|| panic!("{wanted:?} was not painted"))
}

/// The colour a piece of text is seen in.
fn seen_colour(text: &TextShape) -> Color32 {
    let laid_out = text.galley.job.sections[0].format.color;
    match text.override_text_color {
        Some(colour) => colour,
        None if laid_out == Color32::PLACEHOLDER => text.fallback_color,
        None => laid_out,
    }
}

/// The colour of a button's text at rest, then with the pointer over it.
#[track_caller]
fn button_colours(ctx: &Context, app: &mut ReaderApp, label: &str) -> [Color32; 2] {
    let size = Vec2::new(1100.0, 760.0);
    let mut output = frame(ctx, app, size, RawInput::default());
    for _ in 0..FRAMES {
        output = frame(ctx, app, size, RawInput::default());
    }
    let text = find_text(&output, label);
    let resting = seen_colour(text);
    let centre = text.pos + text.galley.size() / 2.0;
    for _ in 0..FRAMES {
        let input = RawInput {
            events: vec![Event::PointerMoved(centre)],
            ..Default::default()
        };
        output = frame(ctx, app, size, input);
    }
    let hovered = seen_colour(find_text(&output, label));
    [resting, hovered]
}

#[test]
fn button_text_keeps_contrast_when_hovered() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    let primary = button_colours(&ctx, &mut app, "OPEN BOOK");
    assert_eq!(primary, [theme::BLACK, theme::BLACK]);

    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    let secondary = button_colours(&ctx, &mut app, "NEXT");
    assert_eq!(secondary, [theme::BEAK, theme::BLACK]);
    let text_size = button_colours(&ctx, &mut app, "A+");
    assert_eq!(text_size, [theme::MUTED, theme::TEXT]);
}

#[test]
fn a_light_system_theme_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    for system_theme in [Theme::Dark, Theme::Light] {
        let input = RawInput {
            system_theme: Some(system_theme),
            ..Default::default()
        };
        frame(&ctx, &mut app, Vec2::new(1100.0, 760.0), input);
        assert_eq!(ctx.theme(), Theme::Dark);
        assert_eq!(ctx.global_style().visuals, theme::visuals());
    }
}

#[test]
fn an_open_error_is_not_in_the_accent_colour() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("junk.epub");
    std::fs::write(&path, b"not a book").unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    let message = app.try_open_book(path, &ctx).unwrap_err();
    let size = Vec2::new(1100.0, 760.0);
    // On the home screen, then in the bar under another screen's title bar.
    for about in [false, true] {
        if about {
            app.show_about();
        }
        frame(&ctx, &mut app, size, RawInput::default());
        let output = frame(&ctx, &mut app, size, RawInput::default());
        assert_eq!(seen_colour(find_text(&output, &message)), theme::TEXT);
    }
}

#[test]
fn the_settings_popover_stays_inside_the_window() {
    // A 520 x 480 window at UI scales of 100%, 150% and 200%, and a tiny one.
    for size in [
        Vec2::new(520.0, 480.0),
        Vec2::new(347.0, 320.0),
        Vec2::new(260.0, 240.0),
        Vec2::new(200.0, 200.0),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
        app.set_settings_open(true);
        for _ in 0..FRAMES {
            frame(&ctx, &mut app, size, RawInput::default());
        }
        let popover = ctx
            .memory(|memory| memory.area_rect(egui::Id::unique("settings_popover")))
            .unwrap();
        let window = Rect::from_min_size(Pos2::ZERO, size).shrink(7.5);
        assert!(window.contains_rect(popover), "{popover:?} in {size:?}");
    }
}

#[test]
fn every_line_of_the_licence_is_shown() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.show_about();
    let text = painted_text(&ctx, &mut app, Vec2::new(1100.0, 4000.0));
    for line in include_str!("../assets/fonts/OFL-Geist.txt").lines() {
        // Lines of dashes are drawn as rules instead.
        if line.chars().any(|c| c != '-') {
            assert!(text.contains(line.trim_end()), "{line:?} is missing");
        }
    }
    assert!(!text.contains("---"));
}

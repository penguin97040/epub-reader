//! Runs the whole interface for a few frames without a window, on each screen.

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use egui::epaint::TextShape;
use egui::{
    Color32, Context, Event, FullOutput, Id, Key, Modifiers, PointerButton, Pos2, RawInput, Rect,
    Shape, Stroke, Theme, Vec2,
};
use epub_reader::state::{State, Typeface};
use epub_reader::theme;
use epub_reader::ui::ReaderApp;

const FRAMES: usize = 6;

const NAV_POINTS: &str = r#"
  <navPoint id="n1" playOrder="1"><navLabel><text>First entry</text></navLabel><content src="c1.xhtml"/></navPoint>
  <navPoint id="n2" playOrder="2"><navLabel><text>Second entry</text></navLabel><content src="c2.xhtml"/></navPoint>
"#;

/// A two-chapter EPUB with a contents list.
fn write_epub(path: &Path) {
    write_epub_with(
        path,
        NAV_POINTS,
        "<html><body><h1>Opening heading</h1><p>Some <b>bold</b> text.</p></body></html>",
        "<html><body><h1>Closing heading</h1><ul><li>item</li></ul></body></html>",
    );
}

fn write_epub_with(path: &Path, nav_points: &str, first: &str, second: &str) {
    write_epub_files(path, nav_points, first, second, &[]);
}

/// The same with a picture in it, under the name `pic.png`.
fn write_picture_book(path: &Path) {
    let page = "<html><body><p><img src=\"pic.png\" alt=\"a picture\"/></p></body></html>";
    let mut picture = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(20, 10)
        .write_to(&mut picture, image::ImageFormat::Png)
        .unwrap();
    write_epub_files(path, NAV_POINTS, page, page, picture.get_ref());
}

fn write_epub_files(path: &Path, nav_points: &str, first: &str, second: &str, picture: &[u8]) {
    let ncx = format!(
        r#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1"><navMap>{nav_points}</navMap></ncx>"#
    );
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
    <item id="p" href="pic.png" media-type="image/png"/>
  </manifest>
  <spine toc="ncx"><itemref idref="c1"/><itemref idref="c2"/></spine>
</package>"#,
        ),
        ("toc.ncx", &ncx),
        ("c1.xhtml", first),
        ("c2.xhtml", second),
    ];
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, text) in files {
        zip.start_file(name, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    if !picture.is_empty() {
        zip.start_file("pic.png", options).unwrap();
        zip.write_all(picture).unwrap();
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

const WINDOW: Vec2 = Vec2::new(1100.0, 760.0);

/// Open a book whose chapters are long enough to scroll, with ids to link to
/// and contents entries that point inside the second one.
fn app_with_links(dir: &Path) -> (Context, ReaderApp) {
    let filler = |name: &str, from: usize| -> String {
        (from..from + 40)
            .map(|i| format!("<p>{name} filler {i}</p>"))
            .collect()
    };
    let point = |label: &str, src: &str| {
        format!(
            r#"<navPoint><navLabel><text>{label}</text></navLabel><content src="{src}"/></navPoint>"#
        )
    };
    let nav_points = [
        point("Entry one", "c1.xhtml"),
        point("Entry two", "c2.xhtml"),
        point("Entry notes", "c2.xhtml#notes"),
        point("Entry end", "c2.xhtml#end"),
    ]
    .concat();
    let first = [
        "<html><body><p>First top</p>",
        &filler("first", 0),
        "<p id='mid'>First middle</p>",
        &filler("first", 40),
        "</body></html>",
    ]
    .concat();
    let second = [
        "<html><body><p>Second top</p>",
        &filler("second", 0),
        "<table id='notes'><tr><td>Notes table</td></tr></table>",
        &filler("second", 40),
        "<p>Before <a id='end'></a>end</p>",
        &filler("second", 80),
        "</body></html>",
    ]
    .concat();
    let path = dir.join("links.epub");
    write_epub_with(&path, &nav_points, &first, &second);
    let (ctx, mut app) = app_in(dir, Typeface::Sans);
    app.try_open_book(path, &ctx).unwrap();
    app.set_contents_open(true);
    (ctx, app)
}

/// Draw a few frames, the first with these events, and return the last.
fn settle(ctx: &Context, app: &mut ReaderApp, events: &[Event]) -> FullOutput {
    let input = RawInput {
        events: events.to_vec(),
        ..Default::default()
    };
    let mut output = frame(ctx, app, WINDOW, input);
    for _ in 0..FRAMES {
        output = frame(ctx, app, WINDOW, RawInput::default());
    }
    output
}

/// The labels of the contents entries marked as current.
fn marked_entries(output: &FullOutput) -> Vec<&str> {
    output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            Shape::Text(text) if seen_colour(text) == theme::BEAK => Some(text.galley.text()),
            _ => None,
        })
        .filter(|text| text.starts_with("Entry"))
        .collect()
}

/// Check that this text is the first in the view, just under the title bar.
#[track_caller]
fn assert_at_top(output: &FullOutput, wanted: &str) {
    const BAR_HEIGHT: f32 = 48.0;
    let gap = find_text(output, wanted).pos.y - BAR_HEIGHT;
    assert!((0.0..40.0).contains(&gap), "{wanted:?} is {gap} down");
}

#[test]
fn links_lead_to_a_place_inside_a_chapter() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_with_links(dir.path());
    assert_eq!(marked_entries(&settle(&ctx, &mut app, &[])), ["Entry one"]);

    for (link, text, entry) in [
        ("#mid", "First middle", "Entry one"),
        ("c2.xhtml#notes", "Notes table", "Entry notes"),
        ("#end", "Before end", "Entry end"),
        ("c2.xhtml", "Second top", "Entry two"),
        ("c1.xhtml#mid", "First middle", "Entry one"),
        ("c2.xhtml#gone", "Second top", "Entry two"),
        ("c2.xhtml#e%6Ed", "Before end", "Entry end"),
        ("#gone", "Second top", "Entry two"),
    ] {
        assert!(app.follow_link(link), "{link}");
        let output = settle(&ctx, &mut app, &[]);
        assert_at_top(&output, text);
        assert_eq!(marked_entries(&output), [entry], "{link}");
    }
    assert!(!app.follow_link("c3.xhtml#mid"));
    assert_at_top(&settle(&ctx, &mut app, &[]), "Second top");
}

#[test]
fn going_back_returns_to_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_with_links(dir.path());
    app.scroll_to_fraction(0.3);
    let output = settle(&ctx, &mut app, &[]);
    let start = find_text(&output, "first filler 30").pos;

    let key = |pressed| Event::Key {
        key: Key::ArrowLeft,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::ALT,
    };
    let button = |pressed| Event::PointerButton {
        pos: Pos2::new(600.0, 400.0),
        button: PointerButton::Extra1,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let alt = Event::ModifiersChanged(Modifiers::ALT);
    let no_alt = Event::ModifiersChanged(Modifiers::NONE);
    for back in [
        &[alt, key(true), key(false)],
        &[no_alt, button(true), button(false)],
    ] {
        app.follow_link("c2.xhtml#notes");
        settle(&ctx, &mut app, &[]);
        app.follow_link("#end");
        assert_at_top(&settle(&ctx, &mut app, &[]), "Before end");

        let output = settle(&ctx, &mut app, back);
        assert_at_top(&output, "Notes table");
        // The second time there is nowhere further to go.
        for _ in 0..2 {
            let output = settle(&ctx, &mut app, back);
            let pos = find_text(&output, "first filler 30").pos;
            assert!((pos.y - start.y).abs() < 2.0, "{pos:?} {start:?}");
        }
    }
}

#[test]
fn contents_entries_lead_to_their_place() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_with_links(dir.path());
    for (entry, text) in [
        ("Entry end", "Before end"),
        ("Entry notes", "Notes table"),
        ("Entry one", "First top"),
        ("Entry notes", "Notes table"),
        ("Entry two", "Second top"),
    ] {
        let output = settle(&ctx, &mut app, &[]);
        let pos = find_text(&output, entry).pos + Vec2::splat(4.0);
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        settle(&ctx, &mut app, &[Event::PointerMoved(pos)]);
        settle(&ctx, &mut app, &[button(true)]);
        let output = settle(&ctx, &mut app, &[button(false)]);
        assert_at_top(&output, text);
        assert_eq!(marked_entries(&output), [entry]);
    }
}

/// One frame in which a key goes down.
fn press(ctx: &Context, app: &mut ReaderApp, size: Vec2, key: Key) -> FullOutput {
    let input = RawInput {
        events: vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
        ..Default::default()
    };
    frame(ctx, app, size, input)
}

/// The focus outlines painted, which are the only strokes this thick.
fn outlines(output: &FullOutput) -> Vec<Rect> {
    output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            Shape::Rect(shape) if shape.stroke == Stroke::new(2.0, theme::BEAK) => Some(shape.rect),
            _ => None,
        })
        .collect()
}

/// The area a piece of text is painted in.
#[track_caller]
fn text_rect(output: &FullOutput, wanted: &str) -> Rect {
    let text = find_text(output, wanted);
    Rect::from_min_size(text.pos, text.galley.size())
}

/// Press Tab until the outline is around `label`.
#[track_caller]
fn tab_to(ctx: &Context, app: &mut ReaderApp, size: Vec2, label: &str) {
    for _ in 0..40 {
        let output = press(ctx, app, size, Key::Tab);
        let around = outlines(&output);
        assert!(around.len() <= 1, "{around:?}");
        if let [outline] = around[..]
            && outline.contains_rect(text_rect(&output, label))
        {
            return;
        }
    }
    panic!("Tab never reached {label:?}");
}

fn bar_button(name: &str) -> Id {
    Id::unique(("bar_button", name))
}

fn focused(ctx: &Context) -> Option<Id> {
    ctx.memory(|memory| memory.focused())
}

fn has_area(ctx: &Context, name: &str) -> bool {
    ctx.memory(|memory| {
        memory
            .areas()
            .visible_layer_ids()
            .iter()
            .any(|layer| layer.id == Id::unique(name))
    })
}

#[test]
fn tab_visits_the_title_bar_from_left_to_right() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    let size = Vec2::new(1100.0, 760.0);
    let output = frame(&ctx, &mut app, size, RawInput::default());
    assert!(outlines(&output).is_empty());

    let mut names = vec![
        "contents", "library", "smaller", "bigger", "open", "settings",
    ];
    if !cfg!(target_os = "macos") {
        names.extend(["minimise", "maximise", "close"]);
    }
    let mut left = 0.0;
    for name in names {
        let output = press(&ctx, &mut app, size, Key::Tab);
        assert_eq!(focused(&ctx), Some(bar_button(name)), "{name}");
        let [outline] = outlines(&output)[..] else {
            panic!("{name} has no outline");
        };
        assert!(outline.left() > left, "{name}");
        left = outline.left();
    }
}

#[test]
fn tab_reaches_the_main_button_and_enter_activates_it() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    let size = Vec2::new(1100.0, 760.0);
    frame(&ctx, &mut app, size, RawInput::default());
    tab_to(&ctx, &mut app, size, "OPEN BOOK");

    // The button itself opens the system's file picker, so ask egui whether
    // Enter counts as a click, without drawing the app.
    let id = focused(&ctx).unwrap();
    for (key, clicks) in [(Key::Enter, true), (Key::Space, true), (Key::A, false)] {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events: vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut clicked = false;
        let mut output = ctx.run_ui(input, |_| {
            clicked = ctx.read_response(id).unwrap().clicked();
        });
        output.textures_delta.clear();
        assert_eq!(clicked, clicks, "{key:?}");
        ctx.memory_mut(|memory| memory.request_focus(id));
        // Draw the button again, with no key pressed.
        frame(&ctx, &mut app, size, RawInput::default());
    }
}

#[test]
fn recent_books_and_page_buttons_work_from_the_keyboard() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    app.show_home();
    let size = Vec2::new(1100.0, 760.0);
    frame(&ctx, &mut app, size, RawInput::default());
    tab_to(&ctx, &mut app, size, "Fixture");
    press(&ctx, &mut app, size, Key::Enter);
    let text = painted_text(&ctx, &mut app, size);
    assert_painted(&text, &["Opening heading"]);

    tab_to(&ctx, &mut app, size, "NEXT");
    press(&ctx, &mut app, size, Key::Space);
    let text = painted_text(&ctx, &mut app, size);
    assert_painted(&text, &["Closing heading"]);
}

#[test]
fn the_settings_take_and_return_keyboard_focus() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Serif);
    let size = Vec2::new(520.0, 480.0);
    frame(&ctx, &mut app, size, RawInput::default());
    let settings = bar_button("settings");
    while focused(&ctx) != Some(settings) {
        press(&ctx, &mut app, size, Key::Tab);
    }
    press(&ctx, &mut app, size, Key::Enter);
    // Long enough for the popover to fade in.
    let mut output = frame(&ctx, &mut app, size, RawInput::default());
    for _ in 0..4 * FRAMES {
        output = frame(&ctx, &mut app, size, RawInput::default());
    }
    assert!(has_area(&ctx, "settings_popover"));
    // The current choice has the focus, so a held Enter changes nothing.
    assert!(outlines(&output)[0].contains_rect(text_rect(&output, "Serif")));

    // Every control can be reached, and focus then leaves for the title bar.
    tab_to(&ctx, &mut app, size, "RESET");
    tab_to(&ctx, &mut app, size, "ABOUT & LICENCES");
    press(&ctx, &mut app, size, Key::Tab);
    frame(&ctx, &mut app, size, RawInput::default());
    assert_eq!(focused(&ctx), Some(bar_button("open")));

    press(&ctx, &mut app, size, Key::Escape);
    frame(&ctx, &mut app, size, RawInput::default());
    assert!(!has_area(&ctx, "settings_popover"));
    assert_eq!(focused(&ctx), Some(settings));
}

#[test]
fn a_stepper_keeps_focus_at_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.state.font_size = 39.0;
    app.set_settings_open(true);
    let size = Vec2::new(1100.0, 760.0);
    for _ in 0..FRAMES {
        frame(&ctx, &mut app, size, RawInput::default());
    }
    tab_to(&ctx, &mut app, size, "+");
    let id = focused(&ctx);
    for _ in 0..3 {
        press(&ctx, &mut app, size, Key::Enter);
    }
    assert_eq!(app.state.font_size, 40.0);
    assert!(id.is_some());
    assert_eq!(focused(&ctx), id);
}

#[test]
fn contents_cover_the_page_only_in_a_narrow_window() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    for (width, covered) in [
        (1100.0, false),
        (470.0, false),
        (469.0, true),
        (260.0, true),
    ] {
        let size = Vec2::new(width, 480.0);
        app.set_contents_open(true);
        let text = painted_text(&ctx, &mut app, size);
        assert_painted(&text, &["Second entry", "PREVIOUS", "NEXT"]);
        assert_eq!(!text.contains("Opening heading"), covered, "{width}");

        // Escape closes the contents only where they are in the way.
        press(&ctx, &mut app, size, Key::Escape);
        let text = painted_text(&ctx, &mut app, size);
        assert_painted(&text, &["Opening heading"]);
        assert_eq!(!text.contains("Second entry"), covered, "{width}");
    }
}

#[test]
fn choosing_an_entry_uncovers_the_page() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    for (size, stays) in [
        (Vec2::new(375.0, 600.0), false),
        (Vec2::new(1100.0, 760.0), true),
    ] {
        app.set_contents_open(true);
        painted_text(&ctx, &mut app, size);
        let output = frame(&ctx, &mut app, size, RawInput::default());
        let entry = text_rect(&output, "Second entry").center();
        for pressed in [true, false] {
            let input = RawInput {
                events: vec![
                    Event::PointerMoved(entry),
                    Event::PointerButton {
                        pos: entry,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
                ..Default::default()
            };
            frame(&ctx, &mut app, size, input);
        }
        let text = painted_text(&ctx, &mut app, size);
        assert_painted(&text, &["Closing heading"]);
        assert_eq!(text.contains("CONTENTS"), stays);
    }
}

#[test]
fn escape_closes_the_settings_before_the_contents() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    app.set_contents_open(true);
    app.set_settings_open(true);
    let size = Vec2::new(375.0, 600.0);
    painted_text(&ctx, &mut app, size);
    press(&ctx, &mut app, size, Key::Escape);
    let text = painted_text(&ctx, &mut app, size);
    assert!(!text.contains("TYPEFACE") && text.contains("Second entry"));
    press(&ctx, &mut app, size, Key::Escape);
    let text = painted_text(&ctx, &mut app, size);
    assert!(!text.contains("Second entry"));
    assert_eq!(focused(&ctx), Some(bar_button("contents")));
}

#[test]
fn page_buttons_never_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    // The smallest window, 520 points wide, at UI scales of 100% to 200%.
    for width in [520.0, 347.0, 260.0] {
        for contents in [false, true] {
            app.set_contents_open(contents);
            let size = Vec2::new(width, 480.0);
            painted_text(&ctx, &mut app, size);
            let output = frame(&ctx, &mut app, size, RawInput::default());
            let previous = text_rect(&output, "PREVIOUS");
            let next = text_rect(&output, "NEXT");
            // Each has 14 points of button around its text.
            assert!(previous.right() + 28.0 < next.left(), "{width}");
            assert!(next.right() + 14.0 < width, "{width}");
        }
    }
}

#[test]
fn covering_the_page_keeps_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(book_in(dir.path()), &ctx).unwrap();
    // Short enough for the chapter to scroll.
    let size = Vec2::new(375.0, 200.0);
    let text = "Opening heading";
    painted_text(&ctx, &mut app, size);
    let top = text_rect(&frame(&ctx, &mut app, size, RawInput::default()), text);
    app.scroll_to_fraction(0.2);
    painted_text(&ctx, &mut app, size);
    let before = text_rect(&frame(&ctx, &mut app, size, RawInput::default()), text);
    assert!(before.top() < top.top());

    app.set_contents_open(true);
    painted_text(&ctx, &mut app, size);
    press(&ctx, &mut app, size, Key::Escape);
    let after = text_rect(&frame(&ctx, &mut app, size, RawInput::default()), text);
    assert_eq!(after, before);
}

/// Open a book whose second chapter has 3,000 paragraphs of many lengths, with
/// contents entries to three of them.
fn app_with_long_chapter(dir: &Path) -> (Context, ReaderApp, PathBuf) {
    let paragraphs: String = (0..3_000)
        .map(|i| {
            let words = "some words ".repeat(i * 7 % 40);
            format!("<p id='p{i}'>Place {i} {words}</p>")
        })
        .collect();
    let nav_points: String = [("Entry top", ""), ("Entry middle", "#p1500"), ("Entry end", "#p2900")]
        .iter()
        .map(|(label, id)| {
            format!(
                r#"<navPoint><navLabel><text>{label}</text></navLabel><content src="c2.xhtml{id}"/></navPoint>"#
            )
        })
        .collect();
    let path = dir.join("long.epub");
    let html = |body: &str| format!("<html><body>{body}</body></html>");
    write_epub_with(
        &path,
        &nav_points,
        &html("<p>First</p>"),
        &html(&paragraphs),
    );
    let (ctx, mut app) = app_in(dir, Typeface::Sans);
    app.set_measure_limit(20);
    app.try_open_book(path.clone(), &ctx).unwrap();
    (ctx, app, path)
}

/// The first paragraph in view, and how far its top is below the title bar.
fn first_place(output: &FullOutput) -> (String, f32) {
    let mut places = output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            Shape::Text(text) if text.galley.text().starts_with("Place") => {
                let name = text.galley.text().split(' ').take(2).collect::<Vec<_>>();
                Some((name.join(" "), text.pos.y - 48.0))
            }
            _ => None,
        });
    places.next().expect("a paragraph is in view")
}

#[test]
fn the_place_in_a_long_chapter_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app, path) = app_with_long_chapter(dir.path());
    assert!(app.follow_link("c2.xhtml#p1234"));
    for _ in 0..3 {
        frame(&ctx, &mut app, WINDOW, RawInput::default());
    }
    // A little further, so that the view starts part of the way into a block.
    for _ in 0..FRAMES {
        let input = RawInput {
            events: vec![
                Event::PointerMoved(Pos2::new(600.0, 400.0)),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(0.0, -20.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        frame(&ctx, &mut app, WINDOW, input);
    }
    let before = first_place(&settle(&ctx, &mut app, &[]));
    assert!(before.1 < -10.0, "{before:?}");
    app.show_home();

    // One line at the largest size used here.
    let line = 24.0 * app.state.line_height;
    for (size, font_size) in [
        (WINDOW, 17.0),
        (WINDOW, 24.0),
        (Vec2::new(600.0, 500.0), 17.0),
    ] {
        let mut state = State::load_from_folder(dir.path());
        state.font_size = font_size;
        let ctx = Context::default();
        let mut app = ReaderApp::from_state(&ctx, state, None);
        app.set_measure_limit(20);
        app.try_open_book(path.clone(), &ctx).unwrap();
        let first = first_place(&frame(&ctx, &mut app, size, RawInput::default()));
        assert_eq!(first.0, before.0, "{size:?} {font_size}");
        if font_size == 17.0 && size == WINDOW {
            assert!((first.1 - before.1).abs() <= 1.0, "{first:?} {before:?}");
        }
        assert!(
            first.1 <= 0.0 && first.1 > before.1 * 3.0 - line,
            "{first:?}"
        );
        // It does not drift as the rest is measured.
        for _ in 0..20 {
            let output = frame(&ctx, &mut app, size, RawInput::default());
            assert_eq!(first_place(&output), first);
        }
    }
}

#[test]
fn the_contents_follow_a_long_chapter() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app, _) = app_with_long_chapter(dir.path());
    app.set_contents_open(true);
    // Most of these places are never laid out.
    for (link, entry) in [
        ("c2.xhtml#p2999", "Entry end"),
        ("c2.xhtml#p1499", "Entry top"),
        ("c2.xhtml#p1500", "Entry middle"),
        ("c2.xhtml#p2800", "Entry middle"),
        ("c2.xhtml#p3", "Entry top"),
    ] {
        assert!(app.follow_link(link));
        let mut output = frame(&ctx, &mut app, WINDOW, RawInput::default());
        for _ in 0..2 {
            output = frame(&ctx, &mut app, WINDOW, RawInput::default());
        }
        assert!(app.layout_counts().0 < 100);
        assert!(app.layout_counts().1 > 2_000);
        assert_eq!(marked_entries(&output), [entry], "{link}");
    }
}

#[test]
fn an_old_saved_place_lands_nearby() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, mut app, _) = app_with_long_chapter(dir.path());
    app.show_chapter(1);
    // Half of the height, as it used to be saved, is about half of the blocks.
    app.scroll_to_fraction(0.5);
    let output = frame(&ctx, &mut app, WINDOW, RawInput::default());
    assert_eq!(first_place(&output).0, "Place 1500");
    let (chapter, fraction) = app.place().unwrap();
    assert_eq!(chapter, 1);
    assert!((fraction - 0.5).abs() < 0.001);
}

/// A book whose file cannot be read for a while gets its pictures back without
/// the reader having to do anything.
#[test]
fn pictures_come_back_when_the_file_can_be_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_picture_book(&path);
    let whole = std::fs::read(&path).unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let put_back = || {
        std::fs::write(&path, &whole).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
    };
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(path.clone(), &ctx).unwrap();
    let mut draw = |time| {
        let input = RawInput {
            time: Some(time),
            ..Default::default()
        };
        let output = frame(&ctx, &mut app, WINDOW, input);
        let mut text = Vec::new();
        for clipped in &output.shapes {
            collect_text(&clipped.shape, &mut text);
        }
        let delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        (text.join("\n").contains("[image: a picture]"), delay)
    };

    std::fs::write(&path, b"").unwrap();
    for time in [1.0, 1.1, 1.2, 1.3] {
        assert!(draw(time).0);
    }
    // Looked at again now and then, not in every frame.
    let (_, delay) = draw(1.4);
    assert!((1.0..=2.0).contains(&delay.as_secs_f64()), "{delay:?}");

    put_back();
    assert!(draw(1.5).0);
    assert!(!draw(3.1).0);

    // The picture is in memory now.
    std::fs::write(&path, b"").unwrap();
    assert!(!draw(9.0).0);
}

/// An enormous paragraph is laid out in pieces, which begin and end between
/// words and have no space of their own at the join.
#[test]
fn an_enormous_paragraph_is_joined_between_words() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    let plain = "plain words ".repeat(1_700);
    let letter = "Dear John, all is well. ".repeat(2_300);
    let page = format!("<html><body><p>{plain}he wrote: <i>{letter}</i></p></body></html>");
    write_epub_with(&path, NAV_POINTS, &page, &page);
    let (ctx, mut app) = app_in(dir.path(), Typeface::Sans);
    app.try_open_book(path, &ctx).unwrap();

    let mut pieces = std::collections::BTreeSet::new();
    for step in 0..=20 {
        assert!(app.scroll_to_fraction(step as f32 / 20.0));
        for _ in 0..3 {
            let output = frame(&ctx, &mut app, WINDOW, RawInput::default());
            let mut text = Vec::new();
            for clipped in &output.shapes {
                collect_text(&clipped.shape, &mut text);
            }
            pieces.extend(text.into_iter().filter(|text| text.len() > 1_000));
        }
    }
    assert!(pieces.len() > 3, "{}", pieces.len());
    let known = "plain words he wrote: Dear John, all is well.";
    for piece in &pieces {
        assert!(!piece.starts_with(' ') && !piece.contains("  "));
        for word in piece.split(' ').filter(|word| !word.is_empty()) {
            assert!(known.split(' ').any(|k| k == word), "{word:?}");
        }
    }
}

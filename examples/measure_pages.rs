//! Times the real interface on enormous synthetic chapters, with no window.
//! For checking that a frame's work and memory do not grow with the chapter.
//!
//! `cargo run --release --example measure_pages -- some/empty/folder [case]...`

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use egui::{Context, Event, Modifiers, MouseWheelUnit, Pos2, RawInput, Rect, TouchPhase, Vec2};
use epub_reader::state::State;
use epub_reader::ui::ReaderApp;

const WINDOW: Vec2 = Vec2::new(1100.0, 760.0);
/// Frames timed while scrolling, before and after everything is measured.
const SCROLLED: usize = 60;
/// Frames after which a chapter that never settles is given up on.
const MAX_FRAMES: usize = 100_000;
const MIB: usize = 1 << 20;

/// Counts the memory in use, which every platform reports differently.
struct Counted;

static IN_USE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is passed on unchanged to the system's allocator.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = IN_USE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(now, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        IN_USE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counted = Counted;

/// Repeat what `add` writes for 0, 1, 2 and so on, up to `size` bytes.
fn fill(size: usize, mut add: impl FnMut(usize, &mut String)) -> String {
    let mut html = String::new();
    for i in 0.. {
        if html.len() >= size {
            break;
        }
        add(i, &mut html);
    }
    html
}

fn prose(i: usize, html: &mut String) {
    let _ = write!(html, "<p>Paragraph {i}. ");
    for word in 0..12 {
        let _ = write!(html, "The {} fox jumps over a lazy dog again. ", i + word);
    }
    html.push_str("</p>");
}

fn tagged(i: usize, html: &mut String) {
    html.push_str("<p>");
    for word in 0..16 {
        let _ = write!(
            html,
            "some <i>ital {i}</i> and <b>bold {word}</b> or <a href=\"#x\">link</a> "
        );
    }
    html.push_str("</p>");
}

fn verse(i: usize, html: &mut String) {
    html.push_str("<p>");
    for line in 0..30 {
        let _ = write!(html, "A line of verse, number {i} {line}<br/>");
    }
    html.push_str("</p>");
}

fn letter(i: usize) -> char {
    char::from(b'a' + (i % 26) as u8)
}

fn repeat(count: usize, mut add: impl FnMut(usize, &mut String)) -> String {
    let mut html = String::new();
    (0..count).for_each(|i| add(i, &mut html));
    html
}

fn chapter(case: &str) -> Option<String> {
    Some(match case {
        "prose-4mb" => fill(4 * MIB, prose),
        "prose-8mb" => fill(8 * MIB, prose),
        "tagged-8mb" => fill(8 * MIB, tagged),
        "verse-8mb" => fill(8 * MIB, verse),
        "letters" => repeat(1_000_000, |i, html| {
            let _ = write!(html, "<p>{}", letter(i));
        }),
        "fragments" => repeat(850_000, |i, html| {
            let _ = write!(html, "<i>{} </i>b ", letter(i));
        }),
        "breaks" => repeat(850_000, |i, html| {
            let _ = write!(html, "{}<br>", letter(i));
        }),
        "list" => {
            let items = repeat(1_000_000, |i, html| {
                let _ = write!(html, "<li>{i}");
            });
            format!("<ol>{items}</ol>")
        }
        "table" => {
            let rows = repeat(100_000, |i, html| {
                let _ = write!(html, "<tr><td>{i}<td>entry {i}<td>page {}</tr>", i / 7);
            });
            format!("<table>{rows}</table>")
        }
        "quote" => {
            let inner = repeat(500_000, |i, html| {
                let _ = write!(html, "<p>{i}</p>");
            });
            format!("<blockquote>{inner}</blockquote>")
        }
        "one-row" => {
            let cells = repeat(700_000, |i, html| {
                let _ = write!(html, "<td>{}", letter(i));
            });
            format!("<table><tr>{cells}</table>")
        }
        "one-word" => "x".repeat(8 * MIB),
        "nested" => {
            let inner = repeat(500_000, |i, html| {
                let _ = write!(html, "<p>{i}</p>");
            });
            format!("{}{inner}", "<ul><li><blockquote>".repeat(7))
        }
        _ => return None,
    })
}

const CASES: [&str; 13] = [
    "prose-4mb",
    "prose-8mb",
    "tagged-8mb",
    "verse-8mb",
    "letters",
    "fragments",
    "breaks",
    "list",
    "table",
    "quote",
    "one-row",
    "one-word",
    "nested",
];

fn write_epub(path: &Path, chapter: &str) -> std::io::Result<()> {
    let html = format!("<html><body>{chapter}</body></html>");
    let files = [
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        ),
        (
            "content.opf",
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Generated</dc:title><dc:identifier id="uid">generated</dc:identifier></metadata><manifest><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
        ),
        ("c1.xhtml", &html),
    ];
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path)?);
    for (name, text) in files {
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(text.as_bytes())?;
    }
    zip.finish()?;
    Ok(())
}

struct Run {
    ctx: Context,
    app: ReaderApp,
    frames: usize,
}

impl Run {
    /// Draw a frame, scrolled by `wheel` points. Returns how long it took and
    /// whether the app wants another straight away.
    fn frame(&mut self, wheel: f32) -> (Duration, bool) {
        self.frames += 1;
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, WINDOW)),
            time: Some(self.frames as f64 / 60.0),
            ..Default::default()
        };
        // egui draws again after any event, so there are none otherwise.
        if wheel != 0.0 {
            let middle = (WINDOW / 2.0).to_pos2();
            input.events.push(Event::PointerMoved(middle));
            input.events.push(Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -wheel),
                phase: TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: Modifiers::NONE,
            });
        }
        let started = Instant::now();
        let mut output = self.ctx.run_ui(input, |ui| self.app.draw_frame(ui));
        let shapes = std::mem::take(&mut output.shapes);
        let primitives = self.ctx.tessellate(shapes, output.pixels_per_point);
        std::hint::black_box(primitives);
        let took = started.elapsed();
        output.textures_delta.clear();
        let again = output
            .viewport_output
            .values()
            .any(|viewport| viewport.repaint_delay.is_zero());
        (took, again)
    }

    /// The mean and the longest of a few frames spent scrolling.
    fn scroll(&mut self) -> String {
        let times: Vec<Duration> = (0..SCROLLED).map(|_| self.frame(300.0).0).collect();
        let mean = times.iter().sum::<Duration>() / SCROLLED as u32;
        let longest = times.iter().max().copied().unwrap_or_default();
        format!("{:.1}/{:.1}", millis(mean), millis(longest))
    }
}

fn millis(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

fn measure(folder: &Path, case: &str) -> Result<(), String> {
    let html = chapter(case).ok_or_else(|| format!("unknown case: {case}"))?;
    let path = folder.join(format!("{case}.epub"));
    write_epub(&path, &html).map_err(|e| e.to_string())?;
    drop(html);

    let ctx = Context::default();
    let app = ReaderApp::from_state(&ctx, State::load_from_folder(folder), None);
    let frames = 0;
    let mut run = Run { ctx, app, frames };
    // Fonts and the title bar's icon.
    for _ in 0..3 {
        run.frame(0.0);
    }
    run.app.try_open_book(path, &run.ctx)?;
    let started = Instant::now();
    run.app.load_chapter();
    let load = started.elapsed();

    let before = IN_USE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let started = Instant::now();
    let (first, _) = run.frame(0.0);
    let early = run.scroll();
    let mut longest = Duration::ZERO;
    let mut settled = false;
    while !settled && run.frames < MAX_FRAMES {
        let (took, again) = run.frame(0.0);
        longest = longest.max(took);
        settled = !again;
    }
    let settle = started.elapsed();
    let frames = run.frames;
    let steady = run.scroll();
    let in_use = IN_USE.load(Ordering::Relaxed);
    let peak = PEAK.load(Ordering::Relaxed);
    let mib = |bytes: usize| bytes as f64 / MIB as f64;
    println!(
        "| {case} | {:.0} | {:.1} | {early} | {:.1} s, {frames} | {:.1} | {steady} | {:.0} | {:.1} | {:.1} |",
        millis(load),
        millis(first),
        settle.as_secs_f64(),
        millis(longest),
        mib(before),
        mib(peak.saturating_sub(before)),
        mib(in_use.saturating_sub(before)),
    );
    Ok(())
}

fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let folder = PathBuf::from(
        args.next()
            .ok_or("usage: measure_pages <folder> [case]...")?,
    );
    let chosen: Vec<String> = args.map(|arg| arg.to_string_lossy().into_owned()).collect();
    let cases = if chosen.is_empty() {
        CASES.map(str::to_owned).to_vec()
    } else {
        chosen
    };
    println!("Times in ms as mean/longest, memory in MiB.");
    println!(
        "| Case | Load | First frame | Scrolling at first | Settled after, frames | Longest \
         while settling | Scrolling once settled | Book in memory | Peak above that | Kept above that |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|");
    cases.iter().try_for_each(|case| measure(&folder, case))
}

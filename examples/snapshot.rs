//! Draws the real interface with no window and no graphics card, and saves it
//! as a PNG. For checking layout by eye and making the README screenshots.
//!
//! `cargo run --example snapshot -- --out home.png --config-dir some/folder`
//!
//! Differences from the real window: characters missing from Geist show as
//! boxes, because the installed fonts eframe falls back to are not loaded, and
//! the shader's dithering (less than one colour level) is left out.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use egui::epaint::{ImageDelta, Primitive, Vertex};
use egui::{
    Color32, ColorImage, Context, Event, ImageData, Key, Mesh, Modifiers, Pos2, RawInput, Rect,
    TextureFilter, TextureId, TextureOptions, Vec2, ViewportId,
};
use epub_reader::state::{State, Typeface};
use epub_reader::theme;
use epub_reader::ui::ReaderApp;
use image::{ImageFormat, Rgb, RgbImage};

const USAGE: &str = "usage: snapshot --out <file.png> --config-dir <dir> \
[--size <W>x<H>] [--scale <pixels per point>] [--book <file>] [--typeface sans|serif] \
[--screen home|reader|about] [--contents] [--settings] [--chapter <n>] \
[--scroll <0..1>] [--link <href>] [--frames <n>] [--settle] [--tab <times>]";

/// Longest side of the picture, and of any texture, in pixels.
const MAX_SIDE: usize = 8192;
/// Seconds between frames: long enough for fades to finish within a few.
const FRAME_TIME: f64 = 0.1;
/// Most further frames drawn while waiting for the app to come to rest.
const MAX_SETTLE_FRAMES: usize = 10_000;

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    Home,
    Reader,
    About,
}

struct Options {
    out: PathBuf,
    config_dir: PathBuf,
    /// Window size in points, before the app's own UI scale.
    size: Vec2,
    scale: f32,
    book: Option<PathBuf>,
    typeface: Option<Typeface>,
    screen: Screen,
    contents: bool,
    settings: bool,
    chapter: Option<usize>,
    scroll: Option<f32>,
    /// A link to another place in the book, followed before drawing.
    link: Option<String>,
    frames: usize,
    /// Whether to go on until the app asks for no more frames, such as when it
    /// has measured a long chapter.
    settle: bool,
    /// How many times to press Tab, once the frames above are drawn.
    tabs: usize,
}

fn main() -> ExitCode {
    // `args_os`, because a file name need not be valid Unicode.
    match parse_options(std::env::args_os().skip(1)).and_then(|options| run(&options)) {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn parse_options(mut args: impl Iterator<Item = OsString>) -> Result<Options, String> {
    let mut out = None;
    let mut config_dir = None;
    let mut size = Vec2::new(1100.0, 760.0);
    let mut scale = 1.0;
    let mut book = None;
    let mut typeface = None;
    let mut screen = None;
    let mut contents = false;
    let mut settings = false;
    let mut chapter = None;
    let mut scroll = None;
    let mut link = None;
    let mut frames = 6;
    let mut settle = false;
    let mut tabs = 0;

    while let Some(arg) = args.next() {
        let name = arg.to_string_lossy().into_owned();
        match name.as_str() {
            "--contents" => {
                contents = true;
                continue;
            }
            "--settings" => {
                settings = true;
                continue;
            }
            "--settle" => {
                settle = true;
                continue;
            }
            "--out" | "--config-dir" | "--size" | "--scale" | "--book" | "--typeface"
            | "--screen" | "--chapter" | "--scroll" | "--link" | "--frames" | "--tab" => {}
            _ => return Err(format!("unknown option: {name}\n{USAGE}")),
        }
        let value = args
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("{name} needs a value\n{USAGE}"))?;
        let text = value.to_string_lossy().into_owned();
        let invalid = || format!("invalid value for {name}: {text}\n{USAGE}");
        match name.as_str() {
            "--out" => out = Some(PathBuf::from(value)),
            "--config-dir" => config_dir = Some(PathBuf::from(value)),
            "--book" => book = Some(PathBuf::from(value)),
            "--size" => size = parse_size(&text).ok_or_else(invalid)?,
            "--scale" => {
                scale = text
                    .parse()
                    .ok()
                    .filter(|scale| (0.25..=8.0).contains(scale))
                    .ok_or_else(invalid)?;
            }
            "--typeface" => {
                typeface = Some(match text.as_str() {
                    "sans" => Typeface::Sans,
                    "serif" => Typeface::Serif,
                    _ => return Err(invalid()),
                });
            }
            "--screen" => {
                screen = Some(match text.as_str() {
                    "home" => Screen::Home,
                    "reader" => Screen::Reader,
                    "about" => Screen::About,
                    _ => return Err(invalid()),
                });
            }
            "--chapter" => chapter = Some(text.parse().map_err(|_| invalid())?),
            "--scroll" => {
                scroll = Some(
                    text.parse()
                        .ok()
                        .filter(|fraction| (0.0..=1.0).contains(fraction))
                        .ok_or_else(invalid)?,
                );
            }
            "--link" => link = Some(text),
            "--tab" => {
                tabs = text
                    .parse()
                    .ok()
                    .filter(|tabs| *tabs <= 1000)
                    .ok_or_else(invalid)?;
            }
            _ => {
                frames = text
                    .parse()
                    .ok()
                    .filter(|frames| (1..=1000).contains(frames))
                    .ok_or_else(invalid)?;
            }
        }
    }

    let screen = screen.unwrap_or(if book.is_some() {
        Screen::Reader
    } else {
        Screen::Home
    });
    if screen == Screen::Reader && book.is_none() {
        return Err(format!("the reader screen needs --book\n{USAGE}"));
    }
    let needs_reader = contents || chapter.is_some() || scroll.is_some() || link.is_some();
    if screen != Screen::Reader && needs_reader {
        return Err(format!(
            "--contents, --chapter, --scroll and --link need the reader screen\n{USAGE}"
        ));
    }
    Ok(Options {
        out: out.ok_or_else(|| format!("--out is required\n{USAGE}"))?,
        config_dir: config_dir.ok_or_else(|| format!("--config-dir is required\n{USAGE}"))?,
        size,
        scale,
        book,
        typeface,
        screen,
        contents,
        settings,
        chapter,
        scroll,
        link,
        frames,
        settle,
        tabs,
    })
}

fn parse_size(text: &str) -> Option<Vec2> {
    let (width, height) = text.split_once('x')?;
    let side = |text: &str| {
        let side: u16 = text.parse().ok()?;
        (side > 0).then_some(f32::from(side))
    };
    Some(Vec2::new(side(width)?, side(height)?))
}

fn run(options: &Options) -> Result<String, String> {
    // SAFETY: no other thread has been started yet.
    unsafe { std::env::set_var("EPUB_READER_CONFIG_DIR", &options.config_dir) };

    let pixels = (options.size * options.scale).round();
    if pixels.min_elem() < 1.0 || pixels.max_elem() > MAX_SIDE as f32 {
        return Err(format!(
            "the picture must be from 1 to {MAX_SIDE} pixels on each side"
        ));
    }

    let ctx = Context::default();
    let mut app = ReaderApp::from_state(&ctx, State::load(), None);
    prepare(&mut app, &ctx, options)?;

    let mut canvas = Canvas::new(pixels.x as u32, pixels.y as u32);
    // One press each frame, then two frames for any scrolling.
    let frames = options.frames + options.tabs + if options.tabs > 0 { 2 } else { 0 };
    for frame in 1.. {
        let mut output = ctx.run_ui(input(&ctx, options, frame), |ui| app.draw_frame(ui));
        for (id, deltas) in output.textures_delta.set.drain() {
            for delta in deltas {
                canvas.update_texture(id, &delta);
            }
        }
        let wants_more = output
            .viewport_output
            .values()
            .any(|viewport| viewport.repaint_delay.is_zero());
        let is_last = frame >= frames
            && !(options.settle && wants_more && frame < frames + MAX_SETTLE_FRAMES);
        if is_last {
            let shapes = std::mem::take(&mut output.shapes);
            for primitive in ctx.tessellate(shapes, output.pixels_per_point) {
                if let Primitive::Mesh(mesh) = &primitive.primitive {
                    canvas.draw_mesh(mesh, primitive.clip_rect, output.pixels_per_point);
                }
            }
        }
        // Textures are freed only once the frame that may use them is drawn.
        for id in output.textures_delta.free.drain() {
            canvas.textures.remove(&id);
        }
        if is_last {
            break;
        }
    }

    canvas
        .image
        .save_with_format(&options.out, ImageFormat::Png)
        .map_err(|e| format!("could not write {}: {e}", options.out.display()))?;
    Ok(format!(
        "wrote {} ({}x{} pixels)",
        options.out.display(),
        canvas.image.width(),
        canvas.image.height()
    ))
}

/// Put the app in the state the options ask for.
fn prepare(app: &mut ReaderApp, ctx: &Context, options: &Options) -> Result<(), String> {
    if let Some(book) = &options.book {
        app.try_open_book(book.clone(), ctx)
            .map_err(|e| format!("could not open {}: {e}", book.display()))?;
    }
    if let Some(typeface) = options.typeface {
        app.state.typeface = typeface;
    }
    match options.screen {
        Screen::Home => app.show_home(),
        Screen::About => app.show_about(),
        Screen::Reader => {
            app.set_contents_open(options.contents);
        }
    }
    if let Some(chapter) = options.chapter
        && !app.show_chapter(chapter)
    {
        return Err(format!("the book has no chapter {chapter}"));
    }
    if let Some(fraction) = options.scroll {
        app.scroll_to_fraction(fraction);
    }
    if let Some(link) = &options.link
        && !app.follow_link(link)
    {
        return Err(format!("the book has no chapter for {link}"));
    }
    app.set_settings_open(options.settings);
    Ok(())
}

fn input(ctx: &Context, options: &Options, frame: usize) -> RawInput {
    let mut input = RawInput {
        // The app's UI scale makes points larger, so fewer of them fit.
        screen_rect: Some(Rect::from_min_size(
            Pos2::ZERO,
            options.size / ctx.zoom_factor(),
        )),
        max_texture_side: Some(MAX_SIDE),
        time: Some(frame as f64 * FRAME_TIME),
        ..Default::default()
    };
    if frame > options.frames && frame <= options.frames + options.tabs {
        input.events.push(Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
    }
    input
        .viewports
        .entry(ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = Some(options.scale);
    input
}

/// Fixed-point steps per pixel. Whole-number positions let neighbouring
/// triangles agree exactly on which of them owns a pixel on their shared edge.
const SUBPIXELS: f32 = 256.0;

/// A software stand-in for egui's OpenGL painter.
struct Canvas {
    image: RgbImage,
    textures: HashMap<TextureId, (ColorImage, TextureOptions)>,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Self {
        let [r, g, b, _] = theme::BLACK.to_array();
        Self {
            image: RgbImage::from_pixel(width, height, Rgb([r, g, b])),
            textures: HashMap::new(),
        }
    }

    fn update_texture(&mut self, id: TextureId, delta: &ImageDelta) {
        let ImageData::Color(patch) = &delta.image;
        let Some([left, top]) = delta.pos else {
            self.textures
                .insert(id, (patch.as_ref().clone(), delta.options));
            return;
        };
        let Some((texture, options)) = self.textures.get_mut(&id) else {
            return;
        };
        *options = delta.options;
        let [width, height] = texture.size;
        for y in 0..patch.height().min(height.saturating_sub(top)) {
            for x in 0..patch.width().min(width.saturating_sub(left)) {
                texture[(left + x, top + y)] = patch[(x, y)];
            }
        }
    }

    fn draw_mesh(&mut self, mesh: &Mesh, clip: Rect, pixels_per_point: f32) {
        let Some((texture, options)) = self.textures.get(&mesh.texture_id) else {
            return;
        };
        if texture.pixels.is_empty() || texture.pixels.len() != texture.size[0] * texture.size[1] {
            return;
        }
        let (width, height) = self.image.dimensions();
        // Rounded like the painter's scissor rectangle.
        let edge = |points: f32, max: u32| {
            ((points * pixels_per_point).round() as i64).clamp(0, i64::from(max))
        };
        let clip = [
            edge(clip.min.x, width),
            edge(clip.min.y, height),
            edge(clip.max.x, width),
            edge(clip.max.y, height),
        ];
        for indices in mesh.indices.as_chunks::<3>().0 {
            let corner = |i: usize| mesh.vertices.get(indices[i] as usize);
            if let (Some(a), Some(b), Some(c)) = (corner(0), corner(1), corner(2)) {
                let triangle = [a, b, c];
                draw_triangle(
                    &mut self.image,
                    texture,
                    *options,
                    triangle,
                    clip,
                    pixels_per_point,
                );
            }
        }
    }
}

/// Draw one triangle inside `clip`, which is left, top, right and bottom in
/// pixels and lies within the image.
fn draw_triangle(
    image: &mut RgbImage,
    texture: &ColorImage,
    options: TextureOptions,
    mut corners: [&Vertex; 3],
    clip: [i64; 4],
    pixels_per_point: f32,
) {
    let fixed = |vertex: &Vertex| {
        let place = |points: f32| {
            let limit = 1e6 * SUBPIXELS;
            (points * pixels_per_point * SUBPIXELS)
                .round()
                .clamp(-limit, limit) as i64
        };
        [place(vertex.pos.x), place(vertex.pos.y)]
    };
    if corners.iter().any(|v| !v.pos.is_finite()) {
        return;
    }
    let mut area = edge_function(fixed(corners[0]), fixed(corners[1]), fixed(corners[2]));
    if area == 0 {
        return;
    }
    // egui uses both winding orders; settle on one.
    if area < 0 {
        corners.swap(1, 2);
        area = -area;
    }
    let points = corners.map(fixed);
    // For each corner, the edge opposite it. A pixel centred exactly on an
    // edge belongs to the triangle only if that is a top or left edge.
    let edges = [
        (points[1], points[2]),
        (points[2], points[0]),
        (points[0], points[1]),
    ];
    let bias = edges.map(|(from, to)| {
        let top_left = to[1] < from[1] || (to[1] == from[1] && to[0] > from[0]);
        if top_left { 0 } else { -1 }
    });

    let step = SUBPIXELS as i64;
    let low = |axis: usize| points.iter().map(|p| p[axis]).min().unwrap_or(0);
    let high = |axis: usize| points.iter().map(|p| p[axis]).max().unwrap_or(0);
    let columns = low(0).div_euclid(step).max(clip[0])..(high(0).div_euclid(step) + 1).min(clip[2]);
    let rows = low(1).div_euclid(step).max(clip[1])..(high(1).div_euclid(step) + 1).min(clip[3]);
    let colours = corners.map(|v| v.color.to_array().map(f32::from));

    for y in rows {
        for x in columns.clone() {
            let centre = [x * step + step / 2, y * step + step / 2];
            let inside = edges.map(|(from, to)| edge_function(from, to, centre));
            if (0..3).any(|i| inside[i] + bias[i] < 0) {
                continue;
            }
            let weights = inside.map(|w| (w as f64 / area as f64) as f32);
            let mix = |values: [f32; 3]| -> f32 {
                values
                    .iter()
                    .zip(weights)
                    .map(|(v, weight)| v * weight)
                    .sum()
            };
            let texel = sample(
                texture,
                options,
                mix(corners.map(|v| v.uv.x)),
                mix(corners.map(|v| v.uv.y)),
            );
            // Like egui's shader: multiply and blend the stored values as they
            // are, with alpha already multiplied in. Glyph alpha has its
            // contrast curve applied before it reaches the texture.
            let source: [f32; 4] =
                std::array::from_fn(|i| mix(colours.map(|colour| colour[i])) * texel[i] / 255.0);
            let keep = 1.0 - source[3] / 255.0;
            let pixel = image.get_pixel_mut(x as u32, y as u32);
            for (channel, colour) in pixel.0.iter_mut().zip(source) {
                // The cast also limits the result to 0 to 255.
                *channel = (colour + f32::from(*channel) * keep).round() as u8;
            }
        }
    }
}

/// Twice the signed area of a triangle: positive when `p` is on the inner
/// side of the edge.
fn edge_function(from: [i64; 2], to: [i64; 2], p: [i64; 2]) -> i64 {
    (to[0] - from[0]) * (p[1] - from[1]) - (to[1] - from[1]) * (p[0] - from[0])
}

/// The texture's colour at a position from 0 to 1 on each axis. The texture
/// must not be empty.
fn sample(texture: &ColorImage, options: TextureOptions, u: f32, v: f32) -> [f32; 4] {
    let [width, height] = texture.size;
    let texel = |x: f32, y: f32| {
        // The casts turn negative numbers into zero.
        let colour: Color32 = texture[((x as usize).min(width - 1), (y as usize).min(height - 1))];
        colour.to_array().map(f32::from)
    };
    let (x, y) = (u * width as f32, v * height as f32);
    if options.magnification == TextureFilter::Nearest {
        return texel(x, y);
    }
    let (x, y) = (x - 0.5, y - 0.5);
    let (left, top) = (x.floor(), y.floor());
    let (right_share, bottom_share) = (x - left, y - top);
    let upper = [texel(left, top), texel(left + 1.0, top)];
    let lower = [texel(left, top + 1.0), texel(left + 1.0, top + 1.0)];
    std::array::from_fn(|i| {
        let across = |row: &[[f32; 4]; 2]| row[0][i] + (row[1][i] - row[0][i]) * right_share;
        across(&upper) + (across(&lower) - across(&upper)) * bottom_share
    })
}

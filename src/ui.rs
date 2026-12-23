//! Screens and widgets, styled with the project visual system: dark only,
//! solid black, square corners, one beak accent.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Cursor;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::emath::GuiRounding as _;
use egui::{
    Align, Align2, Color32, ColorImage, Context, CornerRadius, FontFamily, FontId, Frame, Id,
    Image, Key, Layout, Margin, Order, PointerButton, Pos2, Rangef, Rect, Response, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, UiBuilder, Vec2,
    ViewportCommand, scroll_area::ScrollBarVisibility,
};

use crate::book::{Book, COVER_KEY, PictureError, TocNode};
use crate::render::{
    Align as HtmlAlign, Block, Inline, Seams, SpanStyle, parse_blocks, split_large,
};
use crate::state::{Position, State, Typeface};
use crate::theme;

const WINDOW_ICON: &[u8] = include_bytes!("../assets/icon-256.png");
const BAR_HEIGHT: f32 = 48.0;
/// The title bar's icon, in points.
const ICON_SIZE: f32 = 22.0;
/// Below this width the title bar drops its icon and gaps to make room.
const COMPACT_BAR_WIDTH: f32 = 400.0;
/// Below this width it drops the open button too (Ctrl+O still works).
const OPEN_BUTTON_WIDTH: f32 = 224.0;
const TOC_WIDTH: f32 = 190.0;
/// With less room than this beside the contents, they cover the page instead.
const MIN_PAGE_WIDTH: f32 = 280.0;
/// How close to the window edge the pointer must be to resize the window.
const RESIZE_MARGIN: i8 = 5;
/// Book images are scaled down to these limits before upload.
const MAX_IMAGE_WIDTH: u32 = 1600;
const MAX_IMAGE_SIDE: u32 = 8192;
/// Book images wider or taller than this are refused.
const MAX_SOURCE_SIDE: u32 = 16_384;
/// Most memory one image may take while it is decoded.
const MAX_DECODE_BYTES: u64 = 128 << 20;
/// Room for a decoder's own needs, on top of the pixels.
const DECODE_OVERHEAD: u64 = 8 << 20;
/// How much of a picture is read to find its size. The rest is read only if
/// this is not enough.
const IMAGE_START_BYTES: usize = 64 << 10;
/// Once a frame has read this much of the book's pictures, others wait for the
/// next frame.
const FRAME_READ_BYTES: u64 = 256 << 20;
/// Once a frame has decoded this much, other images wait for the next frame.
const FRAME_DECODE_BYTES: u64 = 128 << 20;
/// Seconds before a picture that the disk failed to read is tried again.
const RETRY_SECONDS: f64 = 2.0;
/// Most memory for the textures of a chapter's images.
const MAX_TEXTURE_BYTES: u64 = 256 << 20;
/// Lists, quotes, tables and contents entries nested deeper are not drawn.
const MAX_DEPTH: usize = 32;
/// Longest contents label shown, in characters.
const MAX_TOC_LABEL: usize = 300;
/// Longest link destination shown, in characters. A host name always fits.
const MAX_LINK_LABEL: usize = 300;
/// Longest link passed to the operating system, in bytes.
const MAX_LINK_BYTES: usize = 2048;
/// Space above the first line of a chapter.
const CHAPTER_TOP: f32 = 32.0;
/// Space below the last one.
const CHAPTER_END: f32 = 64.0;
/// Space left above the place a link leads to.
const ANCHOR_MARGIN: f32 = 10.0;
/// Most places kept to go back to after following links.
const MAX_HISTORY: usize = 16;
/// Once drawing the page has taken this long, the blocks off screen that have
/// yet to be measured wait for the next frame. This leaves more than half of a
/// frame at 60 Hz for the rest.
const MEASURE_TIME: Duration = Duration::from_millis(6);
/// Scrolling further than this many screens at once goes by the estimated
/// heights, rather than measuring everything on the way.
const MAX_WALK: f32 = 2.0;
/// Most memory for the parsed chapters kept besides the one being read.
const MAX_CHAPTER_BYTES: usize = 64 << 20;

pub struct ReaderApp {
    pub state: State,
    screen: Screen,
    error: Option<String>,
    pending_path: Option<PathBuf>,
    /// Images of the chapter on screen, and the sidebar cover.
    textures: HashMap<String, BookImage>,
    failed_reads: FailedReads,
    blocks: HashMap<usize, Chapter>,
    /// How many blocks off screen to measure in a frame, instead of going by
    /// the time taken. For tests, which must not depend on the machine's speed.
    measure_limit: Option<usize>,
    icon: Option<TextureHandle>,
    settings_open: bool,
}

/// Which block of a chapter has each id that links can point at, in it or as
/// itself.
type Anchors = HashMap<Arc<str>, usize>;

/// A parsed chapter, ready to draw.
struct Chapter {
    blocks: Arc<Vec<Block>>,
    anchors: Arc<Anchors>,
    /// About how much memory it takes.
    bytes: usize,
    /// Number of the frame that last drew it.
    last_drawn: u64,
}

impl Chapter {
    fn parse(html: &str) -> Self {
        let blocks = split_large(parse_blocks(html), column_weights);
        let mut anchors = Anchors::new();
        for (i, block) in blocks.iter().enumerate() {
            find_anchors(block, i, &mut anchors);
        }
        Self {
            bytes: blocks.iter().map(memory_used).sum(),
            blocks: Arc::new(blocks),
            anchors: Arc::new(anchors),
            last_drawn: 0,
        }
    }
}

/// What is known about an image the book names.
enum BookImage {
    /// Missing, damaged or over the limits.
    Refused,
    /// Stored in the book under this other name.
    Alias(String),
    Known {
        /// Size of the texture, whether or not it is loaded.
        size: [u32; 2],
        texture: BookTexture,
    },
}

enum BookTexture {
    NotLoaded,
    /// The size could be read but the picture could not.
    Damaged,
    Loaded {
        handle: TextureHandle,
        /// Number of the frame that last drew it.
        last_drawn: u64,
    },
}

/// Reads of the open book's pictures that failed for a reason that may pass,
/// by egui's clock. Each can hold up the frame for as long as the system takes
/// to give up on the disk.
#[derive(Default)]
struct FailedReads {
    /// When each picture failed.
    pictures: HashMap<String, f64>,
    /// When the file itself could not be reached.
    file: Option<f64>,
    /// Number of the last frame in which a read failed.
    frame: Option<u64>,
}

impl FailedReads {
    /// Whether a picture may be read now. If not, asks for a frame when it may.
    fn allow(&self, ctx: &Context, key: &str) -> bool {
        let now = ctx.input(|i| i.time);
        let failures = self.pictures.get(key).copied().into_iter().chain(self.file);
        let wait = failures.fold(0.0, |wait: f64, failed| {
            wait.max(failed + RETRY_SECONDS - now)
        });
        if wait > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f64(wait));
            return false;
        }
        // One failure in a frame is enough, and then it is another one's turn.
        if self.frame == Some(ctx.cumulative_frame_nr()) {
            ctx.request_repaint();
            return false;
        }
        true
    }

    fn note(&mut self, ctx: &Context, key: &str, error: PictureError) {
        let now = ctx.input(|i| i.time);
        match error {
            PictureError::Refused => return,
            PictureError::Unreadable => {
                self.pictures.insert(key.to_owned(), now);
            }
            PictureError::FileGone => self.file = Some(now),
        }
        self.frame = Some(ctx.cumulative_frame_nr());
        ctx.request_repaint_after(Duration::from_secs_f64(RETRY_SECONDS));
    }
}

/// Running totals for one drawing of a chapter.
#[derive(Default)]
struct DrawTally {
    /// Blocks laid out so far, counting those inside others.
    blocks: usize,
    /// Set when an image's size had to wait for another frame, so that the
    /// height of the block it is in is not final.
    waiting: bool,
    /// Set while measuring blocks that may never be looked at, which is no
    /// reason to read their images.
    is_ahead: bool,
    /// Tables drawn so far in the same `Ui`, to give each its own id.
    tables: usize,
    /// Memory used by the images decoded so far.
    decoded: u64,
    /// Bytes of pictures read from the book's file so far.
    read: u64,
    /// The book's asset keys by file name, once an image has needed them.
    names: Option<HashMap<String, String>>,
    /// Where each id that links can point at was drawn, from the window's top.
    anchors: HashMap<Arc<str>, f32>,
}

enum Screen {
    Home,
    Reader(Box<ReaderState>),
    About,
}

struct ReaderState {
    book: Book,
    chapter: usize,
    show_toc: bool,
    /// The place at the top of the view, counted in blocks: how many are above
    /// it and how much of the one there, over the number in the chapter. The
    /// same place has the same fraction at any window or text size.
    fraction: f32,
    restore: Option<f32>,
    /// The id to restore to instead, if the chapter turns out to have it.
    anchor: Option<String>,
    /// Where the blocks of the chapter are, once it has been drawn.
    page: Option<PageLayout>,
    /// Chapters and fractions that links were followed from, oldest first.
    history: Vec<(usize, f32)>,
    /// The contents entry being read, counting them in the order drawn.
    entry: Option<usize>,
    /// Taken from the book, so drawing can share it without copying the tree.
    toc: Arc<Vec<TocNode>>,
    /// The preferences the chapter was last laid out with.
    prefs: LayoutPrefs,
}

/// The reading preferences that change the height of a chapter.
#[derive(Clone, Copy, PartialEq)]
struct LayoutPrefs {
    font_size: f32,
    line_height: f32,
    column_width: f32,
    typeface: crate::state::Typeface,
}

impl LayoutPrefs {
    fn of(state: &State) -> Self {
        Self {
            font_size: state.font_size,
            line_height: state.line_height,
            column_width: state.column_width,
            typeface: state.typeface,
        }
    }
}

impl ReaderState {
    /// Keep the same place in the chapter when the layout preferences change.
    fn follow_preferences(&mut self, prefs: LayoutPrefs) {
        if self.prefs != prefs {
            self.prefs = prefs;
            self.restore.get_or_insert(self.fraction);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum BarAction {
    Home,
    Open,
    Contents,
    Bigger,
    Smaller,
    ToggleSettings { by_keyboard: bool },
}

struct BarOutput {
    actions: Vec<BarAction>,
    /// The settings button, so a click there can toggle instead of counting as "outside".
    settings_rect: Rect,
}

enum LinkAction {
    External(String),
    Internal(String),
}

impl ReaderApp {
    pub fn new(cc: &eframe::CreationContext<'_>, pending_path: Option<PathBuf>) -> Self {
        Self::from_state(&cc.egui_ctx, State::load(), pending_path)
    }

    /// Build the app without a window, for tests and the snapshot example.
    #[doc(hidden)]
    pub fn from_state(ctx: &Context, state: State, pending_path: Option<PathBuf>) -> Self {
        ctx.set_fonts(theme::font_definitions());
        // Dark only: a light system theme must not restyle anything.
        ctx.set_theme(egui::Theme::Dark);
        for egui_theme in [egui::Theme::Dark, egui::Theme::Light] {
            ctx.set_visuals_of(egui_theme, theme::visuals());
        }
        // We own the zoom shortcuts so the chosen UI scale is saved with the
        // rest of the settings.
        ctx.options_mut(|options| options.zoom_with_keyboard = false);

        ctx.set_zoom_factor(state.ui_scale);
        Self {
            state,
            screen: Screen::Home,
            error: None,
            pending_path,
            textures: HashMap::new(),
            failed_reads: FailedReads::default(),
            blocks: HashMap::new(),
            measure_limit: None,
            icon: None,
            settings_open: false,
        }
    }

    /// Keep the title bar's icon at exactly the pixels it is drawn with. It is
    /// shrunk here because the GPU's filtering smudges a large icon.
    fn size_icon(&mut self, ctx: &Context) {
        let pixels = (ICON_SIZE * ctx.pixels_per_point()).round() as u32;
        if let Some(icon) = &self.icon
            && icon.size()[0] == pixels as usize
        {
            return;
        }
        self.icon = image::load_from_memory(WINDOW_ICON).ok().map(|full| {
            let small = full.resize_exact(pixels, pixels, image::imageops::FilterType::Lanczos3);
            let image =
                ColorImage::from_rgba_unmultiplied([pixels as usize; 2], small.to_rgba8().as_raw());
            ctx.load_texture("app-icon", image, TextureOptions::LINEAR)
        });
    }

    fn open_book(&mut self, path: PathBuf, ctx: &Context) {
        // Keep the current book's place before anything replaces it.
        self.save_position();
        self.state.save();
        let path = absolute_path(path);
        match crate::book::open(&path) {
            Ok(mut book) => {
                let key = path.to_string_lossy().to_string();
                let saved = self.state.positions.get(&key).copied();
                self.state.note_recent(&key, &book.title);
                self.state.save();
                self.textures.clear();
                self.failed_reads = FailedReads::default();
                self.blocks.clear();
                self.error = None;
                let chapter = saved
                    .map(|p| p.chapter.min(book.chapters.len().saturating_sub(1)))
                    .unwrap_or(0);
                let fraction = sanitise_fraction(saved.map(|p| p.fraction).unwrap_or(0.0));
                let toc = Arc::new(std::mem::take(&mut book.toc));
                self.screen = Screen::Reader(Box::new(ReaderState {
                    chapter,
                    fraction,
                    restore: Some(fraction),
                    anchor: None,
                    book,
                    show_toc: false,
                    page: None,
                    history: Vec::new(),
                    entry: current_entry(&toc, chapter, 0.0, |_| None),
                    toc,
                    prefs: LayoutPrefs::of(&self.state),
                }));
            }
            // Stay on the current screen and report the problem there.
            Err(e) => self.error = Some(e.to_string()),
        }
        ctx.request_repaint();
    }

    fn save_position(&mut self) {
        if let Screen::Reader(r) = &self.screen {
            let key = r.book.path.to_string_lossy().to_string();
            self.state.positions.insert(
                key,
                Position {
                    chapter: r.chapter,
                    fraction: sanitise_fraction(r.fraction),
                },
            );
        }
    }

    fn go_home(&mut self) {
        self.save_position();
        self.state.save();
        self.error = None;
        self.screen = Screen::Home;
    }

    /// The home screen lists its own errors; other screens show them here,
    /// under the title bar.
    fn error_bar(&mut self, ui: &mut Ui) {
        let Some(message) = self.error.clone() else {
            return;
        };
        let mut dismiss = false;
        egui::Panel::top("open_error")
            .frame(
                Frame::NONE
                    .fill(theme::BLACK)
                    .inner_margin(Margin::symmetric(16, 8)),
            )
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(message)
                            .font(theme::label_font())
                            .color(theme::TEXT),
                    );
                    dismiss = link_button(ui, "Dismiss").clicked();
                });
            });
        if dismiss {
            self.error = None;
            ui.ctx().request_repaint();
        }
    }

    fn pick_file(&mut self, ctx: &Context) {
        let picked = rfd::FileDialog::new()
            .set_title("Open a book")
            .add_filter("Books", &["epub", "kepub", "mobi", "azw", "prc"])
            .pick_file();
        if let Some(path) = picked {
            self.open_book(path, ctx);
        }
    }

    /// The texture for an image that is on screen now, such as the cover.
    fn texture_for(&mut self, ctx: &Context, key: &str) -> Option<TextureHandle> {
        let mut tally = DrawTally::default();
        self.image_size(ctx, key, &mut tally)?;
        self.load_texture(ctx, key, &mut tally)
    }

    /// The size an image's texture has or would have, without decoding it.
    /// `None` means the image cannot be shown, or not this frame.
    fn image_size(&mut self, ctx: &Context, key: &str, tally: &mut DrawTally) -> Option<[u32; 2]> {
        if !self.textures.contains_key(key) {
            let image = self.read_image_size(ctx, key, tally)?;
            self.textures.insert(key.to_owned(), image);
        }
        let stored = match self.textures.get(key)? {
            BookImage::Known { size, .. } => return Some(*size),
            BookImage::Refused => return None,
            BookImage::Alias(stored) => stored.clone(),
        };
        // An alias always leads to one of the book's assets, never to another.
        self.image_size(ctx, &stored, tally)
    }

    /// Whether an image's size, or that it cannot be shown, has been found out.
    fn is_image_known(&self, key: &str) -> bool {
        match self.textures.get(key) {
            Some(BookImage::Alias(stored)) => self.textures.contains_key(stored),
            image => image.is_some(),
        }
    }

    /// `None` if the frame has read enough already, or the file cannot be read
    /// at the moment.
    fn read_image_size(
        &mut self,
        ctx: &Context,
        key: &str,
        tally: &mut DrawTally,
    ) -> Option<BookImage> {
        if !self.has_image(key) {
            // Share one entry between all the names that lead to the same asset.
            return Some(match self.asset_with_same_name(key, tally) {
                Some(stored) => BookImage::Alias(stored),
                None => BookImage::Refused,
            });
        }
        if tally.read >= FRAME_READ_BYTES {
            ctx.request_repaint();
            return None;
        }
        let mut size = None;
        for max in [IMAGE_START_BYTES, usize::MAX] {
            let bytes = match self.image_bytes(ctx, key, max, tally) {
                Ok(bytes) => bytes,
                Err(PictureError::Refused) => break,
                Err(_) => return None,
            };
            size = image_dimensions(&bytes);
            // A shorter one was read whole.
            if size.is_some() || bytes.len() < IMAGE_START_BYTES {
                break;
            }
        }
        let max_side = ctx.input(|i| i.max_texture_side);
        Some(match size {
            Some((width, height)) => BookImage::Known {
                size: texture_size(width, height, max_side).into(),
                texture: BookTexture::NotLoaded,
            },
            None => BookImage::Refused,
        })
    }

    /// Get an image's texture, decoding it if need be. `image_size` must have
    /// been asked first. `None` means damaged, no room, or not this frame.
    fn load_texture(
        &mut self,
        ctx: &Context,
        key: &str,
        tally: &mut DrawTally,
    ) -> Option<TextureHandle> {
        let key = match self.textures.get(key) {
            Some(BookImage::Alias(stored)) => Cow::Owned(stored.clone()),
            _ => Cow::Borrowed(key),
        };
        let key = key.as_ref();
        let frame = ctx.cumulative_frame_nr();
        let Some(BookImage::Known { size, texture }) = self.textures.get_mut(key) else {
            return None;
        };
        let size = *size;
        match texture {
            BookTexture::Loaded { handle, last_drawn } => {
                *last_drawn = frame;
                return Some(handle.clone());
            }
            BookTexture::Damaged => return None,
            BookTexture::NotLoaded => {}
        }
        if tally.decoded >= FRAME_DECODE_BYTES || tally.read >= FRAME_READ_BYTES {
            ctx.request_repaint();
            return None;
        }
        if key != COVER_KEY && !self.make_room(texture_bytes(size), frame) {
            return None;
        }
        let picture = match self.image_bytes(ctx, key, usize::MAX, tally) {
            Ok(bytes) => decode_image(&bytes, size, &mut tally.decoded),
            Err(PictureError::Refused) => None,
            Err(_) => return None,
        };
        let handle = picture.map(|picture| {
            // An embedded image's key can be megabytes long.
            let name = format!("book-{}", shorten(key, 80));
            ctx.load_texture(name, picture, TextureOptions::LINEAR)
        });
        let texture = match &handle {
            Some(handle) => BookTexture::Loaded {
                handle: handle.clone(),
                last_drawn: frame,
            },
            None => BookTexture::Damaged,
        };
        self.textures
            .insert(key.to_owned(), BookImage::Known { size, texture });
        handle
    }

    /// Free textures not drawn this frame, longest unused first, until `bytes`
    /// more fit in the budget. Frees nothing if that would not be enough.
    fn make_room(&mut self, bytes: u64, frame: u64) -> bool {
        let mut used = bytes;
        let mut unused = Vec::new();
        for (key, image) in &self.textures {
            if let BookImage::Known { size, texture } = image
                && let BookTexture::Loaded { last_drawn, .. } = texture
                && key != COVER_KEY
            {
                used += texture_bytes(*size);
                if *last_drawn < frame {
                    unused.push((*last_drawn, texture_bytes(*size), key.clone()));
                }
            }
        }
        let freeable: u64 = unused.iter().map(|(_, bytes, _)| bytes).sum();
        if used - freeable > MAX_TEXTURE_BYTES {
            return false;
        }
        unused.sort_unstable();
        for (_, bytes, key) in unused {
            if used <= MAX_TEXTURE_BYTES {
                break;
            }
            if let Some(BookImage::Known { texture, .. }) = self.textures.get_mut(&key) {
                *texture = BookTexture::NotLoaded;
                used -= bytes;
            }
        }
        true
    }

    /// Whether an image key holds the file itself or is the exact name of one
    /// of the book's assets.
    fn has_image(&self, key: &str) -> bool {
        key.starts_with("data:")
            || matches!(&self.screen, Screen::Reader(reader)
                if reader.book.assets.contains_key(key))
    }

    /// The file behind an image key, or at least its first `max` bytes. Any error
    /// but `Refused` may pass, and is not looked into again for a while.
    fn image_bytes(
        &mut self,
        ctx: &Context,
        key: &str,
        max: usize,
        tally: &mut DrawTally,
    ) -> Result<Arc<[u8]>, PictureError> {
        if let Some(rest) = key.strip_prefix("data:") {
            use base64::{Engine, engine::general_purpose::STANDARD};
            let bytes = rest
                .split_once(',')
                .and_then(|(_, b64)| STANDARD.decode(b64.trim()).ok());
            return bytes.map(Arc::from).ok_or(PictureError::Refused);
        }
        let Screen::Reader(reader) = &self.screen else {
            return Err(PictureError::Refused);
        };
        let assets = &reader.book.assets;
        if let Some(bytes) = assets.cached(key) {
            return Ok(bytes);
        }
        if !self.failed_reads.allow(ctx, key) {
            return Err(PictureError::Unreadable);
        }
        let result = assets.read(key, max, &mut tally.read);
        if let Err(error) = result {
            self.failed_reads.note(ctx, key, error);
        }
        result
    }

    /// Key of an asset with the same file name in some other folder.
    fn asset_with_same_name(&self, key: &str, tally: &mut DrawTally) -> Option<String> {
        let Screen::Reader(reader) = &self.screen else {
            return None;
        };
        let file_name = |path: &str| path.rsplit('/').next().unwrap_or(path).to_owned();
        let names = tally.names.get_or_insert_with(|| {
            let mut keys: Vec<&String> = reader.book.assets.keys().collect();
            // In reverse, so that the first of several equal names is kept.
            keys.sort_unstable_by(|a, b| b.cmp(a));
            keys.into_iter()
                .map(|key| (file_name(key), key.clone()))
                .collect()
        });
        names.get(&file_name(key)).cloned()
    }

    /// Show another chapter from its top, remembering the place being left.
    fn change_chapter(&mut self, chapter: usize) {
        self.save_position();
        if let Screen::Reader(reader) = &mut self.screen {
            reader.fraction = 0.0;
            reader.restore = Some(0.0);
            reader.anchor = None;
            if reader.chapter != chapter {
                reader.chapter = chapter;
                reader.page = None;
                reader.entry = current_entry(&reader.toc, chapter, 0.0, |_| None);
                // Free the old chapter's images; the sidebar still needs the cover.
                self.textures.retain(|key, _| key == COVER_KEY);
            }
        }
    }

    /// Show the place in a chapter that has this id, or the chapter's top if
    /// there is none.
    fn go_to(&mut self, chapter: usize, anchor: Option<String>) {
        self.change_chapter(chapter);
        if let Screen::Reader(reader) = &mut self.screen {
            reader.anchor = anchor;
        }
    }

    /// A chapter of the open book, parsed if it has not been kept. Others make
    /// room for it, longest unused first.
    fn chapter(&mut self, index: usize, frame: u64) -> (Arc<Vec<Block>>, Arc<Anchors>) {
        if !self.blocks.contains_key(&index) {
            let html = match &self.screen {
                Screen::Reader(reader) => reader.book.chapters.get(index).map(|c| c.html.as_str()),
                _ => None,
            };
            let chapter = Chapter::parse(html.unwrap_or_default());
            let mut others: Vec<_> = self
                .blocks
                .iter()
                .map(|(index, chapter)| (chapter.last_drawn, *index, chapter.bytes))
                .collect();
            others.sort_unstable();
            let mut kept: usize = others.iter().map(|(_, _, bytes)| bytes).sum();
            for (_, index, bytes) in others {
                if kept <= MAX_CHAPTER_BYTES {
                    break;
                }
                self.blocks.remove(&index);
                kept -= bytes;
            }
            self.blocks.insert(index, chapter);
        }
        let Some(chapter) = self.blocks.get_mut(&index) else {
            return Default::default();
        };
        chapter.last_drawn = frame;
        (chapter.blocks.clone(), chapter.anchors.clone())
    }

    /// Return to where the last link was followed.
    fn go_back(&mut self) {
        let Screen::Reader(reader) = &mut self.screen else {
            return;
        };
        if let Some((chapter, fraction)) = reader.history.pop() {
            self.change_chapter(chapter);
            self.scroll_to_fraction(fraction);
        }
    }
}

/// Make a book path absolute, so one book has one key however it was opened.
/// Not `canonicalize`, which adds a `\\?\` prefix on Windows.
fn absolute_path(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

/// A saved scroll fraction that is safe to use.
fn sanitise_fraction(fraction: f32) -> f32 {
    if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// The size to upload an image at: within the width limit, with neither side
/// longer than the graphics card allows, keeping the shape.
fn texture_size(width: u32, height: u32, max_texture_side: usize) -> (u32, u32) {
    let max_height = u32::try_from(max_texture_side)
        .unwrap_or(MAX_IMAGE_SIDE)
        .clamp(1, MAX_IMAGE_SIDE);
    let max_width = max_height.min(MAX_IMAGE_WIDTH);
    let (width, height) = (width.max(1), height.max(1));
    let scale =
        (f64::from(max_width) / f64::from(width)).min(f64::from(max_height) / f64::from(height));
    if scale >= 1.0 {
        return (width, height);
    }
    let shrink = |side: u32, max: u32| ((f64::from(side) * scale).round() as u32).clamp(1, max);
    (shrink(width, max_width), shrink(height, max_height))
}

/// Memory a texture of this size takes.
fn texture_bytes([width, height]: [u32; 2]) -> u64 {
    u64::from(width) * u64::from(height) * 4
}

/// Most memory to allow for decoding an image: enough for the largest pixel
/// format, so a tiny image cannot unpack something huge.
fn decode_allowance(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height) * 16 + DECODE_OVERHEAD).min(MAX_DECODE_BYTES)
}

fn image_reader(bytes: &[u8], max_alloc: u64) -> Option<image::ImageReader<Cursor<&[u8]>>> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    Some(reader)
}

/// Read an image's size from its header. `None` if it is damaged or too large
/// to decode. The start of the file is enough if the header is within it.
fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    use image::ImageDecoder as _;

    // The PNG and JPEG decoders unpack or copy all the metadata first.
    let (width, height, pixel_bytes) = match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => png_header(bytes)?,
        image::ImageFormat::Jpeg => jpeg_header(bytes)?,
        _ => {
            let decoder = image_reader(bytes, MAX_DECODE_BYTES)?.into_decoder().ok()?;
            let (width, height) = decoder.dimensions();
            (width, height, decoder.color_type().bytes_per_pixel())
        }
    };
    let sides = 1..=MAX_SOURCE_SIDE;
    if !sides.contains(&width) || !sides.contains(&height) {
        return None;
    }
    let largest = u64::from(width) * u64::from(height) * u64::from(pixel_bytes.max(4));
    (largest <= MAX_DECODE_BYTES).then_some((width, height))
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Width, height and decoded bytes per pixel, from the chunk that must come
/// first in a PNG.
fn png_header(bytes: &[u8]) -> Option<(u32, u32, u8)> {
    let header = bytes
        .strip_prefix(PNG_SIGNATURE)?
        .strip_prefix(b"\0\0\0\x0DIHDR")?;
    let (width, rest) = header.split_first_chunk()?;
    let (height, rest) = rest.split_first_chunk()?;
    let &[depth, colour, ..] = rest else {
        return None;
    };
    let channels = match colour {
        0 => 1,
        4 => 2,
        2 => 3,
        // A palette is expanded, with transparency if it has any.
        3 | 6 => 4,
        _ => return None,
    };
    let pixel_bytes = if depth == 16 { channels * 2 } else { channels };
    Some((
        u32::from_be_bytes(*width),
        u32::from_be_bytes(*height),
        pixel_bytes,
    ))
}

/// The segments before the pixels of a JPEG: the marker of each and where it
/// is, from the marker to the end of its data. Reads damaged files the way the
/// decoder does, passing over stray bytes. Stops at a segment that is cut off.
fn jpeg_segments(bytes: &[u8]) -> impl Iterator<Item = (u8, Range<usize>)> {
    const END: u8 = 0xD9;
    const PIXELS: u8 = 0xDA;
    let mut at = 2;
    std::iter::from_fn(move || {
        let is_marker = |pair: &[u8]| pair[0] == 0xFF && !matches!(pair[1], 0 | 0xFF);
        let start = at + bytes.get(at..)?.windows(2).position(is_marker)?;
        let marker = bytes[start + 1];
        if matches!(marker, END | PIXELS) {
            return None;
        }
        let (length, _) = bytes.get(start + 2..)?.split_first_chunk()?;
        let end = start + 2 + usize::from(u16::from_be_bytes(*length)).max(2);
        at = end;
        (end <= bytes.len()).then_some((marker, start..end))
    })
}

/// Width, height and decoded bytes per pixel, from a JPEG's frame header.
fn jpeg_header(bytes: &[u8]) -> Option<(u32, u32, u8)> {
    // The kinds the decoder can read.
    let is_frame = |marker| matches!(marker, 0xC0..=0xC2);
    let (_, frame) = jpeg_segments(bytes).find(|(marker, _)| is_frame(*marker))?;
    // The marker, the length and the sample depth come before the size.
    let &[h1, h2, w1, w2, ..] = bytes[frame].get(5..)? else {
        return None;
    };
    let side = |high, low| u32::from(u16::from_be_bytes([high, low]));
    Some((side(w1, w2), side(h1, h2), 3))
}

/// Remove the text, camera details and colour profiles from a PNG or JPEG.
/// They are not used, but the decoders unpack or copy them, which would count
/// against the memory allowed for the pixels, or not be counted at all.
fn without_metadata(bytes: &[u8]) -> Cow<'_, [u8]> {
    let mut kept = Vec::new();
    let mut found = false;
    // Everything from here on is kept.
    let mut rest = 0;
    if bytes.starts_with(PNG_SIGNATURE) {
        let mut at = PNG_SIGNATURE.len();
        kept.push(0..at);
        while let Some((length, name)) = bytes.get(at..).and_then(|b| b.split_first_chunk()) {
            // The length does not count itself, the name or the checksum.
            let end = at.saturating_add(u32::from_be_bytes(*length) as usize + 12);
            let chunk = at..end.min(bytes.len());
            at = chunk.end;
            if [b"iCCP", b"eXIf", b"tEXt", b"zTXt", b"iTXt"]
                .iter()
                .any(|unwanted| name.starts_with(*unwanted))
            {
                found = true;
            } else {
                kept.push(chunk);
            }
        }
        rest = at;
    } else if bytes.starts_with(b"\xFF\xD8") {
        rest = 2;
        kept.push(0..rest);
        for (marker, segment) in jpeg_segments(bytes) {
            rest = segment.end;
            // Exif and XMP, colour profiles, and Photoshop's own data.
            if matches!(marker, 0xE1 | 0xE2 | 0xED) {
                found = true;
            } else {
                kept.push(segment);
            }
        }
    }
    if !found {
        return Cow::Borrowed(bytes);
    }
    kept.push(rest..bytes.len());
    let mut out = Vec::with_capacity(bytes.len());
    for range in kept {
        out.extend_from_slice(&bytes[range]);
    }
    Cow::Owned(out)
}

/// Whether a WebP holds a lossy picture larger than the file says it is. The
/// decoder makes room for that picture before it compares the two.
fn has_oversized_frame(webp: &[u8], width: u32, height: u32) -> bool {
    // The chunk's name and length, three bytes of flags, a fixed mark, the size.
    webp.windows(18).any(|chunk| {
        let side = |at| u32::from(u16::from_le_bytes([chunk[at], chunk[at + 1]]) & 0x3FFF);
        chunk.starts_with(b"VP8 ")
            && chunk[11..14] == [0x9D, 0x01, 0x2A]
            && (side(14) > width || side(16) > height)
    })
}

/// Decode an image and scale it to `size`, adding the memory it was allowed
/// to `spent`.
fn decode_image(bytes: &[u8], size: [u32; 2], spent: &mut u64) -> Option<ColorImage> {
    let (width, height) = image_dimensions(bytes)?;
    if bytes.starts_with(b"RIFF") && has_oversized_frame(bytes, width, height) {
        return None;
    }
    let allowance = decode_allowance(width, height);
    *spent = spent.saturating_add(allowance);
    let bytes = without_metadata(bytes);
    let mut picture = image_reader(&bytes, allowance)?.decode().ok()?;
    if [picture.width(), picture.height()] != size {
        // The smoother filter works in 16 bytes a pixel, at the full width.
        picture = if u64::from(picture.width()) * u64::from(size[1]) * 16 <= MAX_DECODE_BYTES {
            picture.resize_exact(size[0], size[1], image::imageops::FilterType::Triangle)
        } else {
            picture.thumbnail_exact(size[0], size[1])
        };
    }
    let rgba = picture.into_rgba8();
    Some(ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_flat_samples().as_slice(),
    ))
}

/// The size to draw an image at in a column `width` wide.
fn image_draw_size([width, height]: [u32; 2], column: f32) -> Vec2 {
    const MAX_HEIGHT: f32 = 900.0;
    let size = Vec2::new(width.max(1) as f32, height.max(1) as f32);
    size * (column / size.x).min(MAX_HEIGHT / size.y).min(1.0)
}

/// Cut text to `max` characters, marking the cut.
fn shorten(text: &str, max: usize) -> Cow<'_, str> {
    match text.char_indices().nth(max) {
        Some((end, _)) => Cow::Owned(format!("{}…", &text[..end])),
        None => Cow::Borrowed(text),
    }
}

/// Whether a key went down this frame, ignoring the repeats from holding it.
fn first_press(events: &[egui::Event], wanted: Key) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            egui::Event::Key { key, pressed: true, repeat: false, .. } if *key == wanted
        )
    })
}

impl eframe::App for ReaderApp {
    fn ui(&mut self, root: &mut Ui, frame: &mut eframe::Frame) {
        self.draw_frame(root);
        frame.set_traffic_lights_position(root.ctx(), Rangef::new(0.0, BAR_HEIGHT), 12.0);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_position();
        self.state.save();
    }
}

/// Hooks for running the interface without a window: the headless tests and
/// the snapshot example.
#[doc(hidden)]
impl ReaderApp {
    /// Handle input and draw the whole interface for one frame.
    pub fn draw_frame(&mut self, root: &mut Ui) {
        let ctx = root.ctx().clone();

        self.handle_zoom_keys(&ctx);
        self.handle_window_resize(&ctx);
        self.handle_shortcuts(&ctx);
        self.take_dropped_files(&ctx);
        if let Some(path) = self.pending_path.take() {
            self.open_book(path, &ctx);
        }

        self.size_icon(&ctx);
        let bar = self.top_bar(root);
        self.apply_bar_actions(bar.actions, &ctx);

        // Book images are only needed while reading.
        if !matches!(self.screen, Screen::Reader(_)) {
            self.textures.clear();
        }
        if !matches!(self.screen, Screen::Home) {
            self.error_bar(root);
        }

        match &mut self.screen {
            Screen::Home => self.home_ui(root),
            Screen::About => self.about_ui(root),
            Screen::Reader(_) => self.reader_ui(root),
        }

        self.settings_ui(&ctx, bar.settings_rect);
    }

    /// Open a book and show it, or return the message the reader would see.
    pub fn try_open_book(&mut self, path: PathBuf, ctx: &Context) -> Result<(), String> {
        self.error = None;
        self.open_book(path, ctx);
        self.error.clone().map_or(Ok(()), Err)
    }

    pub fn show_home(&mut self) {
        self.go_home();
    }

    pub fn show_about(&mut self) {
        self.save_position();
        self.screen = Screen::About;
    }

    /// Show or hide the contents sidebar. Returns whether a book is open.
    pub fn set_contents_open(&mut self, open: bool) -> bool {
        let Screen::Reader(reader) = &mut self.screen else {
            return false;
        };
        reader.show_toc = open;
        true
    }

    pub fn set_settings_open(&mut self, open: bool) {
        self.settings_open = open;
    }

    /// Show a chapter from its top. Returns whether the open book has it.
    pub fn show_chapter(&mut self, chapter: usize) -> bool {
        let known = matches!(&self.screen, Screen::Reader(reader)
            if chapter < reader.book.chapters.len());
        if known {
            self.change_chapter(chapter);
        }
        known
    }

    /// Parse the chapter being read, as drawing it would.
    pub fn load_chapter(&mut self) {
        if let Screen::Reader(reader) = &self.screen {
            self.chapter(reader.chapter, 0);
        }
    }

    /// Measure this many blocks off screen in each frame, however long it takes.
    pub fn set_measure_limit(&mut self, blocks: usize) {
        self.measure_limit = Some(blocks);
    }

    /// How many blocks the last frame laid out, counting those inside others,
    /// and how many have yet to be measured.
    pub fn layout_counts(&self) -> (usize, usize) {
        match &self.screen {
            Screen::Reader(reader) => reader
                .page
                .as_ref()
                .map_or((0, 0), |page| (page.laid_out, page.unchecked)),
            _ => (0, 0),
        }
    }

    /// The place to save for the open book, as `Position` has it.
    pub fn place(&self) -> Option<(usize, f32)> {
        match &self.screen {
            Screen::Reader(reader) => Some((reader.chapter, reader.fraction)),
            _ => None,
        }
    }

    /// Scroll the chapter to a fraction of its blocks, in the next frame.
    /// Returns whether a book is open.
    pub fn scroll_to_fraction(&mut self, fraction: f32) -> bool {
        let Screen::Reader(reader) = &mut self.screen else {
            return false;
        };
        reader.restore = Some(sanitise_fraction(fraction));
        reader.anchor = None;
        true
    }

    /// Follow a link to another place in the book, within the next two frames.
    /// Returns whether the book has the chapter it names.
    pub fn follow_link(&mut self, href: &str) -> bool {
        let Screen::Reader(reader) = &mut self.screen else {
            return false;
        };
        let target = if href.starts_with('#') {
            Some(reader.chapter)
        } else {
            let chapter = reader.book.chapters.get(reader.chapter);
            let base = chapter.map(|c| c.base.as_str()).unwrap_or_default();
            find_chapter(&reader.book, base, href)
        };
        let Some(target) = target else {
            return false;
        };
        if reader.history.len() >= MAX_HISTORY {
            reader.history.remove(0);
        }
        reader.history.push((reader.chapter, reader.fraction));
        self.go_to(target, crate::book::fragment(href));
        true
    }
}

impl ReaderApp {
    fn handle_zoom_keys(&mut self, ctx: &Context) {
        let (bigger, smaller, reset) = ctx.input(|i| {
            let command = i.modifiers.command;
            (
                command && (i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)),
                command && i.key_pressed(Key::Minus),
                command && i.key_pressed(Key::Num0),
            )
        });

        let next = if reset {
            Some(1.0)
        } else if bigger {
            Some(self.state.ui_scale + 0.1)
        } else if smaller {
            Some(self.state.ui_scale - 0.1)
        } else {
            None
        };

        if let Some(scale) = next {
            self.set_ui_scale(ctx, scale);
        }
    }

    fn set_ui_scale(&mut self, ctx: &Context, scale: f32) {
        let scale = (scale * 10.0).round() / 10.0;
        self.state.ui_scale = scale.clamp(0.8, 2.0);
        ctx.set_zoom_factor(self.state.ui_scale);
        self.state.save();
    }

    fn handle_shortcuts(&mut self, ctx: &Context) {
        let (open, contents, settings, back, escape) = ctx.input(|i| {
            let command = i.modifiers.command;
            // The side button that browsers use to go back.
            let back = i.pointer.button_pressed(PointerButton::Extra1);
            let alt_only = i.modifiers.alt && !i.modifiers.ctrl && !command;
            (
                command && i.key_pressed(Key::O),
                command && first_press(&i.events, Key::B),
                command && first_press(&i.events, Key::Comma),
                back || alt_only && first_press(&i.events, Key::ArrowLeft),
                i.key_pressed(Key::Escape),
            )
        });

        if open {
            self.pick_file(ctx);
        }
        if contents && let Screen::Reader(reader) = &mut self.screen {
            reader.show_toc = !reader.show_toc;
        }
        if settings {
            self.toggle_settings(ctx, true);
        }
        // The settings are on top, so they take Escape first.
        if escape
            && !self.settings_open
            && contents_cover_page(ctx)
            && let Screen::Reader(reader) = &mut self.screen
            && reader.show_toc
        {
            reader.show_toc = false;
            focus_bar_button(ctx, "contents");
        }
        if back {
            self.go_back();
        }
    }

    /// Open or close the settings. For keyboard users, focus moves into them
    /// and then back to their button.
    fn toggle_settings(&mut self, ctx: &Context, by_keyboard: bool) {
        self.settings_open = !self.settings_open;
        if by_keyboard && self.settings_open {
            ctx.data_mut(|data| data.insert_temp(settings_focus_id(), true));
        } else if by_keyboard {
            focus_bar_button(ctx, "settings");
        }
        ctx.request_repaint();
    }

    /// Draw a thin resize grip on the window edges, since there is no native
    /// frame to provide one on Windows and Linux.
    fn handle_window_resize(&self, ctx: &Context) {
        if cfg!(target_os = "macos") {
            return;
        }
        let maximized = ctx.input(|i| {
            i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)
        });
        if maximized {
            return;
        }

        let Some(pos) = ctx.input(|i| i.pointer.latest_pos()) else {
            return;
        };
        let rect = ctx.content_rect();
        let margin = f32::from(RESIZE_MARGIN);
        let left = pos.x <= rect.left() + margin;
        let right = pos.x >= rect.right() - margin;
        let top = pos.y <= rect.top() + margin;
        let bottom = pos.y >= rect.bottom() - margin;

        let (direction, cursor) = match (left, right, top, bottom) {
            (true, _, true, _) => (
                Some(egui::ResizeDirection::NorthWest),
                egui::CursorIcon::ResizeNwSe,
            ),
            (_, true, true, _) => (
                Some(egui::ResizeDirection::NorthEast),
                egui::CursorIcon::ResizeNeSw,
            ),
            (true, _, _, true) => (
                Some(egui::ResizeDirection::SouthWest),
                egui::CursorIcon::ResizeNeSw,
            ),
            (_, true, _, true) => (
                Some(egui::ResizeDirection::SouthEast),
                egui::CursorIcon::ResizeNwSe,
            ),
            (true, _, _, _) => (
                Some(egui::ResizeDirection::West),
                egui::CursorIcon::ResizeHorizontal,
            ),
            (_, true, _, _) => (
                Some(egui::ResizeDirection::East),
                egui::CursorIcon::ResizeHorizontal,
            ),
            (_, _, true, _) => (
                Some(egui::ResizeDirection::North),
                egui::CursorIcon::ResizeVertical,
            ),
            (_, _, _, true) => (
                Some(egui::ResizeDirection::South),
                egui::CursorIcon::ResizeVertical,
            ),
            _ => (None, egui::CursorIcon::Default),
        };

        if let Some(direction) = direction {
            ctx.set_cursor_icon(cursor);
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
            }
        }
    }

    fn apply_bar_actions(&mut self, actions: Vec<BarAction>, ctx: &Context) {
        for action in actions {
            match action {
                BarAction::Home => {
                    self.go_home();
                    ctx.request_repaint();
                }
                BarAction::Open => self.pick_file(ctx),
                BarAction::Contents => {
                    if let Screen::Reader(reader) = &mut self.screen {
                        reader.show_toc = !reader.show_toc;
                    }
                }
                BarAction::Bigger => {
                    self.state.font_size = (self.state.font_size + 1.0).min(40.0);
                    self.state.save();
                }
                BarAction::Smaller => {
                    self.state.font_size = (self.state.font_size - 1.0).max(12.0);
                    self.state.save();
                }
                BarAction::ToggleSettings { by_keyboard } => {
                    self.toggle_settings(ctx, by_keyboard);
                }
            }
        }
    }

    fn top_bar(&self, ui: &mut Ui) -> BarOutput {
        let is_reader = matches!(self.screen, Screen::Reader(_));
        let is_about = matches!(self.screen, Screen::About);
        let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        let settings_open = self.settings_open;
        let title = match &self.screen {
            Screen::Reader(reader) => match &reader.book.author {
                Some(author) => format!("{} — {}", reader.book.title, author),
                None => reader.book.title.clone(),
            },
            _ => String::new(),
        };
        let contents_open = match &self.screen {
            Screen::Reader(reader) => reader.show_toc,
            _ => false,
        };
        let icon = self.icon.clone();

        let mut actions = Vec::new();
        let mut settings_rect = Rect::NOTHING;

        egui::Panel::top("app_bar")
            .exact_size(BAR_HEIGHT)
            .frame(Frame::NONE.fill(theme::BLACK))
            .show(ui, |ui| {
                let rect = ui.max_rect();
                let drag = ui.interact(
                    rect,
                    ui.scope_id().with("app_bar_drag"),
                    // Not focusable: there is nothing here for the keyboard.
                    Sense::CLICK | Sense::DRAG,
                );
                if drag.drag_started_by(PointerButton::Primary) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
                }
                if drag.double_clicked() {
                    ui.ctx()
                        .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                }

                // In a small window the title gives up its room first, then
                // the text size buttons, so that nothing ever overlaps.
                let compact = rect.width() < COMPACT_BAR_WIDTH;
                let gap = |ui: &mut Ui, width: f32| {
                    if !compact {
                        ui.add_space(width);
                    }
                };

                ui.allocate_ui_with_layout(
                    rect.size(),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        use egui::emath::GuiRounding as _;
                        if compact {
                            ui.spacing_mut().item_spacing.x = 0.0;
                        }
                        if cfg!(target_os = "macos") {
                            ui.add_space(78.0);
                        } else {
                            gap(ui, 8.0);
                        }
                        if !compact && let Some(icon) = &icon {
                            let (slot, _) =
                                ui.allocate_exact_size(Vec2::splat(ICON_SIZE), Sense::hover());
                            // On whole pixels, so none of it is smeared.
                            let slot = slot.round_to_pixels(ui.pixels_per_point());
                            Image::new(icon).paint_at(ui, slot);
                        }

                        if is_reader {
                            gap(ui, 4.0);
                            let slot = bar_slot(ui);
                            if icon_button(ui, "contents", slot, Icon::Contents, contents_open)
                                .on_hover_text("Contents (Ctrl+B)")
                                .clicked()
                            {
                                actions.push(BarAction::Contents);
                            }
                        }

                        if is_reader || is_about {
                            gap(ui, 4.0);
                            let slot = bar_slot(ui);
                            if icon_button(ui, "library", slot, Icon::Back, false)
                                .on_hover_text("Library")
                                .clicked()
                            {
                                actions.push(BarAction::Home);
                            }
                            gap(ui, 6.0);
                        } else {
                            // Text needs room from the edge even when compact.
                            ui.add_space(8.0);
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            // Places are taken from the right, but the buttons
                            // are added from the left, for the Tab key's order.
                            let window_slots = (!cfg!(target_os = "macos")).then(|| {
                                gap(ui, 4.0);
                                let close = bar_slot(ui);
                                let maximise = bar_slot(ui);
                                let minimise = bar_slot(ui);
                                if !compact {
                                    ui.add_space(6.0);
                                    bar_separator(ui);
                                }
                                [minimise, maximise, close]
                            });

                            let settings_slot = bar_slot(ui);
                            gap(ui, 2.0);
                            let open_slot =
                                (rect.width() >= OPEN_BUTTON_WIDTH).then(|| bar_slot(ui));

                            let pair = 2.0 * (32.0 + ui.spacing().item_spacing.x);
                            let text_size_slots =
                                (is_reader && ui.available_width() >= pair).then(|| {
                                    gap(ui, 2.0);
                                    let bigger = bar_slot(ui);
                                    let smaller = bar_slot(ui);
                                    [smaller, bigger]
                                });

                            if let Some([smaller, bigger]) = text_size_slots {
                                if bar_text_button(ui, "smaller", smaller, "A−")
                                    .on_hover_text("Smaller text")
                                    .clicked()
                                {
                                    actions.push(BarAction::Smaller);
                                }
                                if bar_text_button(ui, "bigger", bigger, "A+")
                                    .on_hover_text("Bigger text")
                                    .clicked()
                                {
                                    actions.push(BarAction::Bigger);
                                }
                            }

                            if let Some(slot) = open_slot
                                && icon_button(ui, "open", slot, Icon::Open, false)
                                    .on_hover_text("Open book (Ctrl+O)")
                                    .clicked()
                            {
                                actions.push(BarAction::Open);
                            }

                            let gear = icon_button(
                                ui,
                                "settings",
                                settings_slot,
                                Icon::Settings,
                                settings_open,
                            )
                            .on_hover_text("Settings (Ctrl+,)");
                            settings_rect = gear.rect;
                            if gear.clicked() {
                                actions.push(BarAction::ToggleSettings {
                                    by_keyboard: !gear.clicked_by(PointerButton::Primary),
                                });
                            }

                            if let Some([minimise, maximise, close]) = window_slots {
                                if icon_button(ui, "minimise", minimise, Icon::Minimise, false)
                                    .on_hover_text("Minimise")
                                    .clicked()
                                {
                                    ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
                                }
                                let (icon, tooltip) = if maximized {
                                    (Icon::Restore, "Restore")
                                } else {
                                    (Icon::Maximise, "Maximise")
                                };
                                if icon_button(ui, "maximise", maximise, icon, false)
                                    .on_hover_text(tooltip)
                                    .clicked()
                                {
                                    ui.ctx()
                                        .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                                }
                                if icon_button(ui, "close", close, Icon::Close, false)
                                    .on_hover_text("Close")
                                    .clicked()
                                {
                                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                                }
                            }

                            // The title takes what is left, after the buttons.
                            gap(ui, 8.0);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                if ui.available_width() < 24.0 {
                                    return;
                                }
                                let title = if is_reader {
                                    RichText::new(&title)
                                        .font(theme::body_font(15.0))
                                        .color(theme::MUTED)
                                } else if is_about {
                                    muted_label("About & licences")
                                } else {
                                    RichText::new("EPUB READER")
                                        .font(theme::heading_font(15.0))
                                        .color(theme::TEXT)
                                };
                                ui.add(egui::Label::new(title).truncate().selectable(false));
                            });
                        });
                    },
                );
            });

        BarOutput {
            actions,
            settings_rect,
        }
    }

    fn settings_ui(&mut self, ctx: &Context, gear_rect: Rect) {
        if !self.settings_open {
            return;
        }

        /// Space kept between the popover and the window's edges.
        const MARGIN: f32 = 8.0;
        const PADDING: Margin = Margin::symmetric(14, 10);
        // What is left of the window once the margins, padding and border are
        // taken out. The contents scroll if they cannot fit in it.
        let screen = ctx.content_rect();
        let frame_size = PADDING.sum() + Vec2::splat(2.0);
        let room = Vec2::new(
            screen.width() - 2.0 * MARGIN,
            screen.height() - BAR_HEIGHT - 2.0 * MARGIN,
        ) - frame_size;
        let width = room.x.min(300.0);
        let mut open_about = false;
        let mut reset = false;

        let popover = egui::Window::new("Settings")
            .id(Id::unique("settings_popover"))
            .order(Order::Tooltip)
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .movable(false)
            .anchor(Align2::RIGHT_TOP, [-MARGIN, BAR_HEIGHT + MARGIN])
            .frame(
                Frame::NONE
                    .fill(theme::BLACK)
                    .stroke(Stroke::new(1.0, theme::LINE))
                    .inner_margin(PADDING),
            )
            .show(ctx, |ui| {
                ScrollArea::both()
                    .max_width(width)
                    .max_height(room.y)
                    .show(ui, |ui| {
                        ui.set_min_width(width);
                        ui.set_max_width(width);
                        // Focus outlines reach into the padding.
                        ui.set_clip_rect(ui.clip_rect().expand2(PADDING.sum() / 2.0));

                        // egui measures a new window first, with its controls off.
                        let take_focus = ui.is_enabled()
                            && ctx
                                .data_mut(|data| data.remove_temp::<bool>(settings_focus_id()))
                                .is_some();
                        setting_row(ui, "Typeface", |ui| {
                            let current = self.state.typeface;
                            if let Some(typeface) = typeface_choice(ui, current, take_focus) {
                                self.state.typeface = typeface;
                                self.state.save();
                            }
                        });

                        setting_row(ui, "Font size", |ui| {
                            let (minus, plus) = stepper(
                                ui,
                                &format!("{}", self.state.font_size.round()),
                                self.state.font_size > 12.0,
                                self.state.font_size < 40.0,
                            );
                            if minus {
                                self.state.font_size = (self.state.font_size - 1.0).max(12.0);
                                self.state.save();
                            }
                            if plus {
                                self.state.font_size = (self.state.font_size + 1.0).min(40.0);
                                self.state.save();
                            }
                        });

                        setting_row(ui, "Line spacing", |ui| {
                            let (minus, plus) = stepper(
                                ui,
                                &format!("{:.2}", self.state.line_height),
                                self.state.line_height > 1.2,
                                self.state.line_height < 2.2,
                            );
                            if minus {
                                self.state.line_height =
                                    ((self.state.line_height - 0.05) * 100.0).round() / 100.0;
                                self.state.line_height = self.state.line_height.max(1.2);
                                self.state.save();
                            }
                            if plus {
                                self.state.line_height =
                                    ((self.state.line_height + 0.05) * 100.0).round() / 100.0;
                                self.state.line_height = self.state.line_height.min(2.2);
                                self.state.save();
                            }
                        });

                        setting_row(ui, "UI scale", |ui| {
                            let (minus, plus) = stepper(
                                ui,
                                &format!("{:.0}%", self.state.ui_scale * 100.0),
                                self.state.ui_scale > 0.8,
                                self.state.ui_scale < 2.0,
                            );
                            if minus {
                                self.set_ui_scale(ctx, self.state.ui_scale - 0.1);
                            }
                            if plus {
                                self.set_ui_scale(ctx, self.state.ui_scale + 0.1);
                            }
                        });

                        setting_row(ui, "Column width", |ui| {
                            let (minus, plus) = stepper(
                                ui,
                                &format!("{:.0}", self.state.column_width),
                                self.state.column_width > 480.0,
                                self.state.column_width < 900.0,
                            );
                            if minus {
                                self.state.column_width =
                                    (self.state.column_width - 20.0).max(480.0);
                                self.state.save();
                            }
                            if plus {
                                self.state.column_width =
                                    (self.state.column_width + 20.0).min(900.0);
                                self.state.save();
                            }
                        });

                        ui.add_space(8.0);
                        rule(ui);
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(muted_label(&format!(
                                "Version {}",
                                env!("CARGO_PKG_VERSION")
                            )));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if link_button(ui, "Reset").clicked() {
                                    reset = true;
                                }
                            });
                        });

                        ui.add_space(10.0);
                        nz_mark(ui);
                        ui.add_space(10.0);
                        if link_button(ui, "About & licences").clicked() {
                            open_about = true;
                        }
                    });
            });

        let pointer = ctx.input(|i| i.pointer.interact_pos());
        let pressed = ctx.input(|i| i.pointer.any_pressed());
        if pressed
            && let Some(pos) = pointer
            && let Some(response) = &popover
            && !response.response.rect.contains(pos)
            && !gear_rect.contains(pos)
        {
            self.settings_open = false;
        }
        if self.settings_open && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.toggle_settings(ctx, true);
        }

        if reset {
            self.state.reset_reading();
            self.set_ui_scale(ctx, self.state.ui_scale);
            self.state.save();
        }
        if open_about {
            self.settings_open = false;
            self.save_position();
            self.screen = Screen::About;
            ctx.request_repaint();
        }
    }

    fn take_dropped_files(&mut self, ctx: &Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if let Some(path) = dropped.into_iter().next().map(|f| f.path().to_path_buf()) {
            self.open_book(path, ctx);
        }
    }

    // -- Home -------------------------------------------------------------

    fn home_ui(&mut self, ui: &mut Ui) {
        const RECENT_ROW: f32 = 32.0;
        let ctx = ui.ctx().clone();
        let mut open_request = false;
        let mut open_path: Option<PathBuf> = None;
        let mut forget: Option<String> = None;

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(theme::BLACK))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("home")
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let top_space = if self.state.recents.is_empty() {
                            ((ui.available_height() - 260.0) * 0.5).clamp(24.0, 260.0)
                        } else {
                            48.0
                        };
                        ui.vertical_centered(|ui| {
                            ui.add_space(top_space);
                            barcode(ui, "*EPUB READER*", 44.0);
                            ui.add_space(24.0);
                            ui.label(
                                RichText::new("A quiet place to read.")
                                    .font(FontId::new(
                                        28.0,
                                        FontFamily::Name(theme::FONT_BODY.into()),
                                    ))
                                    .color(theme::TEXT),
                            );
                            ui.add_space(8.0);
                            ui.label(muted_label("EPUB · KEPUB · MOBI"));
                            ui.add_space(32.0);
                            if nb_button(ui, "Open book", true).clicked() {
                                open_request = true;
                            }
                            ui.add_space(40.0);
                        });

                        let recents = self.state.recents.clone();
                        if !recents.is_empty() {
                            column(ui, theme::CONTENT_MAX_WIDTH, |ui| {
                                ui.label(muted_label("RECENT"));
                                ui.add_space(12.0);
                                for recent in &recents {
                                    ui.horizontal(|ui| {
                                        // As tall as the button, so both centre.
                                        ui.set_min_height(RECENT_ROW);
                                        let title_width = (ui.available_width() - 100.0).max(80.0);
                                        let label = ui
                                            .allocate_ui_with_layout(
                                                Vec2::new(title_width, RECENT_ROW),
                                                Layout::left_to_right(Align::Center),
                                                |ui| {
                                                    ui.set_min_width(title_width);
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&recent.title)
                                                                .font(theme::body_font(
                                                                    theme::BODY_SIZE,
                                                                ))
                                                                .color(theme::TEXT),
                                                        )
                                                        .truncate()
                                                        .selectable(false)
                                                        .sense(Sense::click()),
                                                    )
                                                },
                                            )
                                            .inner;
                                        focus_outline(ui, &label);
                                        let clicked = label.clicked();
                                        label
                                            .on_hover_text(&recent.path)
                                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                                        if clicked {
                                            open_path = Some(PathBuf::from(&recent.path));
                                        }
                                        if nb_button(ui, "Remove", false).clicked() {
                                            forget = Some(recent.path.clone());
                                        }
                                    });
                                    ui.add_space(4.0);
                                }
                            });
                        }

                        if let Some(message) = &self.error {
                            ui.add_space(24.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new(message.as_str())
                                        .font(theme::label_font())
                                        .color(theme::TEXT),
                                );
                            });
                        }
                        ui.add_space(48.0);
                    });
            });

        if let Some(path) = forget {
            self.state.forget(&path);
            self.state.save();
        }
        if open_request {
            self.pick_file(&ctx);
        }
        if let Some(path) = open_path {
            self.open_book(path, &ctx);
        }
    }

    // -- About ------------------------------------------------------------

    fn about_ui(&mut self, ui: &mut Ui) {
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(theme::BLACK))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("about")
                    .auto_shrink(false)
                    .show(ui, |ui| {
                    column(ui, theme::CONTENT_MAX_WIDTH, |ui| {
                        ui.add_space(24.0);
                        ui.vertical_centered(|ui| {
                            barcode(ui, "*NOT FOR SALE*", 40.0);
                            ui.add_space(24.0);
                            ui.label(
                                RichText::new("epub-reader")
                                    .font(theme::heading_font(24.0))
                                    .color(theme::TEXT),
                            );
                            ui.label(muted_label(&format!(
                                "VERSION {} · A NETHERBASE TOOL",
                                env!("CARGO_PKG_VERSION")
                            )));
                        });
                        ui.add_space(16.0);
                        body_text(
                            ui,
                            "A single portable executable that reads EPUB, KEPUB and MOBI books. It makes no network requests and keeps your recents and reading positions on this machine only.",
                        );
                        ui.add_space(32.0);
                        ui.label(
                            RichText::new("Licence")
                                .font(theme::heading_font(18.0))
                                .color(theme::TEXT),
                        );
                        ui.add_space(8.0);
                        body_text(
                            ui,
                            "epub-reader is free software. You may share it and change it under the terms of the GNU General Public License, version 3 or any later version. It comes with no warranty. The full licence is in the LICENSE file that comes with the source code.",
                        );
                        ui.add_space(32.0);
                        ui.label(
                            RichText::new("Fonts")
                                .font(theme::heading_font(18.0))
                                .color(theme::TEXT),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Geist Sans, Mono and Serif")
                                .font(theme::body_font(theme::BODY_SIZE))
                                .color(theme::TEXT),
                        );
                        licence_text(ui, include_str!("../assets/fonts/OFL-Geist.txt").trim());
                        ui.add_space(60.0);
                    });
                });
            });
    }

    // -- Reader -----------------------------------------------------------

    fn reader_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut toc_jump = None;
        let mut chapter_delta: i64 = 0;

        let keys = ctx.input(|i| {
            let mut keys = Vec::new();
            for event in &i.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                    && (modifiers.ctrl || modifiers.command)
                {
                    keys.push(*key);
                }
            }
            keys
        });
        for key in keys {
            match key {
                egui::Key::ArrowRight => chapter_delta += 1,
                egui::Key::ArrowLeft => chapter_delta -= 1,
                _ => {}
            }
        }

        let prefs = LayoutPrefs::of(&self.state);
        if let Screen::Reader(reader) = &mut self.screen {
            reader.follow_preferences(prefs);
        }

        let (show_toc, toc, mut current) = match &self.screen {
            Screen::Reader(reader) => (reader.show_toc, reader.toc.clone(), reader.entry),
            _ => (false, Arc::default(), None),
        };

        let toc_covers_page = show_toc && contents_cover_page(&ctx);

        // The bar's place is taken now, but its buttons are added after the
        // contents and the page, for the Tab key's order.
        let bottom_bar = |ui: &mut Ui| {
            egui::Panel::bottom("reader_bottom")
                .frame(
                    Frame::NONE
                        .fill(theme::BLACK)
                        .inner_margin(Margin::symmetric(16, 8)),
                )
                .show(ui, |ui| {
                    let height =
                        ui.fonts_mut(|f| f.row_height(&theme::button_font())) + NB_BUTTON_PADDING.y;
                    let size = Vec2::new(ui.available_width(), height);
                    ui.allocate_exact_size(size, Sense::hover()).0
                })
                .inner
        };
        // Beside the contents if there is room, otherwise the full width.
        let full_width_bar = toc_covers_page.then(|| bottom_bar(ui));

        if show_toc {
            let width = if toc_covers_page {
                ui.available_width()
            } else {
                TOC_WIDTH
            };
            egui::Panel::left("reader_toc")
                .frame(
                    Frame::NONE
                        .fill(theme::BLACK)
                        .inner_margin(Margin::symmetric(8, 0)),
                )
                .exact_size(width)
                .resizable(false)
                .show_separator_line(!toc_covers_page)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.add_space(12.0);
                    // Entries indent themselves by 8, so the header does too.
                    let header = Frame::NONE.inner_margin(Margin::symmetric(8, 0));
                    header.show(ui, |ui| {
                        if let Some(texture) = self.texture_for(&ctx, COVER_KEY) {
                            // Leave most of a short window to the entries.
                            let height = (ui.available_height() * 0.4).min(260.0);
                            ui.add(
                                Image::new(&texture)
                                    .max_size(Vec2::new(ui.available_width(), height)),
                            );
                            ui.add_space(12.0);
                        }
                        ui.label(muted_label("CONTENTS"));
                    });
                    ui.add_space(8.0);
                    ScrollArea::vertical().id_salt("toc").show(ui, |ui| {
                        for node in toc.iter() {
                            toc_node(ui, node, 0, &mut current, &mut toc_jump);
                        }
                    });
                });
        }

        let chapters = match &self.screen {
            Screen::Reader(r) => r.book.chapters.len(),
            _ => 0,
        };

        let bar_rect = full_width_bar.unwrap_or_else(|| bottom_bar(ui));

        // Keep the scrollbar clear of the window's resize edge.
        let edge = if cfg!(target_os = "macos") {
            0
        } else {
            RESIZE_MARGIN
        };
        let drawn: Vec<LinkAction> = egui::CentralPanel::default()
            .frame(Frame::NONE.fill(theme::BLACK).inner_margin(Margin {
                right: edge,
                ..Margin::ZERO
            }))
            .show(ui, |ui| {
                // Its place in the chapter is kept until it is seen again.
                if toc_covers_page {
                    return Vec::new();
                }
                let (chapter_index, restore, anchor, page, base) = match &mut self.screen {
                    Screen::Reader(reader) => {
                        let chapter_index = reader.chapter;
                        let base = reader
                            .book
                            .chapters
                            .get(chapter_index)
                            .map(|c| c.base.clone())
                            .unwrap_or_default();
                        (
                            chapter_index,
                            reader.restore.take(),
                            reader.anchor.take(),
                            reader.page.take(),
                            base,
                        )
                    }
                    _ => return Vec::new(),
                };

                let (blocks, anchors) = self.chapter(chapter_index, ctx.cumulative_frame_nr());
                let mut page = page.unwrap_or_default();
                let target = restore.map(|fraction| {
                    let block = anchor.as_ref().and_then(|id| anchors.get(id.as_str()));
                    block.map_or(Target::Fraction(fraction), |block| Target::Block(*block))
                });

                let area = ScrollArea::vertical()
                    .id_salt(("chapter", chapter_index))
                    .auto_shrink(false)
                    .vertical_scroll_offset(page.scroll);
                if page.is_corrected {
                    // The new offset can be past the end that egui remembers,
                    // which is not a reason to spring back.
                    ui.spacing_mut().scroll.kinetic.rubber_band = false;
                }
                let column_width = self.state.column_width;
                let mut tally = DrawTally::default();
                let mut offset = 0.0;
                let mut top = 0.0;
                let output = area.show_viewport(ui, |ui, viewport| {
                    top = ui.clip_rect().top();
                    column(ui, column_width, |ui| {
                        let mut view = PageView {
                            ui,
                            app: self,
                            base: &base,
                            chapter: chapter_index,
                            blocks: &blocks,
                            tally: &mut tally,
                            page: &mut page,
                            actions: Vec::new(),
                        };
                        offset = view.show(viewport, target);
                        view.actions
                    })
                });
                page.laid_out = tally.blocks;

                // What the wheel or the scroll bar did takes effect in the
                // next frame.
                let moved = output.state.clamped_offset().y - offset;
                page.scroll = page.offset + moved + output.state.overscroll().y;
                page.is_corrected = page.offset != offset;
                if moved != 0.0 || page.is_corrected {
                    ctx.request_repaint();
                }
                // Links lead to the very line, even inside a list or a table.
                if restore.is_some()
                    && let Some(y) = anchor.and_then(|id| tally.anchors.get(id.as_str()))
                {
                    let nudge = y - ANCHOR_MARGIN - top;
                    if nudge.abs() >= 1.0 {
                        page.nudge = nudge;
                        ctx.request_repaint();
                    }
                }
                // How far down the chapter an id is. One inside a block that
                // is not laid out counts as being at the top of the block.
                let place = |id: &str| {
                    let drawn = tally.anchors.get(id).map(|y| y - top + page.offset);
                    drawn.or_else(|| Some(page.top_of(*anchors.get(id)?) as f32))
                };
                if let Screen::Reader(reader) = &mut self.screen {
                    reader.fraction = page.fraction();
                    let entry = current_entry(&reader.toc, chapter_index, page.offset, place);
                    if reader.entry != entry {
                        reader.entry = entry;
                        // The sidebar has already been drawn.
                        ctx.request_repaint();
                    }
                    reader.page = Some(page);
                }
                output.inner
            })
            .inner;

        let bar_layout = Layout::left_to_right(Align::Center);
        let mut bar = ui.new_child(UiBuilder::new().max_rect(bar_rect).layout(bar_layout));
        if nb_button(&mut bar, "Previous", false).clicked() {
            chapter_delta -= 1;
        }
        let chapter = match &self.screen {
            Screen::Reader(reader) => reader.chapter,
            _ => 0,
        };
        let overall = if chapters > 0 {
            ((chapter as f32 + self.reader_progress()) / chapters as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        bar.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if nb_button(ui, "Next", false).clicked() {
                chapter_delta += 1;
            }
            ui.add_space(12.0);
            let width = ui.available_width();
            // No progress bar rather than one over the buttons.
            if width < 24.0 {
                return;
            }
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 10.0), Sense::hover());
            let bar = Rect::from_min_max(
                Pos2::new(rect.left(), rect.center().y - 1.0),
                Pos2::new(rect.right(), rect.center().y + 1.0),
            );
            ui.painter()
                .rect_filled(bar, CornerRadius::ZERO, theme::LINE);
            ui.painter().rect_filled(
                Rect::from_min_size(bar.min, Vec2::new(bar.width() * overall, 2.0)),
                CornerRadius::ZERO,
                theme::BEAK,
            );
        });

        for action in drawn {
            match action {
                LinkAction::External(url) => {
                    if let Some(url) = external_url(&url) {
                        let _ = open::that_detached(url);
                    }
                }
                LinkAction::Internal(target) => {
                    self.follow_link(&target);
                }
            }
        }

        if let Some((chapter, anchor)) = toc_jump
            && chapter < chapters
        {
            self.go_to(chapter, anchor);
            if toc_covers_page && let Screen::Reader(reader) = &mut self.screen {
                reader.show_toc = false;
                ctx.request_repaint();
            }
        }
        if chapter_delta != 0
            && let Screen::Reader(reader) = &self.screen
        {
            let max = reader.book.chapters.len().saturating_sub(1);
            let next = (reader.chapter as i64 + chapter_delta).clamp(0, max as i64) as usize;
            if next != reader.chapter {
                self.change_chapter(next);
            }
        }
    }

    /// How far through the chapter the view is: 0 at the top and 1 when the end
    /// is in view, which is further than `fraction` ever gets.
    fn reader_progress(&self) -> f32 {
        match &self.screen {
            Screen::Reader(r) => r.page.as_ref().map_or(r.fraction, |page| page.progress),
            _ => 0.0,
        }
    }
}

fn find_chapter(book: &Book, base: &str, target: &str) -> Option<usize> {
    let key = crate::book::resolve_href(base, target);
    book.chapter_paths
        .iter()
        .position(|p| *p == key)
        .or_else(|| {
            book.chapter_paths
                .iter()
                .position(|p| p.ends_with(&format!("/{key}")))
        })
}

/// Contents entries in the order `toc_node` draws them.
fn toc_entries<'a>(nodes: &'a [TocNode], depth: usize, out: &mut Vec<&'a TocNode>) {
    for node in nodes {
        out.push(node);
        if depth < MAX_DEPTH {
            toc_entries(&node.children, depth + 1, out);
        }
    }
}

/// The contents entry being read, as its number in the order drawn: the one
/// that points furthest into the book without being below the top of the view,
/// or the first of those that point at the same place. `offset` is how far the
/// chapter is scrolled, and `place` finds an id in it. An id that is not found
/// counts as the chapter's top, which is where its links lead.
fn current_entry(
    toc: &[TocNode],
    chapter: usize,
    offset: f32,
    place: impl Fn(&str) -> Option<f32>,
) -> Option<usize> {
    let mut entries = Vec::new();
    toc_entries(toc, 0, &mut entries);
    let mut best = None;
    for (i, node) in entries.into_iter().enumerate() {
        let y = if node.chapter < chapter {
            // All of these have been passed, so the last one counts.
            i as f32
        } else {
            node.fragment.as_deref().and_then(&place).unwrap_or(0.0)
        };
        // A heading on the chapter's first line counts from the start.
        let is_reached =
            node.chapter < chapter || node.chapter == chapter && y <= offset + CHAPTER_TOP;
        let target = (node.chapter, y);
        if is_reached && best.is_none_or(|(_, furthest)| target > furthest) {
            best = Some((i, target));
        }
    }
    best.map(|(i, _)| i)
}

/// Draw a contents entry and those inside it. `current` counts down the entries
/// left before the one being read, until that one has been marked.
fn toc_node(
    ui: &mut Ui,
    node: &TocNode,
    depth: usize,
    current: &mut Option<usize>,
    jump: &mut Option<(usize, Option<String>)>,
) {
    const MIN_LABEL_WIDTH: f32 = 60.0;
    let label = shorten(&node.label, MAX_TOC_LABEL);
    ui.horizontal(|ui| {
        let deepest = (ui.available_width() - MIN_LABEL_WIDTH).max(8.0);
        ui.add_space((8.0 + depth as f32 * 16.0).min(deepest));
        let colour = if *current == Some(0) {
            theme::BEAK
        } else {
            theme::MUTED
        };
        *current = current.and_then(|left| left.checked_sub(1));
        let response = ui.add(
            egui::Label::new(
                RichText::new(label.as_ref())
                    .font(theme::body_font(theme::BODY_SIZE - 1.0))
                    .color(colour),
            )
            .truncate()
            .selectable(false)
            .sense(Sense::click()),
        );
        focus_outline(ui, &response);
        let response = response.on_hover_text(label.as_ref());
        if response.clicked() {
            *jump = Some((node.chapter, node.fragment.clone()));
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand);
    });
    if depth >= MAX_DEPTH {
        return;
    }
    for child in &node.children {
        toc_node(ui, child, depth + 1, current, jump);
    }
}

// -- shared widgets -------------------------------------------------------

/// Whether the window is too narrow to show the contents beside the page.
fn contents_cover_page(ctx: &Context) -> bool {
    ctx.content_rect().width() < TOC_WIDTH + MIN_PAGE_WIDTH
}

/// Outline a control that has keyboard focus, per style guide §5.6, and bring
/// it into view when the focus arrives.
fn focus_outline(ui: &Ui, response: &Response) {
    const GAP: f32 = 3.0;
    const WIDTH: f32 = 2.0;
    if !response.has_focus() {
        return;
    }
    let mut outline = response.rect.expand(GAP + WIDTH);
    if response.gained_focus() {
        ui.scroll_to_rect_animation(outline, None, egui::style::ScrollAnimation::none());
    }
    // Closer to a control at the window's side, rather than cut off.
    let visible = ui.clip_rect().x_range();
    outline.min.x = outline.min.x.max(visible.min);
    outline.max.x = outline.max.x.min(visible.max);
    ui.painter().rect_stroke(
        outline,
        CornerRadius::ZERO,
        Stroke::new(WIDTH, theme::BEAK),
        StrokeKind::Inside,
    );
}

fn muted_label(text: &str) -> RichText {
    RichText::new(text.to_uppercase())
        .font(theme::label_font())
        .color(theme::MUTED)
}

fn column<R>(ui: &mut Ui, max_width: f32, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    const INSET: f32 = 24.0;
    let width = (ui.available_width() - INSET * 2.0)
        .max(160.0)
        .min(max_width);
    ui.vertical_centered(|ui| {
        ui.set_min_width(width);
        ui.set_max_width(width);
        ui.with_layout(Layout::top_down(Align::Min), add_contents)
            .inner
    })
    .inner
}

/// A licence in small monospace type. Its lines of dashes are drawn as rules,
/// which match the other dividers and never wrap.
fn licence_text(ui: &mut Ui, text: &str) {
    let font = FontId::new(11.0, FontFamily::Name(theme::FONT_MONO.into()));
    let (dash, row) = ui.fonts_mut(|f| (f.glyph_width(&font, '-'), f.row_height(&font)));
    let paragraph = |ui: &mut Ui, lines: &mut Vec<&str>| {
        if !lines.is_empty() {
            let text = RichText::new(lines.join("\n"))
                .font(font.clone())
                .color(theme::MUTED);
            ui.label(text);
            lines.clear();
        }
    };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut lines = Vec::new();
        for line in text.lines() {
            if line.is_empty() || line.chars().any(|c| c != '-') {
                lines.push(line);
                continue;
            }
            paragraph(ui, &mut lines);
            let width = (dash * line.len() as f32).min(ui.available_width());
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, row), Sense::hover());
            ui.painter().hline(
                rect.x_range(),
                rect.center().y,
                Stroke::new(1.0, theme::LINE),
            );
        }
        paragraph(ui, &mut lines);
    });
}

#[derive(Clone, Copy)]
enum Icon {
    Open,
    Settings,
    Contents,
    Back,
    Minimise,
    Maximise,
    Restore,
    Close,
}

/// Take the place of a title-bar button.
fn bar_slot(ui: &mut Ui) -> Rect {
    ui.allocate_exact_size(Vec2::new(32.0, 30.0), Sense::hover())
        .0
}

fn bar_button_id(name: &str) -> Id {
    Id::unique(("bar_button", name))
}

/// Where a request to move keyboard focus into the settings waits until they
/// are next drawn.
fn settings_focus_id() -> Id {
    Id::unique("settings_focus")
}

/// Give a title-bar button keyboard focus.
fn focus_bar_button(ctx: &Context, name: &str) {
    ctx.memory_mut(|memory| memory.request_focus(bar_button_id(name)));
}

/// Flat 32 × 30 icon button, matching MD Viewer's toolbar.
fn icon_button(ui: &Ui, name: &str, rect: Rect, icon: Icon, active: bool) -> Response {
    // Sense drag as well as click so a drag that starts on a button does not
    // fall through to the title-bar drag region behind it.
    let response = ui.interact(rect, bar_button_id(name), Sense::click_and_drag());
    let hovered = response.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::LINE);
    }
    let colour = if active {
        theme::BEAK
    } else if hovered {
        theme::TEXT
    } else {
        theme::MUTED
    };
    draw_icon(ui.painter(), icon, rect, colour);
    focus_outline(ui, &response);
    if hovered {
        ui.ctx().request_repaint();
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn draw_icon(painter: &egui::Painter, icon: Icon, rect: Rect, colour: Color32) {
    let c = rect.center();
    let stroke = Stroke::new(1.7, colour);
    match icon {
        Icon::Open => {
            painter.add(egui::Shape::line(
                vec![
                    Pos2::new(c.x - 8.0, c.y + 6.0),
                    Pos2::new(c.x - 8.0, c.y - 5.0),
                    Pos2::new(c.x - 2.0, c.y - 5.0),
                    Pos2::new(c.x, c.y - 2.0),
                    Pos2::new(c.x + 8.0, c.y - 2.0),
                    Pos2::new(c.x + 8.0, c.y + 6.0),
                    Pos2::new(c.x - 8.0, c.y + 6.0),
                ],
                stroke,
            ));
        }
        Icon::Settings => {
            painter.line_segment(
                [
                    Pos2::new(c.x - 8.0, c.y - 4.0),
                    Pos2::new(c.x + 8.0, c.y - 4.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - 8.0, c.y + 4.0),
                    Pos2::new(c.x + 8.0, c.y + 4.0),
                ],
                stroke,
            );
            painter.circle_filled(Pos2::new(c.x + 3.0, c.y - 4.0), 2.4, colour);
            painter.circle_filled(Pos2::new(c.x - 3.0, c.y + 4.0), 2.4, colour);
        }
        Icon::Contents => {
            painter.line_segment(
                [
                    Pos2::new(c.x - 8.0, c.y - 5.0),
                    Pos2::new(c.x + 8.0, c.y - 5.0),
                ],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - 8.0, c.y), Pos2::new(c.x + 2.0, c.y)],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - 8.0, c.y + 5.0),
                    Pos2::new(c.x + 5.0, c.y + 5.0),
                ],
                stroke,
            );
        }
        Icon::Back => {
            painter.line_segment(
                [Pos2::new(c.x + 7.0, c.y), Pos2::new(c.x - 7.0, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - 7.0, c.y), Pos2::new(c.x - 2.0, c.y - 5.0)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - 7.0, c.y), Pos2::new(c.x - 2.0, c.y + 5.0)],
                stroke,
            );
        }
        Icon::Minimise => {
            painter.line_segment(
                [Pos2::new(c.x - 7.0, c.y), Pos2::new(c.x + 7.0, c.y)],
                stroke,
            );
        }
        Icon::Maximise => {
            painter.rect_stroke(
                Rect::from_center_size(c, Vec2::splat(12.0)),
                CornerRadius::ZERO,
                stroke,
                StrokeKind::Inside,
            );
        }
        Icon::Restore => {
            painter.rect_stroke(
                Rect::from_center_size(Pos2::new(c.x + 2.0, c.y + 2.0), Vec2::splat(11.0)),
                CornerRadius::ZERO,
                stroke,
                StrokeKind::Inside,
            );
            painter.rect_stroke(
                Rect::from_center_size(Pos2::new(c.x - 2.0, c.y - 2.0), Vec2::splat(11.0)),
                CornerRadius::ZERO,
                stroke,
                StrokeKind::Inside,
            );
        }
        Icon::Close => {
            painter.line_segment(
                [
                    Pos2::new(c.x - 6.0, c.y - 6.0),
                    Pos2::new(c.x + 6.0, c.y + 6.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + 6.0, c.y - 6.0),
                    Pos2::new(c.x - 6.0, c.y + 6.0),
                ],
                stroke,
            );
        }
    }
}

fn bar_text_button(ui: &Ui, name: &str, rect: Rect, label: &str) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), theme::button_font(), Color32::PLACEHOLDER);
    let response = ui.interact(rect, bar_button_id(name), Sense::click_and_drag());
    let hovered = response.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::LINE);
    }
    let colour = if hovered { theme::TEXT } else { theme::MUTED };
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, colour);
    focus_outline(ui, &response);
    if hovered {
        ui.ctx().request_repaint();
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn bar_separator(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(9.0, 30.0), Sense::hover());
    ui.painter().vline(
        rect.center().x,
        (rect.top() + 5.0)..=(rect.bottom() - 5.0),
        Stroke::new(1.0, theme::LINE),
    );
}

fn rule(ui: &mut Ui) {
    let rect = ui.available_rect_before_wrap();
    ui.painter().hline(
        rect.left()..=rect.right(),
        rect.top(),
        Stroke::new(1.0, theme::LINE),
    );
    ui.add_space(1.0);
}

fn setting_row<R>(ui: &mut Ui, label: &str, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    const CONTROL_WIDTH: f32 = 94.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.set_min_height(32.0);
        ui.label(
            RichText::new(label.to_uppercase())
                .font(theme::label_font())
                .color(theme::TEXT),
        );
        let space = (ui.available_width() - CONTROL_WIDTH).max(0.0);
        ui.add_space(space);
        add_contents(ui)
    })
    .inner
}

fn stepper(ui: &mut Ui, value: &str, minus_enabled: bool, plus_enabled: bool) -> (bool, bool) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let minus = step_button(ui, "−", minus_enabled);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(46.0, 24.0), Sense::hover());
            ui.painter().rect_stroke(
                rect,
                CornerRadius::ZERO,
                Stroke::new(1.0, theme::LINE),
                StrokeKind::Inside,
            );
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                value,
                theme::button_font(),
                theme::TEXT,
            );
            let plus = step_button(ui, "+", plus_enabled);
            // Last, so that nothing is drawn over the outline.
            focus_outline(ui, &minus);
            focus_outline(ui, &plus);
            (minus.clicked(), plus.clicked())
        })
        .inner
    })
    .inner
}

fn step_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        // Reaching the limit must not drop the keyboard focus.
        Sense::focusable_noninteractive()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), sense);
    if enabled && response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::LINE);
    }
    ui.painter().rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, theme::LINE),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        theme::button_font(),
        if enabled { theme::TEXT } else { theme::MUTED },
    );
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Sans and Serif side by side, as wide as a stepper. Returns a new choice.
/// `take_focus` moves keyboard focus to the current one.
fn typeface_choice(ui: &mut Ui, current: Typeface, take_focus: bool) -> Option<Typeface> {
    let mut chosen = None;
    let mut focused = None;
    for (typeface, label) in [(Typeface::Sans, "Sans"), (Typeface::Serif, "Serif")] {
        let (rect, response) = ui.allocate_exact_size(Vec2::new(47.0, 24.0), Sense::click());
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, theme::LINE);
        }
        let (text, border) = if typeface == current {
            (theme::TEXT, theme::TEXT)
        } else {
            (theme::MUTED, theme::LINE)
        };
        ui.painter().rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            theme::button_font(),
            text,
        );
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.clicked() && typeface != current {
            chosen = Some(typeface);
        }
        if take_focus && typeface == current {
            response.request_focus();
        }
        if response.has_focus() {
            focused = Some(response);
        }
    }
    // Last, so that nothing is drawn over the outline.
    if let Some(response) = focused {
        focus_outline(ui, &response);
    }
    chosen
}

fn link_button(ui: &mut Ui, label: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_uppercase(),
        theme::button_font(),
        Color32::PLACEHOLDER,
    );
    let size = galley.size() + Vec2::new(0.0, 6.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();
    let colour = if hovered { theme::TEXT } else { theme::BEAK };
    ui.painter()
        .galley(rect.left_top() + Vec2::new(0.0, 3.0), galley, colour);
    if hovered {
        let y = rect.bottom() - 2.0;
        ui.painter()
            .hline(rect.left()..=rect.right(), y, Stroke::new(1.0, theme::TEXT));
        ui.ctx().request_repaint();
    }
    focus_outline(ui, &response);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Southern Cross plus "Aotearoa New Zealand", per style guide §5.5.
fn nz_mark(ui: &mut Ui) {
    let height = 22.0;
    let width = height * 24.0 / 30.0;
    let text_width = 150.0;
    let (rect, _response) =
        ui.allocate_exact_size(Vec2::new(width + 8.0 + text_width, height), Sense::hover());
    let painter = ui.painter_at(rect);
    let stars: [[f32; 20]; 4] = [
        [
            12.0, 0.6, 12.8, 2.9, 15.2, 2.9, 13.2, 4.4, 14.0, 6.8, 12.0, 5.3, 10.0, 6.8, 10.8, 4.4,
            8.8, 2.9, 11.2, 2.9,
        ],
        [
            4.5, 10.1, 5.3, 12.4, 7.7, 12.4, 5.7, 13.9, 6.5, 16.3, 4.5, 14.8, 2.5, 16.3, 3.3, 13.9,
            1.3, 12.4, 3.7, 12.4,
        ],
        [
            19.0, 8.8, 19.6, 10.7, 21.6, 10.7, 20.0, 11.8, 20.6, 13.7, 19.0, 12.5, 17.4, 13.7,
            18.0, 11.8, 16.4, 10.7, 18.4, 10.7,
        ],
        [
            12.0, 21.7, 12.9, 24.3, 15.6, 24.3, 13.4, 25.9, 14.2, 28.6, 12.0, 27.0, 9.8, 28.6,
            10.6, 25.9, 8.4, 24.3, 11.1, 24.3,
        ],
    ];
    let scale = height / 30.0;
    for star in stars.iter() {
        let points: Vec<Pos2> = star
            .chunks(2)
            .map(|pair| Pos2::new(rect.min.x + pair[0] * scale, rect.min.y + pair[1] * scale))
            .collect();
        painter.add(egui::Shape::convex_polygon(
            points,
            theme::BEAK,
            egui::Stroke::NONE,
        ));
    }
    painter.text(
        Pos2::new(rect.min.x + width + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "AOTEAROA NEW ZEALAND",
        theme::label_font(),
        theme::MUTED,
    );
}

/// Hero barcode in Code 39, beak on black, with its text underneath.
fn barcode(ui: &mut Ui, text: &str, size: f32) {
    use egui::emath::GuiRounding as _;

    // Nine elements, three of them wide, and a narrow gap.
    const CHAR_MODULES: f32 = 16.0;
    let encoded = theme::code39(text);
    let modules = (encoded.len() as f32 * CHAR_MODULES - 1.0).max(1.0);
    // Narrow windows still get a quiet zone at each side, so it scans.
    let room = (ui.available_width() - 32.0).max(0.0);
    let module = (size * 0.03).min(room / modules);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(modules * module, size), Sense::hover());

    let pixels_per_point = ui.pixels_per_point();
    let snap = |value: f32| value.round_to_pixels(pixels_per_point);
    let bars = Rangef::new(snap(rect.top()), snap(rect.top() + size * 0.59));
    let font = FontId::new(module * 11.0, FontFamily::Name(theme::FONT_MONO.into()));
    for (i, (c, widths)) in encoded.iter().enumerate() {
        let left = rect.left() + i as f32 * CHAR_MODULES * module;
        let mut x = left;
        for (element, width) in widths.iter().enumerate() {
            let end = x + width * module;
            if element % 2 == 0 {
                ui.painter().rect_filled(
                    Rect::from_x_y_ranges(snap(x)..=snap(end), bars),
                    CornerRadius::ZERO,
                    theme::BEAK,
                );
            }
            x = end;
        }
        if *c != '*' {
            ui.painter().text(
                Pos2::new((left + x) / 2.0, rect.top() + size * 0.8),
                Align2::CENTER_CENTER,
                c,
                font.clone(),
                theme::BEAK,
            );
        }
    }
}

/// Space around the text of a button, both sides together.
const NB_BUTTON_PADDING: Vec2 = Vec2::new(28.0, 18.0);

/// Square, flat button per style guide §5.6.
fn nb_button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let text = label.to_uppercase();
    // A placeholder, so the colour chosen below applies when it is painted.
    let galley = ui
        .painter()
        .layout_no_wrap(text, theme::button_font(), Color32::PLACEHOLDER);
    let size = galley.size() + NB_BUTTON_PADDING;
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();
    let (bg, fg) = if primary {
        if hovered {
            (theme::TEXT, theme::BLACK)
        } else {
            (theme::BEAK, theme::BLACK)
        }
    } else if hovered {
        (theme::BEAK, theme::BLACK)
    } else {
        (theme::BLACK, theme::BEAK)
    };
    let stroke = if primary && hovered {
        theme::TEXT
    } else {
        theme::BEAK
    };
    ui.painter().rect_filled(rect, CornerRadius::ZERO, bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
    let text_pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(text_pos, galley, fg);
    focus_outline(ui, &response);
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if hovered {
        ui.ctx().request_repaint();
    }
    response
}

fn body_text(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .font(theme::body_font(theme::BODY_SIZE))
            .color(theme::TEXT),
    );
}

// -- the page --------------------------------------------------------------

/// Blocks whose heights are added up together, so that finding a place in a
/// chapter is a search over the sums and then over one of these runs.
const RUN: usize = 128;

/// What the height of a block depends on, besides its content.
#[derive(Clone, Copy, PartialEq)]
struct LayoutInputs {
    width: f32,
    prefs: LayoutPrefs,
    pixels_per_point: f32,
}

/// Where to scroll to.
#[derive(Clone, Copy)]
enum Target {
    /// A place in the terms of `ReaderState::fraction`.
    Fraction(f32),
    /// Just above a block.
    Block(usize),
}

/// The heights of a chapter's blocks and the place at the top of the view.
///
/// Only blocks near the view are laid out. The place is kept as a block and a
/// distance into it, so it stays put when the heights of others turn out to be
/// different from their estimates. Offsets are in points from the top of the
/// chapter, and are only as good as the heights above them.
#[derive(Default)]
struct PageLayout {
    /// What the heights were measured with. `None` before the first drawing.
    inputs: Option<LayoutInputs>,
    /// Height of each block with the space around it, or if that has not been
    /// measured, an estimate as a negative number.
    heights: Vec<f32>,
    /// Sum of the heights in each run.
    sums: Vec<f64>,
    /// Offset of the first block in each run.
    starts: Vec<f64>,
    starts_are_stale: bool,
    /// The block at the top of the view, and how much of it is above that.
    top: usize,
    above: f32,
    /// The place that was drawn last, and `above` rounded to whole pixels then.
    drawn: Option<(usize, f32, f32)>,
    /// Offset of the view as of the last frame, and the largest it can be.
    offset: f32,
    max_offset: f32,
    /// Offset to give to the scroll area in the next frame, which differs from
    /// `offset` by how far the reader has scrolled.
    scroll: f32,
    /// Whether the offset has changed without the view moving.
    is_corrected: bool,
    /// How far to scroll in the next frame.
    nudge: f32,
    /// The next block to measure, if it needs that, and how many are left.
    next: usize,
    unchecked: usize,
    progress: f32,
    /// Blocks laid out in the last frame.
    laid_out: usize,
}

impl PageLayout {
    /// Take the heights as estimates from now on, keeping the place.
    fn forget_heights(&mut self, inputs: LayoutInputs, blocks: &[Block]) {
        if self.inputs.is_none() {
            let last = blocks.len().saturating_sub(1);
            let estimate = |(i, block)| -> f32 {
                let height = estimated_height(block, &inputs.prefs, inputs.width);
                // Whole numbers add up exactly.
                -(height + space_around(i, last)).clamp(1.0, 1e6).round()
            };
            self.heights = blocks.iter().enumerate().map(estimate).collect();
        } else {
            for height in &mut self.heights {
                *height = -height.abs().max(1.0);
            }
        }
        let sum = |run: &[f32]| run.iter().map(|height| f64::from(height.abs())).sum();
        self.sums = self.heights.chunks(RUN).map(sum).collect();
        self.starts_are_stale = true;
        self.inputs = Some(inputs);
        self.drawn = None;
        self.next = self.top;
        self.unchecked = blocks.len();
    }

    fn height(&self, block: usize) -> f32 {
        self.heights[block].abs()
    }

    fn is_measured(&self, block: usize) -> bool {
        self.heights[block].is_sign_positive()
    }

    fn set_height(&mut self, block: usize, height: f32, is_final: bool) {
        let height = if is_final {
            // Adding zero makes a negative zero positive.
            height.max(0.0) + 0.0
        } else {
            -height.max(1.0)
        };
        let change = f64::from(height.abs()) - f64::from(self.height(block));
        self.heights[block] = height;
        if change != 0.0 {
            self.sums[block / RUN] += change;
            self.starts_are_stale = true;
        }
    }

    fn update_starts(&mut self) {
        if self.starts_are_stale {
            let mut start = 0.0;
            self.starts.clear();
            self.starts.extend(self.sums.iter().map(|sum| {
                start += sum;
                start - sum
            }));
            self.starts_are_stale = false;
        }
    }

    /// Offset of a block. `update_starts` must have been called since the last
    /// change of a height.
    fn start(&self, block: usize) -> f64 {
        let run = block / RUN;
        let before = &self.heights[run * RUN..block];
        let start = self.starts.get(run).copied().unwrap_or_default();
        start + before.iter().map(|h| f64::from(h.abs())).sum::<f64>()
    }

    /// Offset of a block's own top, below the space above the first one.
    fn top_of(&self, block: usize) -> f64 {
        self.start(block) + f64::from(space_above(block))
    }

    fn total(&self) -> f64 {
        self.starts.last().copied().unwrap_or_default()
            + self.sums.last().copied().unwrap_or_default()
    }

    /// The block at an offset, and how far into the block it is.
    fn locate(&self, offset: f64) -> (usize, f32) {
        let run = self.starts.partition_point(|start| *start <= offset);
        let mut block = run.saturating_sub(1) * RUN;
        let mut left = offset - self.starts.get(run.saturating_sub(1)).unwrap_or(&0.0);
        while block + 1 < self.heights.len() && left >= f64::from(self.height(block)) {
            left -= f64::from(self.height(block));
            block += 1;
        }
        (block, left.max(0.0) as f32)
    }

    /// A place as a number of blocks from the top of the chapter.
    fn in_blocks(&self, block: usize, above: f32) -> f64 {
        let height = self.heights.get(block).map_or(0.0, |height| height.abs());
        let share = if height > 0.0 { above / height } else { 0.0 };
        block as f64 + f64::from(share.clamp(0.0, 1.0))
    }

    fn fraction(&self) -> f32 {
        let count = self.heights.len().max(1) as f64;
        (self.in_blocks(self.top, self.above) / count) as f32
    }
}

/// Space above the first block of the chapter, which counts as part of it.
fn space_above(block: usize) -> f32 {
    if block == 0 { CHAPTER_TOP } else { 0.0 }
}

/// Space above the first block of the chapter and below the last.
fn space_around(block: usize, last: usize) -> f32 {
    space_above(block) + if block == last { CHAPTER_END } else { 0.0 }
}

/// Draws the part of a chapter that is in view.
struct PageView<'a> {
    ui: &'a mut Ui,
    app: &'a mut ReaderApp,
    base: &'a str,
    chapter: usize,
    blocks: &'a [Block],
    tally: &'a mut DrawTally,
    page: &'a mut PageLayout,
    actions: Vec<LinkAction>,
}

impl PageView<'_> {
    /// Draw a frame and take up the height of the whole chapter. `viewport` is
    /// what the scroll area shows of it. Returns the offset that this was
    /// drawn for, without any overscroll.
    fn show(&mut self, viewport: Rect, target: Option<Target>) -> f32 {
        let started = Instant::now();
        let count = self.blocks.len();
        if count == 0 {
            self.ui.add_space(CHAPTER_TOP + CHAPTER_END);
            return self.page.offset;
        }
        let inputs = LayoutInputs {
            width: self.ui.available_width(),
            prefs: LayoutPrefs::of(&self.app.state),
            pixels_per_point: self.ui.pixels_per_point(),
        };
        if self.page.inputs != Some(inputs) {
            let is_new = self.page.inputs.is_none();
            let place = self.page.in_blocks(self.page.top, self.page.above);
            self.page.forget_heights(inputs, self.blocks);
            if !is_new {
                self.go_to(place);
            }
        }

        // egui works out the scrolling from the offset it was given.
        let view_height = viewport.height();
        let offset = viewport.min.y.clamp(0.0, self.page.max_offset);
        let overscroll = viewport.min.y - offset;
        let nudge = std::mem::take(&mut self.page.nudge);
        match target {
            Some(Target::Fraction(fraction)) => {
                let place = f64::from(fraction) * count as f64;
                // Undo the rounding of a place right at the top of a block.
                let nearest = place.round();
                let is_top = (place - nearest).abs() <= f64::from(f32::EPSILON) * count as f64;
                self.go_to(if is_top { nearest } else { place });
            }
            Some(Target::Block(block)) => {
                self.page.top = block;
                self.page.above = space_above(block);
                self.scroll_by(-ANCHOR_MARGIN, view_height);
            }
            None => self.scroll_by(offset - self.page.offset + nudge, view_height),
        }
        self.fill(view_height);
        self.draw(view_height, overscroll);

        // The scroll bar follows the pointer while it is dragged, so the
        // height of the chapter must not change under it. Any overscroll is
        // about to end by itself.
        if overscroll == 0.0 && !self.ui.input(|i| i.pointer.any_down()) {
            self.measure_more(started);
            if self.page.unchecked > 0 {
                self.ui.ctx().request_repaint();
            }
        }

        let page = &mut *self.page;
        page.update_starts();
        let place = page.start(page.top) + f64::from(page.above);
        let total = page.total();
        page.offset = place as f32;
        page.max_offset = (total - f64::from(view_height)).max(0.0) as f32;
        page.progress = if page.max_offset > 0.0 {
            let (block, above) = page.locate(total - f64::from(view_height));
            let end = page.in_blocks(block, above);
            (page.in_blocks(page.top, page.above) / end).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        // What is below the view is in its final place, but the scroll area
        // still counts what is above it as it was before this frame.
        self.ui.add_space(offset + (total - place) as f32);
        offset
    }

    /// Go to a place given as a number of blocks from the top of the chapter.
    fn go_to(&mut self, place: f64) {
        let last = self.blocks.len() - 1;
        let block = (place.max(0.0) as usize).min(last);
        self.measure(block);
        self.page.top = block;
        self.page.above = (place - block as f64) as f32 * self.page.height(block);
    }

    /// Move the view, measuring the blocks it passes. A long way is a jump by
    /// the estimated heights instead.
    fn scroll_by(&mut self, distance: f32, view_height: f32) {
        if distance == 0.0 {
            return;
        }
        if distance.abs() > MAX_WALK * view_height {
            self.page.update_starts();
            let from = self.page.start(self.page.top) + f64::from(self.page.above);
            let end = (self.page.total() - f64::from(view_height)).max(0.0);
            let to = (from + f64::from(distance)).clamp(0.0, end);
            let (block, above) = self.page.locate(to);
            self.go_to(self.page.in_blocks(block, above));
            return;
        }
        self.page.above += distance;
        while self.page.above < 0.0 && self.page.top > 0 {
            self.page.top -= 1;
            self.measure(self.page.top);
            self.page.above += self.page.height(self.page.top);
        }
        self.page.above = self.page.above.max(0.0);
        self.measure(self.page.top);
        while self.page.above >= self.page.height(self.page.top)
            && self.page.top + 1 < self.blocks.len()
        {
            self.page.above -= self.page.height(self.page.top);
            self.page.top += 1;
            self.measure(self.page.top);
        }
    }

    /// Measure the blocks in view, and move up if the chapter ends before the
    /// bottom of it.
    fn fill(&mut self, view_height: f32) {
        let mut room = view_height + self.page.above;
        for block in self.page.top..self.blocks.len() {
            if room <= 0.0 {
                return;
            }
            self.measure(block);
            room -= self.page.height(block);
        }
        if room > 0.0 {
            self.scroll_by(-room.min(view_height), view_height);
        }
    }

    /// Find the height of a block, if it is not known, without drawing it.
    fn measure(&mut self, block: usize) {
        if self.page.is_measured(block) {
            return;
        }
        if matches!(self.blocks[block], Block::Anchor(_)) {
            let last = self.blocks.len() - 1;
            self.page.set_height(block, space_around(block, last), true);
            return;
        }
        let id = Id::unique(("measured_block", self.chapter, block));
        self.lay_out(block, 0.0, UiBuilder::new().scope_id(id).invisible());
    }

    /// Lay out a block with its top at `y`, and note its height.
    fn lay_out(&mut self, block: usize, y: f32, builder: UiBuilder) {
        let area = self.ui.max_rect();
        let top = y + space_above(block);
        let rect = Rect::from_x_y_ranges(area.x_range(), top..=top.max(area.bottom()));
        let layout = Layout::top_down(Align::Min);
        let mut ui = self.ui.new_child(builder.max_rect(rect).layout(layout));
        self.tally.tables = 0;
        self.tally.waiting = false;
        let mut actions = draw_blocks(
            &mut ui,
            self.app,
            self.base,
            self.chapter,
            std::slice::from_ref(&self.blocks[block]),
            self.tally,
        );
        self.actions.append(&mut actions);
        let height = ui.cursor().top() - top + space_around(block, self.blocks.len() - 1);
        // Without its images the estimate is better.
        if !(self.tally.is_ahead && self.tally.waiting) {
            self.page.set_height(block, height, !self.tally.waiting);
        }
    }

    fn draw(&mut self, view_height: f32, overscroll: f32) {
        let view_top = self.ui.clip_rect().top();
        let pixels_per_point = self.ui.pixels_per_point();
        let (top, above) = (self.page.top, self.page.above);
        let rounded = match self.page.drawn {
            Some((drawn_top, drawn_above, rounded)) if (drawn_top, drawn_above) == (top, above) => {
                rounded
            }
            _ => {
                // The chapter as a whole sits on whole pixels, not each block.
                self.page.update_starts();
                let start = self.page.start(top);
                let origin = (f64::from(view_top) - start - f64::from(above))
                    .round_to_pixels(pixels_per_point)
                    .round_ui();
                (f64::from(view_top) - origin - start) as f32
            }
        };
        self.page.drawn = Some((top, above, rounded));

        let mut y = view_top - rounded - overscroll.round_to_pixels(pixels_per_point);
        for block in top..self.blocks.len() {
            if y >= view_top + view_height {
                break;
            }
            if let Block::Anchor(id) = &self.blocks[block] {
                let place = y + space_above(block);
                self.tally.anchors.entry(id.clone()).or_insert(place);
                self.measure(block);
            } else {
                // The same id in every frame, so that clicks work.
                let id = Id::unique(("block", self.chapter, block));
                self.lay_out(block, y, UiBuilder::new().scope_id(id));
            }
            y += self.page.height(block);
        }
    }

    /// Measure some of the blocks that have not been, from the view to the end
    /// of the chapter and then from its top. Those with images not read yet
    /// keep their estimates until they are near the view.
    fn measure_more(&mut self, started: Instant) {
        let mut measured = 0;
        while self.page.unchecked > 0 {
            let block = self.page.next;
            if !self.page.is_measured(block) {
                let is_enough = match self.app.measure_limit {
                    Some(limit) => measured >= limit,
                    // At least one, or a slow machine would never finish.
                    None => measured > 0 && started.elapsed() >= MEASURE_TIME,
                };
                if is_enough {
                    return;
                }
                self.tally.is_ahead = true;
                self.measure(block);
                self.tally.is_ahead = false;
                measured += 1;
            }
            self.page.next = (block + 1) % self.blocks.len();
            self.page.unchecked -= 1;
        }
    }
}

/// Note which top-level block the ids in a block are in.
fn find_anchors(block: &Block, index: usize, out: &mut Anchors) {
    match block {
        Block::Anchor(id) => {
            out.entry(id.clone()).or_insert(index);
        }
        Block::Piece(piece) => find_anchors(&piece.block, index, out),
        Block::Quote(inner) => inner.iter().for_each(|b| find_anchors(b, index, out)),
        Block::List { items, .. } => {
            let blocks = items.iter().flatten();
            blocks.for_each(|b| find_anchors(b, index, out));
        }
        Block::Table { rows, .. } => {
            let blocks = rows.iter().flatten().flatten();
            blocks.for_each(|b| find_anchors(b, index, out));
        }
        _ => {}
    }
}

/// About how much memory a block takes, with everything in it.
fn memory_used(block: &Block) -> usize {
    let inlines_use = |inlines: &Vec<Inline>| -> usize {
        let text = inlines.iter().map(|inline| match inline {
            Inline::Text { text, href, .. } => text.len() + href.as_ref().map_or(0, String::len),
            Inline::Image { src, alt } => src.len() + alt.len(),
            Inline::Break => 0,
        });
        inlines.len() * size_of::<Inline>() + text.sum::<usize>()
    };
    size_of::<Block>()
        + match block {
            Block::Heading { inlines, .. } | Block::Paragraph { inlines, .. } => {
                inlines_use(inlines)
            }
            Block::List { items, .. } => {
                items.len() * size_of::<Vec<Block>>()
                    + items.iter().flatten().map(memory_used).sum::<usize>()
            }
            Block::Quote(inner) => inner.iter().map(memory_used).sum(),
            Block::Pre(text) => text.len(),
            Block::Image { src, alt } => src.len() + alt.len(),
            Block::Table { rows, .. } => {
                let cells = rows.iter().flatten();
                cells.clone().count() * size_of::<Vec<Block>>()
                    + cells.flatten().map(memory_used).sum::<usize>()
            }
            Block::Anchor(id) => id.len(),
            Block::Piece(piece) => size_of::<Seams>() + memory_used(&piece.block),
            Block::Rule => 0,
        }
}

/// A guess at the height of a block in a column this wide, to go by until it
/// is measured. It has to be quick more than it has to be right.
fn estimated_height(block: &Block, prefs: &LayoutPrefs, width: f32) -> f32 {
    /// Usual width of a character, in multiples of the font size.
    const CHARACTER: f32 = 0.5;
    let line = prefs.font_size * prefs.line_height;
    let per_line = (width / (prefs.font_size * CHARACTER)).max(4.0);
    let text_height = |inlines: &[Inline]| {
        let mut rows = 0.0;
        let mut length = 0;
        for inline in inlines {
            match inline {
                Inline::Text { text, .. } => length += text.len(),
                Inline::Break => {
                    rows += (length as f32 / per_line).ceil().max(1.0);
                    length = 0;
                }
                Inline::Image { .. } => rows += 8.0,
            }
        }
        (rows + (length as f32 / per_line).ceil()) * line
    };
    let blocks_height = |blocks: &[Block], width: f32| -> f32 {
        let heights = blocks.iter().map(|b| estimated_height(b, prefs, width));
        heights.sum()
    };
    match block {
        Block::Heading { inlines, .. } => text_height(inlines) * 1.3 + 27.0,
        Block::Paragraph { inlines, .. } => text_height(inlines) + 13.0,
        Block::List { items, .. } => {
            let width = width - MARKER_WIDTH;
            let heights = items
                .iter()
                .map(|item| blocks_height(item, width).max(line));
            heights.sum()
        }
        Block::Quote(inner) => blocks_height(inner, width - 20.0),
        Block::Pre(text) => {
            let rows = text.len() as f32 / per_line;
            rows.max(text.bytes().filter(|b| *b == b'\n').count() as f32) * line
        }
        Block::Image { .. } => 300.0,
        Block::Rule => 26.0,
        Block::Table { rows, .. } => {
            let row_height = |row: &Vec<Vec<Block>>| {
                let width = width / row.len().max(1) as f32;
                let heights = row.iter().map(|cell| blocks_height(cell, width));
                heights.fold(0.0, f32::max) + TABLE_GAP.y
            };
            rows.iter().map(row_height).sum()
        }
        Block::Anchor(_) => 0.0,
        Block::Piece(piece) => estimated_height(&piece.block, prefs, width),
    }
}

// -- chapter drawing ------------------------------------------------------

/// Narrowest width text or an image is laid out at, however deeply nested.
const MIN_TEXT_WIDTH: f32 = 40.0;
/// Narrowest marker column in a list.
const MARKER_WIDTH: f32 = 28.0;
/// Space after a paragraph.
const PARAGRAPH_GAP: f32 = 10.0;
/// Space between table columns, and between table rows.
const TABLE_GAP: Vec2 = Vec2::new(16.0, 8.0);
/// Text beyond this many characters does not widen a table column further.
const MAX_COLUMN_WEIGHT: usize = 60;

/// Character range of a link in a laid-out text, and its target.
type LinkRange<'a> = (Range<usize>, &'a str);

/// Size of superscript and subscript text, next to the text around it.
const SCRIPT_SCALE: f32 = 0.7;
/// How far superscript is raised and subscript lowered, in multiples of the
/// surrounding font size.
const SUPERSCRIPT_RAISE: f32 = 0.35;
const SUBSCRIPT_DROP: f32 = 0.15;
/// Where lines are drawn, in multiples of the font size: an underline below the
/// baseline, and a strikethrough above it.
const UNDERLINE_DROP: f32 = 0.14;
const STRIKE_RAISE: f32 = 0.27;

/// Lines to draw along part of a laid-out text. egui places its own by the
/// height of the whole line, which is too low when lines are spaced out.
struct TextLines {
    chars: Range<usize>,
    font_size: f32,
    underline: Option<egui::Color32>,
    strike: bool,
}

/// Part of an inline run: text to lay out, or an image drawn as a block.
#[derive(Debug)]
enum Segment<'a> {
    Text(&'a [Inline]),
    Image { src: &'a str, alt: &'a str },
}

/// Split an inline run at its images. Blank text is dropped, and so is a line
/// break right beside an image, because the image already ends the line.
fn split_at_images(inlines: &[Inline]) -> Vec<Segment<'_>> {
    let mut segments = Vec::new();
    let mut after_image = false;
    for piece in inlines.split_inclusive(|inline| matches!(inline, Inline::Image { .. })) {
        let (mut text, image) = match piece.split_last() {
            Some((Inline::Image { src, alt }, text)) => (text, Some(Segment::Image { src, alt })),
            _ => (piece, None),
        };
        if after_image && let [Inline::Break, rest @ ..] = text {
            text = rest;
        }
        if image.is_some()
            && let [rest @ .., Inline::Break] = text
        {
            text = rest;
        }
        let has_text = text
            .iter()
            .any(|inline| matches!(inline, Inline::Text { text, .. } if !text.trim().is_empty()));
        if has_text {
            segments.push(Segment::Text(text));
        }
        after_image = image.is_some();
        segments.extend(image);
    }
    segments
}

/// Keep a font size from the book within what egui can lay out.
fn safe_font_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(4.0, 200.0)
    } else {
        theme::BODY_SIZE
    }
}

/// egui drops leading space from every row that is not plainly left-aligned.
/// An invisible character in front of the space makes it count as text.
/// Returns how many characters were put in front.
fn keep_first_indent(job: &mut egui::text::LayoutJob) -> usize {
    const WORD_JOINER: char = '\u{2060}';
    let Some(first) = job.sections.first() else {
        return 0;
    };
    if first.leading_space == 0.0 {
        return 0;
    }
    let format = first.format.clone();
    let len = WORD_JOINER.len_utf8();
    job.text.insert(0, WORD_JOINER);
    for section in &mut job.sections {
        section.byte_range.start.0 += len;
        section.byte_range.end.0 += len;
    }
    job.sections.insert(
        0,
        egui::text::LayoutSection {
            leading_space: 0.0,
            byte_range: egui::text::ByteIndex(0)..egui::text::ByteIndex(len),
            format,
        },
    );
    1
}

/// Split off the space in front of a run. The converter puts the space between
/// two runs at the start of the second, so it gets only the code font, lines,
/// link and position that the run before has too.
fn split_space<'a>(
    text: &'a str,
    style: SpanStyle,
    href: Option<&'a str>,
    previous: Option<&Inline>,
) -> [(&'a str, SpanStyle, Option<&'a str>); 2] {
    let rest = text.trim_start_matches(' ');
    let (space, rest) = text.split_at(text.len() - rest.len());
    let (before, href_before) = match previous {
        Some(Inline::Text { style, href, .. }) => (*style, href.as_deref()),
        _ => (SpanStyle::default(), None),
    };
    let space_style = SpanStyle {
        code: style.code && before.code,
        underline: style.underline && before.underline,
        strike: style.strike && before.strike,
        superscript: style.superscript && before.superscript,
        subscript: style.subscript && before.subscript,
        ..style
    };
    let space_href = href.filter(|_| href == href_before);
    if space_style == style && space_href == href {
        [(text, style, href), ("", style, None)]
    } else {
        [(space, space_style, space_href), (rest, style, href)]
    }
}

/// Line height and alignment that put superscript or subscript text at the
/// right height in a line of `parent` text. egui centres text in its own line
/// height, so that decides where the baseline falls. Never taller than the
/// line itself.
fn script_line(
    ctx: &Context,
    parent: &FontId,
    script: &FontId,
    parent_line: f32,
    superscript: bool,
) -> (f32, Align) {
    let metrics = |font: &FontId| {
        let galley = ctx.fonts_mut(|f| f.layout_no_wrap("x".to_owned(), font.clone(), theme::TEXT));
        let glyph = galley.rows.first().and_then(|row| row.glyphs.first());
        glyph.map_or((font.size, font.size), |g| (g.font_ascent, g.font_height))
    };
    let (parent_ascent, parent_height) = metrics(parent);
    let (ascent, height) = metrics(script);
    let baseline = parent_ascent + 0.5 * (parent_line - parent_height);
    let (line, valign) = if superscript {
        let target = baseline - SUPERSCRIPT_RAISE * parent.size;
        (height + 2.0 * (target - ascent), Align::TOP)
    } else {
        let target = baseline + SUBSCRIPT_DROP * parent.size;
        (
            2.0 * (ascent + parent_line - target) - height,
            Align::BOTTOM,
        )
    };
    (line.min(parent_line).max(1.0), valign)
}

/// Draw underlines and strikethroughs next to the glyphs they belong to.
fn paint_text_lines(ui: &Ui, galley: &egui::Galley, lines: &[TextLines], origin: Pos2) {
    let clip = ui.clip_rect();
    let paint = |left: f32, right: f32, mut y: f32, colour| {
        let stroke = Stroke::new(1.0, colour);
        stroke.round_center_to_pixel(ui.pixels_per_point(), &mut y);
        ui.painter().hline(left..=right, y, stroke);
    };
    // Both are in reading order, so one pass over each is enough.
    let mut lines = lines.iter().peekable();
    let mut index = 0;
    for row in &galley.rows {
        let start = origin + row.pos.to_vec2();
        let visible = start.y <= clip.bottom() && start.y + row.size.y >= clip.top();
        // The line being drawn along this row: left, right, height and colour.
        let mut open: [Option<(f32, f32, f32, egui::Color32)>; 2] = [None, None];
        for (i, glyph) in row.glyphs.iter().enumerate() {
            while lines.next_if(|line| line.chars.end <= index + i).is_some() {}
            let line = lines
                .peek()
                .filter(|line| line.chars.contains(&(index + i)));
            let wanted = |line: &&TextLines| {
                let baseline = start.y + glyph.pos.y;
                [
                    line.underline
                        .map(|colour| (baseline + UNDERLINE_DROP * line.font_size, colour)),
                    line.strike
                        .then_some((baseline - STRIKE_RAISE * line.font_size, theme::TEXT)),
                ]
            };
            let wanted = line.map_or([None, None], wanted);
            for (open, wanted) in open.iter_mut().zip(wanted) {
                let blank = glyph.chr.is_whitespace();
                let left = start.x + glyph.pos.x;
                let right = start.x + glyph.max_x();
                match (open.as_mut(), wanted) {
                    (Some(line), Some((y, colour))) if line.2 == y && line.3 == colour => {
                        // A space only counts once more text follows it.
                        if !blank {
                            line.1 = right;
                        }
                    }
                    _ => {
                        if let Some((left, right, y, colour)) = open.take()
                            && visible
                        {
                            paint(left, right, y, colour);
                        }
                        *open = wanted
                            .filter(|_| !blank)
                            .map(|(y, colour)| (left, right, y, colour));
                    }
                }
            }
        }
        if visible {
            for (left, right, y, colour) in open.into_iter().flatten() {
                paint(left, right, y, colour);
            }
        }
        index += row.char_count_including_newline().0;
    }
}

/// The link under `pos`, which is relative to the galley's origin. The whole
/// height of a line counts, so small footnote markers are easy to hit.
fn link_at<'a>(galley: &egui::Galley, links: &[LinkRange<'a>], pos: Pos2) -> Option<&'a str> {
    let mut row_start = 0;
    for row in &galley.rows {
        if (row.min_y()..row.max_y()).contains(&pos.y) {
            let x = pos.x - row.pos.x;
            let mut glyphs = row.glyphs.iter().enumerate().peekable();
            while let Some((i, glyph)) = glyphs.next() {
                // Justified text has gaps between glyphs; each gap belongs to
                // the glyph before it.
                let right = glyphs
                    .peek()
                    .map_or(glyph.max_x(), |(_, next)| next.pos.x.max(glyph.max_x()));
                if (glyph.pos.x..right).contains(&x) {
                    let index = row_start + i;
                    return links
                        .iter()
                        .find(|(range, _)| range.contains(&index))
                        .map(|(_, href)| *href);
                }
            }
            return None;
        }
        row_start += row.char_count_including_newline().0;
    }
    None
}

fn link_action(href: &str) -> LinkAction {
    let external = ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| after_scheme(href, scheme).is_some());
    if external {
        LinkAction::External(href.to_owned())
    } else {
        LinkAction::Internal(href.to_owned())
    }
}

/// The rest of `url` if it starts with `scheme`, in any mix of case.
fn after_scheme<'a>(url: &'a str, scheme: &str) -> Option<&'a str> {
    let (start, rest) = url.split_at_checked(scheme.len())?;
    start.eq_ignore_ascii_case(scheme).then_some(rest)
}

/// The address to give the operating system for a link in a book, or `None`
/// if the link must not leave the app.
fn external_url(url: &str) -> Option<String> {
    if url.len() > MAX_LINK_BYTES || url.chars().any(char::is_control) {
        return None;
    }
    let url = if let Some(address) = after_scheme(url, "mailto:") {
        // Leave out any subject, text, extra recipients or attachments.
        let address = address.split('?').next().unwrap_or_default();
        if address.trim().is_empty() {
            return None;
        }
        format!("mailto:{address}")
    } else if after_scheme(url, "http://").is_some() || after_scheme(url, "https://").is_some() {
        url.to_owned()
    } else {
        return None;
    };
    // These could end the argument on the command line of a browser or mail app.
    Some(url.replace('"', "%22").replace(' ', "%20"))
}

/// Where a link leads, to show beside the pointer.
fn link_label(href: &str) -> String {
    let destination = match link_action(href) {
        LinkAction::External(url) => match external_url(&url) {
            Some(url) => without_user_info(url),
            None => return "This link cannot be opened".to_owned(),
        },
        LinkAction::Internal(target) => target,
    };
    shorten(&destination, MAX_LINK_LABEL).replace(char::is_control, " ")
}

/// Drop the `name@` in front of a web address's host, which can be made to
/// look like the host itself.
fn without_user_info(url: String) -> String {
    for scheme in ["http://", "https://"] {
        if let Some(rest) = after_scheme(&url, scheme) {
            // Browsers ignore extra slashes, and read `\` as a slash.
            let rest = rest.trim_start_matches(['/', '\\']);
            let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
            if let Some(at) = rest[..end].rfind('@') {
                return format!("{scheme}{}", &rest[at + 1..]);
            }
        }
    }
    url
}

/// Width of a list's marker column, given the widths of its markers.
fn marker_column_width(markers: impl IntoIterator<Item = f32>) -> f32 {
    markers
        .into_iter()
        .filter(|width| width.is_finite())
        .fold(MARKER_WIDTH, f32::max)
}

/// Length of the longest cell in each column, up to `MAX_COLUMN_WEIGHT`.
fn column_weights(rows: &[Vec<Vec<Block>>]) -> Vec<usize> {
    let mut weights = Vec::new();
    for row in rows {
        if weights.len() < row.len() {
            weights.resize(row.len(), 0);
        }
        for (weight, cell) in weights.iter_mut().zip(row) {
            *weight = cell_length(cell).max(*weight);
        }
    }
    weights
}

/// Text length of a table cell, up to `MAX_COLUMN_WEIGHT`. Images and nested
/// blocks count as long text.
fn cell_length(cell: &[Block]) -> usize {
    let mut longest = 0;
    for block in cell {
        if matches!(block, Block::Anchor(_)) {
            continue;
        }
        let (Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. }) = block else {
            return MAX_COLUMN_WEIGHT;
        };
        let mut length = 0;
        for inline in inlines {
            length += match inline {
                Inline::Text { text, .. } => text.chars().take(MAX_COLUMN_WEIGHT).count(),
                Inline::Break => 1,
                Inline::Image { .. } => MAX_COLUMN_WEIGHT,
            };
            if length >= MAX_COLUMN_WEIGHT {
                return MAX_COLUMN_WEIGHT;
            }
        }
        longest = longest.max(length);
    }
    longest
}

/// Share `available` between columns by weight, each at least `min` wide. The
/// result is wider than `available` when there are too many columns to fit.
fn column_widths(weights: &[usize], available: f32, min: f32) -> Vec<f32> {
    let count = weights.len() as f32;
    let gaps = TABLE_GAP.x * (count - 1.0).max(0.0);
    let spare = available - gaps - min * count;
    let spare = if spare.is_finite() {
        spare.max(0.0)
    } else {
        0.0
    };
    // Even an empty column takes a small share.
    let weight = |weight: usize| weight.clamp(4, MAX_COLUMN_WEIGHT) as f32;
    let total: f32 = weights.iter().map(|w| weight(*w)).sum();
    weights
        .iter()
        .map(|w| min + spare * weight(*w) / total.max(1.0))
        .collect()
}

/// Width of a whole table, including the gaps between columns.
fn table_width(widths: &[f32]) -> f32 {
    widths.iter().sum::<f32>() + TABLE_GAP.x * widths.len().saturating_sub(1) as f32
}

fn draw_blocks(
    ui: &mut Ui,
    app: &mut ReaderApp,
    base: &str,
    chapter: usize,
    blocks: &[Block],
    tally: &mut DrawTally,
) -> Vec<LinkAction> {
    let mut view = DrawView {
        ui,
        app,
        base,
        chapter,
        tally,
        actions: Vec::new(),
        indent: 0.0,
        depth: 0,
    };
    view.blocks(blocks);
    view.actions
}

struct DrawView<'a> {
    ui: &'a mut Ui,
    app: &'a mut ReaderApp,
    base: &'a str,
    chapter: usize,
    tally: &'a mut DrawTally,
    actions: Vec<LinkAction>,
    indent: f32,
    /// How many lists, quotes and tables this is inside.
    depth: usize,
}

impl DrawView<'_> {
    fn blocks(&mut self, blocks: &[Block]) {
        if self.depth > MAX_DEPTH {
            return;
        }
        for block in blocks {
            if block.is_empty() {
                continue;
            }
            self.block(block, &Seams::default());
        }
    }

    /// Take back the space egui adds after everything, so that the next piece
    /// of the same block follows on directly.
    fn close_seam(&mut self) {
        let spacing = self.ui.spacing().item_spacing.y;
        self.ui.add_space(-spacing);
    }

    fn block(&mut self, block: &Block, seams: &Seams) {
        self.tally.blocks += 1;
        match block {
            Block::Piece(piece) => self.block(&piece.block, &piece.seams),
            Block::Heading {
                level,
                inlines,
                align,
            } => {
                let scale = match level {
                    1 => 1.6,
                    2 => 1.35,
                    3 => 1.2,
                    4 => 1.1,
                    5 => 1.0,
                    _ => 0.95,
                };
                if !seams.above {
                    self.ui.add_space(16.0);
                }
                self.paragraph(inlines, *align, 0.0, scale, true);
                if seams.below {
                    self.close_seam();
                } else {
                    self.ui.add_space(8.0);
                }
            }
            Block::Paragraph {
                inlines,
                align,
                first_indent_em,
            } => {
                let first_indent = first_indent_em * self.app.state.font_size;
                self.paragraph(inlines, *align, first_indent, 1.0, false);
                if seams.below {
                    self.close_seam();
                } else {
                    self.ui.add_space(PARAGRAPH_GAP);
                }
            }
            Block::List {
                ordered,
                start,
                items,
            } => {
                if !seams.above {
                    self.ui.add_space(6.0);
                }
                let font_size = self.app.state.font_size;
                let line_height = self.app.state.line_height;
                let typeface = self.app.state.typeface;
                let lay_out = |marker: String| {
                    let marker = egui::text::LayoutJob::single_section(
                        marker,
                        egui::text::TextFormat {
                            font_id: theme::reading_font(typeface, font_size),
                            color: theme::MUTED,
                            line_height: Some(font_size * line_height),
                            ..Default::default()
                        },
                    );
                    self.ui.ctx().fonts_mut(|f| f.layout_job(marker))
                };
                let markers: Vec<_> = (0..if *ordered { items.len() } else { 0 })
                    .map(|i| lay_out(format!("{}.", start.saturating_add(i as u64))))
                    .collect();
                let mut marker_width = marker_column_width(markers.iter().map(|m| m.size().x));
                if let Some(last) = seams.last_number.filter(|_| *ordered) {
                    // The same in every piece: room for as many of any digit.
                    let digits = last.to_string().len();
                    let widest = ('0'..='9')
                        .map(|digit| lay_out(digit.to_string().repeat(digits) + ".").size().x);
                    marker_width = marker_column_width(widest);
                }
                for (i, item) in items.iter().enumerate() {
                    // An item that began in the piece before has its marker there.
                    let has_marker = i > 0 || !seams.inside_above;
                    let indent = self.indent;
                    let app = &mut *self.app;
                    let base = self.base;
                    let chapter = self.chapter;
                    let tally = &mut *self.tally;
                    let depth = self.depth;
                    let mut item_actions = Vec::new();
                    let ui = &mut *self.ui;
                    ui.horizontal_top(|ui| {
                        ui.add_space(indent);
                        if let Some(marker) = markers.get(i) {
                            let (rect, _) = ui.allocate_exact_size(
                                Vec2::new(marker_width, marker.size().y),
                                Sense::hover(),
                            );
                            let pos = Pos2::new(rect.right() - marker.size().x, rect.top());
                            if has_marker {
                                ui.painter().galley(pos, marker.clone(), theme::MUTED);
                            }
                        } else {
                            let line = font_size * line_height;
                            let (rect, _) = ui
                                .allocate_exact_size(Vec2::new(MARKER_WIDTH, line), Sense::hover());
                            // Level with the middle of the small letters.
                            let middle = rect.top() + line * 0.5 + font_size * 0.05;
                            if has_marker {
                                ui.painter().rect_filled(
                                    Rect::from_center_size(
                                        Pos2::new(rect.left() + 5.0, middle),
                                        Vec2::splat(4.0),
                                    ),
                                    CornerRadius::ZERO,
                                    theme::MUTED,
                                );
                            }
                        }
                        ui.vertical(|ui| {
                            let mut view = DrawView {
                                ui,
                                app,
                                base,
                                chapter,
                                tally,
                                actions: Vec::new(),
                                indent: 0.0,
                                depth: depth + 1,
                            };
                            view.blocks(item);
                            item_actions = view.actions;
                        });
                    });
                    self.actions.append(&mut item_actions);
                }
                if seams.inside_below {
                    self.close_seam();
                } else {
                    // With nothing to add, this still keeps the space that
                    // separates two items if it is at the end of a quote.
                    self.ui.add_space(if seams.below { 0.0 } else { 6.0 });
                }
            }
            Block::Quote(inner) => {
                if !seams.above {
                    self.ui.add_space(8.0);
                }
                let top = self.ui.cursor().min.y;
                let indent = self.indent;
                let app = &mut *self.app;
                let base = self.base;
                let chapter = self.chapter;
                let tally = &mut *self.tally;
                let depth = self.depth;
                let mut inner_actions = Vec::new();
                let ui = &mut *self.ui;
                let row = ui.horizontal_top(|ui| {
                    ui.add_space(indent + 20.0);
                    ui.vertical(|ui| {
                        let mut view = DrawView {
                            ui,
                            app,
                            base,
                            chapter,
                            tally,
                            actions: Vec::new(),
                            indent: 0.0,
                            depth: depth + 1,
                        };
                        view.blocks(inner);
                        inner_actions = view.actions;
                    });
                });
                // Stop level with the text, not after the last paragraph's gap.
                let last = inner.last().map(|block| match block {
                    Block::Piece(piece) => &piece.block,
                    block => block,
                });
                let gap = match last {
                    Some(Block::Paragraph { .. }) if !seams.below => PARAGRAPH_GAP,
                    _ => 0.0,
                };
                let bottom = (row.response.rect.bottom() - gap).max(top);
                let x = self.ui.min_rect().left() + indent + 10.0;
                self.ui
                    .painter()
                    .vline(x, top..=bottom, Stroke::new(1.0, theme::LINE));
                self.actions.append(&mut inner_actions);
                if seams.below {
                    self.close_seam();
                } else {
                    self.ui.add_space(8.0);
                }
            }
            Block::Pre(text) => {
                if !seams.above {
                    self.ui.add_space(8.0);
                }
                self.ui.add_space(self.indent);
                self.ui.label(
                    RichText::new(text)
                        .font(FontId::new(
                            self.app.state.font_size * 0.85,
                            FontFamily::Name(theme::FONT_MONO.into()),
                        ))
                        .color(theme::TEXT),
                );
                if seams.below {
                    self.close_seam();
                } else {
                    self.ui.add_space(8.0);
                }
            }
            Block::Image { src, alt } => {
                self.ui.add_space(8.0);
                self.image(src, alt);
                self.ui.add_space(8.0);
            }
            Block::Rule => {
                self.ui.add_space(12.0);
                let rect = self.ui.available_rect_before_wrap();
                let y = rect.top() + 1.0;
                self.ui.painter().hline(
                    rect.left() + self.indent..=rect.right(),
                    y,
                    Stroke::new(1.0, theme::LINE),
                );
                self.ui.add_space(14.0);
            }
            Block::Table { rows, header_rows } => {
                if !seams.above {
                    self.ui.add_space(8.0);
                }
                self.table(rows, *header_rows, seams);
                if seams.inside_below {
                    self.close_seam();
                } else if seams.below {
                    self.close_seam();
                    self.ui.add_space(TABLE_GAP.y);
                } else {
                    self.ui.add_space(8.0);
                }
            }
            // While measuring, it is not where it will be drawn.
            Block::Anchor(id) if self.ui.is_visible() => {
                let top = self.ui.cursor().top();
                self.tally.anchors.entry(id.clone()).or_insert(top);
            }
            Block::Anchor(_) => {}
        }
    }

    fn table(&mut self, rows: &[Vec<Vec<Block>>], header_rows: usize, seams: &Seams) {
        let available = self.ui.available_width() - self.indent;
        let min = (self.app.state.font_size * 4.0).max(80.0);
        let widths = match &seams.columns {
            Some(weights) => column_widths(weights, available, min),
            None => column_widths(&column_weights(rows), available, min),
        };
        self.tally.tables = self.tally.tables.wrapping_add(1);
        if table_width(&widths) <= available + 1.0 {
            self.table_rows(rows, header_rows, &widths);
            return;
        }

        let app = &mut *self.app;
        let base = self.base;
        let chapter = self.chapter;
        let id = ("table", chapter, self.tally.tables);
        let tally = &mut *self.tally;
        let depth = self.depth;
        let mut actions = Vec::new();
        let mut add_rows = |ui: &mut Ui| {
            let mut view = DrawView {
                ui,
                app,
                base,
                chapter,
                tally,
                actions: Vec::new(),
                indent: 0.0,
                depth,
            };
            view.table_rows(rows, header_rows, &widths);
            // Room for the scroll bar, which floats over the content.
            if !seams.below {
                view.ui.add_space(12.0);
            }
            actions = view.actions;
        };
        if !self.ui.is_visible() {
            // While measuring, only the height matters. A scroll area would
            // leave its state behind for every such table in the chapter.
            let mut child = self.ui.new_child(UiBuilder::new());
            add_rows(&mut child);
            let mut rect = self.ui.available_rect_before_wrap();
            rect.max.y = child.min_rect().bottom();
            self.ui.advance_cursor_after_rect(rect);
            return;
        }
        let mut area = ScrollArea::horizontal().id_salt(id);
        // The pieces of a table scroll sideways together.
        let shared = seams.columns.as_ref().map(|columns| {
            let id = Id::unique(("table_offset", Arc::as_ptr(columns).cast::<u8>() as usize));
            let offset: f32 = self.ui.data(|data| data.get_temp(id)).unwrap_or_default();
            (id, offset)
        });
        if let Some((_, offset)) = shared {
            area = area.horizontal_scroll_offset(offset);
        }
        if seams.below {
            // Only the last has room for the bar.
            area = area.scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden);
        }
        let output = area.show(self.ui, add_rows);
        if let Some((id, offset)) = shared {
            let scrolled = output.state.clamped_offset().x;
            if scrolled != offset {
                self.ui.data_mut(|data| data.insert_temp(id, scrolled));
                self.ui.ctx().request_repaint();
            }
        }
        self.actions.append(&mut actions);
    }

    fn table_rows(&mut self, rows: &[Vec<Vec<Block>>], header_rows: usize, widths: &[f32]) {
        let origin = self.ui.available_rect_before_wrap().min + Vec2::new(self.indent, 0.0);
        let mut top = origin.y;
        let mut bottom = origin.y;
        for (i, row) in rows.iter().enumerate() {
            if i > 0 && i == header_rows {
                // Halfway between the text above and below.
                let space_above = PARAGRAPH_GAP + self.ui.spacing().item_spacing.y;
                let y = bottom + (TABLE_GAP.y - space_above) / 2.0;
                self.ui.painter().hline(
                    origin.x..=origin.x + table_width(widths),
                    y,
                    Stroke::new(1.0, theme::LINE),
                );
            }
            let mut left = origin.x;
            for (cell, width) in row.iter().zip(widths) {
                let rect = Rect::from_min_max(
                    Pos2::new(left, top),
                    Pos2::new(left + width, self.ui.max_rect().bottom().max(top)),
                );
                let mut cell_ui = self.ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect)
                        .layout(Layout::top_down(Align::Min)),
                );
                let mut view = DrawView {
                    ui: &mut cell_ui,
                    app: self.app,
                    base: self.base,
                    chapter: self.chapter,
                    tally: self.tally,
                    actions: Vec::new(),
                    indent: 0.0,
                    depth: self.depth + 1,
                };
                view.blocks(cell);
                self.actions.append(&mut view.actions);
                bottom = bottom.max(cell_ui.min_rect().bottom());
                left += width + TABLE_GAP.x;
            }
            top = bottom + TABLE_GAP.y;
        }
        self.ui.advance_cursor_after_rect(Rect::from_min_max(
            origin,
            Pos2::new(origin.x + table_width(widths), bottom),
        ));
    }

    /// Width for text and images in the space that is left.
    fn text_width(&self) -> f32 {
        let width = self.ui.available_width() - self.indent;
        if width.is_finite() {
            width.max(MIN_TEXT_WIDTH)
        } else {
            theme::CONTENT_MAX_WIDTH
        }
    }

    fn paragraph(
        &mut self,
        inlines: &[Inline],
        align: HtmlAlign,
        first_indent: f32,
        scale: f32,
        heading: bool,
    ) {
        let width = self.text_width();
        let mut first_indent = if first_indent.is_finite() {
            first_indent.clamp(-width, width)
        } else {
            0.0
        };
        for segment in split_at_images(inlines) {
            match segment {
                Segment::Text(inlines) => {
                    self.text(inlines, align, first_indent, scale, heading);
                    first_indent = 0.0;
                }
                Segment::Image { src, alt } => {
                    self.ui.add_space(8.0);
                    self.image(src, alt);
                    self.ui.add_space(8.0);
                }
            }
        }
    }

    /// Draw one run of text with its links.
    fn text(
        &mut self,
        inlines: &[Inline],
        align: HtmlAlign,
        first_indent: f32,
        scale: f32,
        heading: bool,
    ) {
        let font_size = self.app.state.font_size * scale;
        let line_height = self.app.state.line_height;
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = f32::INFINITY;
        job.halign = match align {
            HtmlAlign::Left => Align::Min,
            HtmlAlign::Center => Align::Center,
            HtmlAlign::Right => Align::Max,
            HtmlAlign::Justify => Align::Min,
        };
        job.justify = align == HtmlAlign::Justify;
        job.break_on_newline = true;

        let mut link_ranges: Vec<LinkRange<'_>> = Vec::new();
        let mut text_lines: Vec<TextLines> = Vec::new();
        let mut char_count = 0;
        // Superscript and subscript go by the size of the text they follow.
        let mut parent_size = inlines
            .iter()
            .find_map(|inline| match inline {
                Inline::Text { style, .. } if !style.superscript && !style.subscript => {
                    Some(safe_font_size(font_size * style.scale))
                }
                _ => None,
            })
            .unwrap_or(font_size);
        let mut previous: Option<&Inline> = None;
        for inline in inlines {
            let previous = previous.replace(inline);
            match inline {
                Inline::Text { text, style, href } => {
                    let text = if job.text.is_empty() {
                        text.trim_start()
                    } else {
                        text
                    };
                    let size = safe_font_size(font_size * style.scale);
                    if !style.superscript && !style.subscript {
                        parent_size = size;
                    }
                    for (text, style, href) in split_space(text, *style, href.as_deref(), previous)
                    {
                        if text.is_empty() {
                            continue;
                        }
                        let start = job.text.len();
                        job.text.push_str(text);
                        let family = if style.code {
                            FontFamily::Name(theme::FONT_MONO.into())
                        } else {
                            theme::reading_family(self.app.state.typeface, heading, style.bold)
                        };
                        let mut font_id = FontId::new(size, family);
                        let mut line = size * line_height;
                        let mut valign = Align::BOTTOM;
                        if style.superscript || style.subscript {
                            let parent = FontId::new(parent_size, font_id.family.clone());
                            font_id.size *= SCRIPT_SCALE;
                            (line, valign) = script_line(
                                self.ui.ctx(),
                                &parent,
                                &font_id,
                                parent_size * line_height,
                                style.superscript,
                            );
                        }
                        let chars = char_count..char_count + text.chars().count();
                        char_count = chars.end;
                        let underline = if href.is_some() {
                            Some(theme::MUTED)
                        } else {
                            style.underline.then_some(theme::TEXT)
                        };
                        if underline.is_some() || style.strike {
                            text_lines.push(TextLines {
                                chars: chars.clone(),
                                font_size: font_id.size,
                                underline,
                                strike: style.strike,
                            });
                        }
                        if let Some(href) = href {
                            link_ranges.push((chars, href));
                        }
                        job.sections.push(egui::text::LayoutSection {
                            leading_space: if start == 0 { first_indent } else { 0.0 },
                            byte_range: egui::text::ByteIndex(start)
                                ..egui::text::ByteIndex(job.text.len()),
                            format: egui::text::TextFormat {
                                font_id,
                                color: theme::TEXT,
                                italics: style.italic,
                                line_height: Some(line),
                                valign,
                                ..Default::default()
                            },
                        });
                    }
                }
                Inline::Break => {
                    let start = job.text.len();
                    job.text.push('\n');
                    char_count += 1;
                    job.sections.push(egui::text::LayoutSection {
                        leading_space: 0.0,
                        byte_range: egui::text::ByteIndex(start)
                            ..egui::text::ByteIndex(job.text.len()),
                        format: egui::text::TextFormat {
                            font_id: theme::reading_font(self.app.state.typeface, font_size),
                            color: theme::TEXT,
                            line_height: Some(font_size * line_height),
                            ..Default::default()
                        },
                    });
                }
                // `paragraph` draws images itself, so none should get here.
                Inline::Image { src: _, alt } => {
                    let start = job.text.len();
                    job.text.push_str(&format!("[{alt}]"));
                    char_count += alt.chars().count() + 2;
                    job.sections.push(egui::text::LayoutSection {
                        leading_space: 0.0,
                        byte_range: egui::text::ByteIndex(start)
                            ..egui::text::ByteIndex(job.text.len()),
                        format: egui::text::TextFormat {
                            font_id: theme::reading_font(self.app.state.typeface, font_size),
                            color: theme::MUTED,
                            italics: true,
                            line_height: Some(font_size * line_height),
                            ..Default::default()
                        },
                    });
                }
            }
        }
        if job.text.trim().is_empty() {
            return;
        }
        if align != HtmlAlign::Left {
            let added = keep_first_indent(&mut job);
            let links = link_ranges.iter_mut().map(|(range, _)| range);
            for range in links.chain(text_lines.iter_mut().map(|line| &mut line.chars)) {
                range.start += added;
                range.end += added;
            }
        }
        let width = self.text_width();
        job.wrap.max_width = width;

        // The same galley and origin are used to paint and to find links.
        let galley = self.ui.ctx().fonts_mut(|f| f.layout_job(job));
        let sense = if link_ranges.is_empty() {
            Sense::hover()
        } else {
            Sense::CLICK
        };
        let (rect, response) = self
            .ui
            .allocate_exact_size(Vec2::new(width, galley.size().y), sense);
        let origin = match align {
            HtmlAlign::Left | HtmlAlign::Justify => rect.left_top(),
            HtmlAlign::Center => rect.center_top(),
            HtmlAlign::Right => rect.right_top(),
        };
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Label, self.ui.is_enabled(), galley.text())
        });
        if self.ui.is_rect_visible(rect) {
            self.ui
                .painter()
                .galley(origin, galley.clone(), theme::TEXT);
            paint_text_lines(self.ui, &galley, &text_lines, origin);
        }

        let link_under = |pos: Pos2| link_at(&galley, &link_ranges, pos - origin.to_vec2());
        if response.clicked()
            && let Some(href) = response.interact_pointer_pos().and_then(link_under)
        {
            self.actions.push(link_action(href));
        }
        if let Some(href) = response.hover_pos().and_then(link_under) {
            self.ui
                .ctx()
                .set_cursor_icon(egui::CursorIcon::PointingHand);
            response.on_hover_ui_at_pointer(|ui| {
                ui.set_max_width(ui.spacing().tooltip_width);
                ui.label(
                    RichText::new(link_label(href))
                        .font(theme::label_font())
                        .color(theme::TEXT),
                );
            });
        }
    }

    fn image(&mut self, src: &str, alt: &str) {
        let key = if src.starts_with("recindex:") || src.starts_with("data:") {
            Cow::Borrowed(src)
        } else {
            Cow::Owned(crate::book::resolve_href(self.base, src))
        };
        // An embedded image's source can be megabytes long.
        let label = shorten(if alt.is_empty() { src } else { alt }, 120);
        let label = format!("[image: {label}]");
        let ctx = self.ui.ctx().clone();
        if self.tally.is_ahead && !self.app.is_image_known(&key) {
            self.tally.waiting = true;
            return;
        }
        let Some(size) = self.app.image_size(&ctx, &key, self.tally) else {
            // It is remembered if the image cannot be shown at all.
            self.tally.waiting |= !self.app.is_image_known(&key);
            self.ui.label(
                RichText::new(label)
                    .font(theme::reading_font(
                        self.app.state.typeface,
                        self.app.state.font_size * 0.9,
                    ))
                    .color(theme::MUTED)
                    .italics(),
            );
            return;
        };

        // The space is the same whether or not the picture is loaded, so the
        // page does not move when it appears.
        let size = image_draw_size(size, self.text_width());
        let (rect, response) = self.ui.allocate_exact_size(size, Sense::hover());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Image, self.ui.is_enabled(), shorten(alt, 120))
        });
        if !self.ui.is_rect_visible(rect) {
            return;
        }
        match self.app.load_texture(&ctx, &key, self.tally) {
            Some(texture) => Image::new(&texture).paint_at(self.ui, rect),
            None => {
                let painter = self.ui.painter_at(rect);
                painter.rect_stroke(
                    rect,
                    CornerRadius::ZERO,
                    Stroke::new(1.0, theme::LINE),
                    StrokeKind::Inside,
                );
                painter.text(
                    rect.left_top() + Vec2::splat(8.0),
                    Align2::LEFT_TOP,
                    label,
                    theme::label_font(),
                    theme::MUTED,
                );
            }
        }
    }
}

pub fn window_icon() -> Option<Arc<egui::IconData>> {
    let img = image::load_from_memory(WINDOW_ICON).ok()?;
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color = ColorImage::from_rgba_unmultiplied(size, rgba.as_flat_samples().as_slice());
    Some(Arc::new(egui::IconData {
        rgba: color.as_raw().to_vec(),
        width: size[0] as u32,
        height: size[1] as u32,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_images_are_limited_by_width() {
        assert_eq!(texture_size(3200, 1000, 16384), (1600, 500));
    }

    #[test]
    fn tall_images_are_limited_by_height() {
        assert_eq!(texture_size(1600, 32768, 16384), (400, 8192));
        assert_eq!(texture_size(800, 8000, 2048), (205, 2048));
    }

    #[test]
    fn small_images_keep_their_size() {
        assert_eq!(texture_size(1, 1, 16384), (1, 1));
        assert_eq!(texture_size(1600, 8192, 16384), (1600, 8192));
    }

    #[test]
    fn extreme_shapes_never_reach_zero() {
        assert_eq!(texture_size(1, 100_000, 16384), (1, 8192));
        assert_eq!(texture_size(100_000, 1, 16384), (1600, 1));
        assert_eq!(texture_size(0, 0, 0), (1, 1));
    }

    #[test]
    fn relative_book_paths_become_absolute() {
        let path = absolute_path(PathBuf::from("book.epub"));
        assert!(path.is_absolute());
        assert!(path.ends_with("book.epub"));
        assert_eq!(absolute_path(path.clone()), path);
        // An empty path cannot be made absolute, so it is kept as given.
        assert_eq!(absolute_path(PathBuf::new()), PathBuf::new());
    }

    #[test]
    fn saved_fractions_are_made_safe() {
        assert_eq!(sanitise_fraction(0.25), 0.25);
        assert_eq!(sanitise_fraction(7.0), 1.0);
        assert_eq!(sanitise_fraction(-1.0), 0.0);
        assert_eq!(sanitise_fraction(f32::NAN), 0.0);
        assert_eq!(sanitise_fraction(f32::INFINITY), 0.0);
    }

    #[test]
    fn key_repeats_are_ignored() {
        let event = |repeat| egui::Event::Key {
            key: Key::B,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::COMMAND,
        };
        assert!(first_press(&[event(false)], Key::B));
        assert!(!first_press(&[event(true)], Key::B));
        assert!(!first_press(&[event(false)], Key::Comma));
    }

    #[test]
    fn changed_preferences_restore_the_reading_place() {
        let mut state = State::default();
        let mut reader = ReaderState {
            book: Book {
                title: String::new(),
                author: None,
                format: crate::book::Format::Epub,
                path: PathBuf::new(),
                chapters: Vec::new(),
                toc: Vec::new(),
                chapter_paths: Vec::new(),
                assets: std::iter::empty().collect(),
            },
            chapter: 0,
            show_toc: false,
            fraction: 0.4,
            restore: None,
            anchor: None,
            page: None,
            history: Vec::new(),
            entry: None,
            toc: Arc::default(),
            prefs: LayoutPrefs::of(&state),
        };
        reader.follow_preferences(LayoutPrefs::of(&state));
        assert_eq!(reader.restore, None);

        state.font_size += 1.0;
        reader.follow_preferences(LayoutPrefs::of(&state));
        assert_eq!(reader.restore, Some(0.4));

        // A restore already waiting, such as a new chapter's, is kept.
        reader.restore = Some(0.0);
        state.line_height += 0.05;
        reader.follow_preferences(LayoutPrefs::of(&state));
        assert_eq!(reader.restore, Some(0.0));

        reader.restore = None;
        state.column_width += 20.0;
        reader.follow_preferences(LayoutPrefs::of(&state));
        assert_eq!(reader.restore, Some(0.4));
    }
}

#[cfg(test)]
mod painter_tests {
    use super::*;

    const WIDTH: f32 = 400.0;

    fn text(text: &str) -> Inline {
        Inline::Text {
            text: text.to_owned(),
            style: SpanStyle::default(),
            href: None,
        }
    }

    fn link(text: &str, href: &str) -> Inline {
        Inline::Text {
            text: text.to_owned(),
            style: SpanStyle::default(),
            href: Some(href.to_owned()),
        }
    }

    fn picture(src: &str) -> Inline {
        Inline::Image {
            src: src.to_owned(),
            alt: String::new(),
        }
    }

    fn para(inlines: Vec<Inline>, align: HtmlAlign) -> Block {
        Block::Paragraph {
            inlines,
            align,
            first_indent_em: 0.0,
        }
    }

    fn table(rows: Vec<Vec<Vec<Block>>>) -> Block {
        Block::Table {
            rows,
            header_rows: 0,
        }
    }

    fn context() -> Context {
        let ctx = Context::default();
        ctx.set_fonts(theme::font_definitions());
        ctx
    }

    /// An app that has read nothing from disk, with one image ready to draw.
    fn app(ctx: &Context) -> ReaderApp {
        let image = ColorImage::filled([200, 100], theme::BEAK);
        let texture = ctx.load_texture("test", image, TextureOptions::LINEAR);
        ReaderApp {
            state: State::default(),
            screen: Screen::Home,
            error: None,
            pending_path: None,
            textures: HashMap::from([(
                "pic.png".to_owned(),
                BookImage::Known {
                    size: [200, 100],
                    texture: BookTexture::Loaded {
                        handle: texture,
                        last_drawn: 0,
                    },
                },
            )]),
            failed_reads: FailedReads::default(),
            blocks: HashMap::new(),
            measure_limit: None,
            icon: None,
            settings_open: false,
        }
    }

    struct Drawn {
        output: egui::FullOutput,
        actions: Vec<LinkAction>,
        bounds: Rect,
        anchors: HashMap<Arc<str>, f32>,
    }

    /// Draw the blocks for one frame in a column `WIDTH` wide at the origin.
    fn frame(
        ctx: &Context,
        app: &mut ReaderApp,
        blocks: &[Block],
        events: Vec<egui::Event>,
    ) -> Drawn {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut bounds = Rect::NOTHING;
        let mut tally = DrawTally::default();
        let mut output = ctx.run_ui(input, |ui| {
            tally = DrawTally::default();
            let area = ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let column = Rect::from_min_size(ui.max_rect().min, Vec2::new(WIDTH, 600.0));
                let builder = egui::UiBuilder::new()
                    .max_rect(column)
                    .layout(Layout::top_down(Align::Min));
                ui.scope_builder(builder, |ui| {
                    actions.extend(draw_blocks(ui, app, "", 0, blocks, &mut tally));
                    ui.min_rect()
                })
                .inner
            });
            bounds = area.inner;
        });
        // egui insists that new textures are dealt with.
        output.textures_delta.clear();
        Drawn {
            output,
            actions,
            bounds,
            anchors: tally.anchors,
        }
    }

    /// Every piece of text painted in a frame, with where it was painted.
    fn painted(drawn: &Drawn) -> Vec<(Pos2, Arc<egui::Galley>)> {
        drawn
            .output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(shape) => Some((shape.pos, shape.galley.clone())),
                _ => None,
            })
            .collect()
    }

    /// Screen rectangle of the glyph for the first `chr` in the painted text.
    fn glyph_rect(drawn: &Drawn, chr: char) -> Rect {
        for (pos, galley) in painted(drawn) {
            for row in &galley.rows {
                if let Some(glyph) = row.glyphs.iter().find(|g| g.chr == chr) {
                    let left = pos.x + row.pos.x + glyph.pos.x;
                    return Rect::from_min_max(
                        Pos2::new(left, pos.y + row.min_y()),
                        Pos2::new(left + glyph.advance_width, pos.y + row.max_y()),
                    );
                }
            }
        }
        panic!("{chr:?} was not painted");
    }

    /// Click at `pos` and return the links followed and the cursor shown.
    fn click(
        ctx: &Context,
        app: &mut ReaderApp,
        blocks: &[Block],
        pos: Pos2,
    ) -> (Vec<String>, egui::CursorIcon) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut followed = Vec::new();
        let mut cursor = egui::CursorIcon::Default;
        for events in [
            vec![egui::Event::PointerMoved(pos)],
            vec![button(true)],
            vec![button(false)],
        ] {
            let drawn = frame(ctx, app, blocks, events);
            cursor = drawn.output.platform_output.cursor_icon;
            followed.extend(drawn.actions.into_iter().map(|action| match action {
                LinkAction::External(href) | LinkAction::Internal(href) => href,
            }));
        }
        (followed, cursor)
    }

    #[test]
    fn splits_text_at_images() {
        let inlines = [
            text("before"),
            Inline::Break,
            picture("a.png"),
            Inline::Break,
            text("between"),
            picture("b.png"),
            text(" "),
            picture("c.png"),
        ];
        let segments = split_at_images(&inlines);
        let shape: Vec<String> = segments
            .iter()
            .map(|segment| match segment {
                Segment::Text(inlines) => format!("text {}", inlines.len()),
                Segment::Image { src, .. } => (*src).to_owned(),
            })
            .collect();
        assert_eq!(shape, ["text 1", "a.png", "text 1", "b.png", "c.png"]);
        assert!(split_at_images(&[]).is_empty());
        assert!(split_at_images(&[Inline::Break]).is_empty());
    }

    #[test]
    fn column_widths_fill_the_space_or_keep_a_minimum() {
        let widths = column_widths(&[1, 60, 10], 640.0, 80.0);
        assert!((table_width(&widths) - 640.0).abs() < 0.1);
        assert!(widths.iter().all(|w| *w >= 80.0));
        assert!(widths[1] > widths[2] && widths[2] > widths[0]);

        let wide = column_widths(&[5; 40], 640.0, 80.0);
        assert!(wide.iter().all(|w| *w == 80.0));

        assert!(column_widths(&[], 640.0, 80.0).is_empty());
        for available in [0.0, -50.0, f32::NAN, f32::INFINITY] {
            assert_eq!(column_widths(&[1, 2], available, 80.0), [80.0, 80.0]);
        }
    }

    #[test]
    fn column_weights_cope_with_uneven_rows() {
        let cell = |t: &str| vec![para(vec![text(t)], HtmlAlign::Left)];
        let rows = [
            vec![cell("abc")],
            vec![cell("a"), vec![], vec![Block::Rule], cell(&"x".repeat(500))],
        ];
        let max = MAX_COLUMN_WEIGHT;
        assert_eq!(column_weights(&rows), [3, 0, max, max]);
    }

    #[test]
    fn marker_column_fits_the_widest_marker() {
        assert_eq!(marker_column_width([]), MARKER_WIDTH);
        assert_eq!(marker_column_width([10.0, f32::NAN]), MARKER_WIDTH);
        assert_eq!(marker_column_width([10.0, 51.5, 40.0]), 51.5);
    }

    #[test]
    fn font_sizes_from_the_book_are_bounded() {
        for size in [0.0, -3.0, f32::NAN, f32::INFINITY, f32::MAX, 1e-20] {
            let safe = safe_font_size(size);
            assert!((4.0..=200.0).contains(&safe), "{size} became {safe}");
        }
        assert_eq!(safe_font_size(17.0), 17.0);
    }

    #[test]
    fn a_one_letter_link_is_hit_across_its_whole_width() {
        let ctx = context();
        let mut app = app(&ctx);
        for align in [
            HtmlAlign::Left,
            HtmlAlign::Center,
            HtmlAlign::Right,
            HtmlAlign::Justify,
        ] {
            let blocks = [para(
                vec![text("ab"), link("7", "note.xhtml"), text("cd")],
                align,
            )];
            let drawn = frame(&ctx, &mut app, &blocks, vec![]);
            let rect = glyph_rect(&drawn, '7');
            for x in [rect.left() + 1.0, rect.right() - 1.0] {
                let pos = Pos2::new(x, rect.center().y);
                let (followed, cursor) = click(&ctx, &mut app, &blocks, pos);
                assert_eq!(followed, ["note.xhtml"], "{align:?}");
                assert_eq!(cursor, egui::CursorIcon::PointingHand);
            }
            for x in [rect.left() - 1.5, rect.right() + 1.5] {
                let pos = Pos2::new(x, rect.center().y);
                let (followed, cursor) = click(&ctx, &mut app, &blocks, pos);
                assert!(followed.is_empty(), "{align:?}");
                assert_eq!(cursor, egui::CursorIcon::Default);
            }
        }
    }

    #[test]
    fn links_are_found_on_later_rows() {
        let ctx = context();
        let mut app = app(&ctx);
        for align in [HtmlAlign::Left, HtmlAlign::Right, HtmlAlign::Justify] {
            let blocks = [Block::Paragraph {
                inlines: vec![
                    text(&"some words to wrap ".repeat(12)),
                    Inline::Break,
                    text("é "),
                    link("Z", "https://example.com/"),
                    text(" end"),
                ],
                align,
                first_indent_em: 1.5,
            }];
            let drawn = frame(&ctx, &mut app, &blocks, vec![]);
            let pos = glyph_rect(&drawn, 'Z').center();
            let (followed, _) = click(&ctx, &mut app, &blocks, pos);
            assert_eq!(followed, ["https://example.com/"], "{align:?}");
        }
    }

    #[test]
    fn alignment_places_text_within_the_column() {
        let ctx = context();
        let mut app = app(&ctx);
        let mut edges = |align| {
            let blocks = [para(vec![text("(short)")], align)];
            let drawn = frame(&ctx, &mut app, &blocks, vec![]);
            let left = glyph_rect(&drawn, '(').left() - drawn.bounds.left();
            let right = drawn.bounds.left() + WIDTH - glyph_rect(&drawn, ')').right();
            (left, right)
        };
        let (left, right) = edges(HtmlAlign::Left);
        assert!(left < 2.0 && right > 100.0, "{left} {right}");
        let (left, right) = edges(HtmlAlign::Center);
        assert!((left - right).abs() < 3.0 && left > 100.0, "{left} {right}");
        let (left, right) = edges(HtmlAlign::Right);
        assert!(left > 100.0 && right.abs() < 2.0, "{left} {right}");
    }

    #[test]
    fn justified_text_fills_the_column_and_keeps_its_first_indent() {
        let ctx = context();
        let mut app = app(&ctx);
        let blocks = [Block::Paragraph {
            inlines: vec![text(&"several plain words to wrap ".repeat(12))],
            align: HtmlAlign::Justify,
            first_indent_em: 2.0,
        }];
        let drawn = frame(&ctx, &mut app, &blocks, vec![]);
        let indent = glyph_rect(&drawn, 's').left() - drawn.bounds.left();
        let expected = 2.0 * app.state.font_size;
        assert!((indent - expected).abs() < 2.0, "indent is {indent}");
        let (_, galley) = painted(&drawn).remove(0);
        assert!(galley.rows.len() > 3);
        let last = galley.rows.len() - 1;
        for row in &galley.rows[..last] {
            assert!((row.size.x - WIDTH).abs() < 2.0, "row is {}", row.size.x);
        }
    }

    #[test]
    fn inline_images_are_drawn_between_the_text() {
        let ctx = context();
        let mut app = app(&ctx);
        let blocks = [para(
            vec![text("above"), picture("pic.png"), text("below")],
            HtmlAlign::Left,
        )];
        let drawn = frame(&ctx, &mut app, &blocks, vec![]);
        let texts = painted(&drawn);
        assert_eq!(texts.len(), 2);
        assert!(texts[1].0.y - texts[0].0.y > 100.0);

        let only = [para(vec![picture("pic.png")], HtmlAlign::Left)];
        let drawn = frame(&ctx, &mut app, &only, vec![]);
        assert!(painted(&drawn).is_empty());
        assert!(drawn.bounds.height() >= 100.0);
    }

    #[test]
    fn long_list_numbers_stay_on_one_line() {
        let ctx = context();
        let mut app = app(&ctx);
        app.state.font_size = 40.0;
        let blocks = [Block::List {
            ordered: true,
            start: 98,
            items: vec![vec![para(vec![text("item")], HtmlAlign::Left)]; 3],
        }];
        let drawn = frame(&ctx, &mut app, &blocks, vec![]);
        let texts = painted(&drawn);
        assert_eq!(texts.len(), 6);
        assert!(texts.iter().all(|(_, galley)| galley.rows.len() == 1));
        // Numbers end at the same place, before the text starts.
        for pair in texts.chunks(2) {
            let end = pair[0].0.x + pair[0].1.size().x;
            assert!((end - (texts[0].0.x + texts[0].1.size().x)).abs() < 1.0);
            assert!(end <= pair[1].0.x);
        }
    }

    #[test]
    fn table_columns_share_the_width() {
        let ctx = context();
        let mut app = app(&ctx);
        let long = "a cell with enough words that it has to wrap in its column";
        let cell = || vec![para(vec![text(long)], HtmlAlign::Left)];
        let blocks = [table(vec![vec![cell(), cell()]])];
        let drawn = frame(&ctx, &mut app, &blocks, vec![]);
        let texts = painted(&drawn);
        assert_eq!(texts.len(), 2);
        let second = texts[1].0.x - texts[0].0.x;
        assert!((second - (WIDTH + TABLE_GAP.x) / 2.0).abs() < 2.0);
        assert!(texts[0].1.size().x < second);
        assert_eq!(texts[0].0.y, texts[1].0.y);
    }

    /// A chapter with a bit of everything, including awkward sizes.
    fn mixed_chapter() -> Vec<Block> {
        let cell = |t: &str| vec![para(vec![text(t)], HtmlAlign::Left)];
        let text_table = |cols: usize| table(vec![vec![cell("cell text"); cols]; 3]);
        let sized = |scale: f32| Inline::Text {
            text: "sized".to_owned(),
            style: SpanStyle {
                scale,
                superscript: true,
                ..Default::default()
            },
            href: None,
        };
        vec![
            para(vec![picture("pic.png")], HtmlAlign::Center),
            para(vec![text("x"), picture("gone.png")], HtmlAlign::Justify),
            para(
                vec![text("a"), link("b", "c.xhtml"), text("d")],
                HtmlAlign::Center,
            ),
            para(
                vec![sized(0.0), sized(f32::INFINITY), sized(f32::NAN)],
                HtmlAlign::Right,
            ),
            Block::Paragraph {
                inlines: vec![text("indent")],
                align: HtmlAlign::Justify,
                first_indent_em: f32::NAN,
            },
            text_table(2),
            text_table(2),
            text_table(40),
            text_table(40),
            table(vec![vec![]]),
            table(vec![vec![
                vec![text_table(2), text_table(40)],
                cell("beside"),
            ]]),
            Block::Quote(vec![text_table(3), text_table(3)]),
            Block::List {
                ordered: true,
                start: u64::MAX - 1,
                items: vec![cell("item"), vec![text_table(40)], vec![], cell("last")],
            },
            Block::List {
                ordered: true,
                start: 1,
                items: vec![cell("item"); 150],
            },
        ]
    }

    #[test]
    fn a_mixed_chapter_draws_and_then_goes_idle() {
        let ctx = context();
        let mut app = app(&ctx);
        let blocks = mixed_chapter();
        let mut drawn = frame(&ctx, &mut app, &blocks, vec![]);
        for _ in 0..30 {
            drawn = frame(&ctx, &mut app, &blocks, vec![]);
        }
        assert!(drawn.bounds.is_finite());
        for viewport in drawn.output.viewport_output.values() {
            assert!(
                viewport.repaint_delay > std::time::Duration::ZERO,
                "still repainting: {:?}",
                ctx.repaint_causes()
            );
        }
        // egui paints a warning over the page when two widgets share an id.
        for (_, galley) in painted(&drawn) {
            assert!(!galley.text().contains("use of"), "{}", galley.text());
        }
    }

    /// Stack for tests that check nesting, half of what Windows gives the app.
    const SMALL_STACK: usize = 512 * 1024;

    fn on_small_stack(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new().stack_size(SMALL_STACK);
            thread.spawn_scoped(scope, run).unwrap().join().unwrap();
        });
    }

    fn has_text(drawn: &Drawn, wanted: &str) -> bool {
        painted(drawn)
            .iter()
            .any(|(_, galley)| galley.text() == wanted)
    }

    #[test]
    fn deep_nesting_stops_at_the_limit() {
        let nest = |kind: usize, inner: Vec<Block>| match kind {
            0 => Block::Quote(inner),
            1 => Block::List {
                ordered: true,
                start: 1,
                items: vec![inner],
            },
            2 => table(vec![vec![inner]]),
            // Too many columns to fit, so it scrolls sideways.
            _ => table(vec![vec![inner], vec![vec![]; 12]]),
        };
        let ctx = context();
        let mut app = app(&ctx);
        frame(
            &ctx,
            &mut app,
            &[para(vec![text("warm up")], HtmlAlign::Left)],
            vec![],
        );
        for kind in 0..4 {
            let mut blocks = vec![para(vec![text("bottom")], HtmlAlign::Left)];
            for level in (0..500).rev() {
                let mut inner = vec![para(vec![text(&format!("at {level}"))], HtmlAlign::Left)];
                inner.append(&mut blocks);
                blocks = inner;
                if level > 0 {
                    blocks = vec![nest(kind, blocks)];
                }
            }
            on_small_stack(|| {
                let drawn = frame(&ctx, &mut app, &blocks, vec![]);
                assert!(drawn.bounds.is_finite());
                assert!(!has_text(&drawn, &format!("at {}", MAX_DEPTH + 1)));
                assert!(has_text(&drawn, "at 1"));
            });
        }
    }

    #[test]
    fn text_is_drawn_down_to_the_depth_limit() {
        let ctx = context();
        let mut app = app(&ctx);
        let nested = |depth: usize| {
            let mut block = para(vec![text("inside")], HtmlAlign::Left);
            for _ in 0..depth {
                block = Block::Quote(vec![block]);
            }
            [block]
        };
        let drawn = frame(&ctx, &mut app, &nested(MAX_DEPTH), vec![]);
        assert!(has_text(&drawn, "inside"));
        let drawn = frame(&ctx, &mut app, &nested(MAX_DEPTH + 1), vec![]);
        assert!(!has_text(&drawn, "inside"));
    }

    #[test]
    fn deep_contents_stop_at_the_limit() {
        let mut node = TocNode {
            label: "bottom".to_owned(),
            chapter: 0,
            fragment: None,
            children: Vec::new(),
        };
        for _ in 0..500 {
            node = TocNode {
                label: "é".repeat(5000),
                chapter: 0,
                fragment: None,
                children: vec![node],
            };
        }
        let ctx = context();
        on_small_stack(|| {
            let mut width = 0.0;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_max_width(TOC_WIDTH);
                toc_node(ui, &node, 0, &mut Some(1), &mut None);
                width = ui.min_rect().width();
            });
            output.textures_delta.clear();
            let rows = output
                .shapes
                .iter()
                .filter(|clipped| matches!(clipped.shape, egui::Shape::Text(_)))
                .count();
            assert_eq!(rows, MAX_DEPTH + 1);
            assert!(width <= TOC_WIDTH + 1.0);
        });
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(width, height)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    /// A PNG whose header claims another size. The checksum is made to match.
    fn png_claiming(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = png(1, 1);
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        let mut crc = u32::MAX;
        for byte in &bytes[12..29] {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
            }
        }
        bytes[29..33].copy_from_slice(&(!crc).to_be_bytes());
        bytes
    }

    fn open_test_book(app: &mut ReaderApp, assets: Vec<(&str, Vec<u8>)>) {
        app.screen = Screen::Reader(Box::new(ReaderState {
            book: Book {
                title: String::new(),
                author: None,
                format: crate::book::Format::Epub,
                path: PathBuf::new(),
                chapters: Vec::new(),
                toc: Vec::new(),
                chapter_paths: Vec::new(),
                assets: assets
                    .into_iter()
                    .map(|(key, bytes)| (key.to_owned(), bytes))
                    .collect(),
            },
            chapter: 0,
            show_toc: false,
            fraction: 0.0,
            restore: None,
            anchor: None,
            page: None,
            history: Vec::new(),
            entry: None,
            toc: Arc::default(),
            prefs: LayoutPrefs::of(&app.state),
        }));
    }

    fn is_loaded(app: &ReaderApp, key: &str) -> bool {
        matches!(
            app.textures.get(key),
            Some(BookImage::Known {
                texture: BookTexture::Loaded { .. },
                ..
            })
        )
    }

    fn picture_block(src: &str) -> Block {
        Block::Image {
            src: src.to_owned(),
            alt: String::new(),
        }
    }

    #[test]
    fn only_images_on_screen_are_decoded() {
        let ctx = context();
        let mut app = app(&ctx);
        open_test_book(
            &mut app,
            vec![("a.png", png(300, 500)), ("b.png", png(300, 500))],
        );
        let blocks = [
            picture_block("a.png"),
            para(vec![text(&"line ".repeat(500))], HtmlAlign::Left),
            picture_block("b.png"),
        ];
        let first = frame(&ctx, &mut app, &blocks, vec![]);
        assert!(is_loaded(&app, "a.png"));
        assert!(!is_loaded(&app, "b.png"));
        assert!(app.textures.contains_key("b.png"));

        // Scrolled to the end, the second one appears without moving anything.
        let pos = Pos2::new(100.0, 100.0);
        let mut last = first.bounds;
        for _ in 0..60 {
            let scroll = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -2000.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            };
            let events = vec![egui::Event::PointerMoved(pos), scroll];
            last = frame(&ctx, &mut app, &blocks, events).bounds;
        }
        assert!(is_loaded(&app, "b.png"));
        assert_eq!(last.height(), first.bounds.height());
    }

    #[test]
    fn names_for_the_same_asset_share_one_texture() {
        let ctx = context();
        let mut app = app(&ctx);
        open_test_book(&mut app, vec![("images/a.png", png(30, 20))]);
        let blocks = ["images/a.png", "x/a.png", "y/a.png"].map(picture_block);
        frame(&ctx, &mut app, &blocks, vec![]);
        assert!(is_loaded(&app, "images/a.png"));
        for key in ["x/a.png", "y/a.png"] {
            assert!(matches!(&app.textures[key], BookImage::Alias(k) if k == "images/a.png"));
        }
    }

    #[test]
    fn oversized_and_damaged_images_are_refused() {
        assert_eq!(image_dimensions(&png(3, 2)), Some((3, 2)));
        assert_eq!(image_dimensions(&png_claiming(9, 7)), Some((9, 7)));
        assert_eq!(image_dimensions(&png_claiming(16_385, 1)), None);
        assert_eq!(image_dimensions(&png_claiming(1, 16_385)), None);
        assert_eq!(image_dimensions(&png_claiming(8000, 8000)), None);
        assert_eq!(image_dimensions(&png_claiming(u32::MAX, u32::MAX)), None);
        assert_eq!(image_dimensions(b"not a picture"), None);
        assert_eq!(image_dimensions(&[]), None);

        let ctx = context();
        let mut app = app(&ctx);
        open_test_book(
            &mut app,
            vec![
                ("huge.png", png_claiming(16_000, 16_000)),
                ("cut.png", png_claiming(90, 70)),
            ],
        );
        let blocks = ["huge.png", "cut.png", "data:image/png;base64,!!"].map(picture_block);
        let first = frame(&ctx, &mut app, &blocks, vec![]);
        assert!(matches!(app.textures["huge.png"], BookImage::Refused));
        assert!(matches!(
            app.textures["cut.png"],
            BookImage::Known {
                size: [90, 70],
                texture: BookTexture::Damaged
            }
        ));

        // Not looked at again: good files under the same names change nothing.
        open_test_book(
            &mut app,
            vec![("huge.png", png(5, 5)), ("cut.png", png(90, 70))],
        );
        let second = frame(&ctx, &mut app, &blocks, vec![]);
        assert!(matches!(app.textures["huge.png"], BookImage::Refused));
        assert!(!is_loaded(&app, "cut.png"));
        assert_eq!(first.bounds, second.bounds);
    }

    /// Draw the blocks at this time on egui's clock.
    fn frame_at(ctx: &Context, app: &mut ReaderApp, blocks: &[Block], time: f64) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
            time: Some(time),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            draw_blocks(ui, app, "", 0, blocks, &mut DrawTally::default());
        });
        output.textures_delta.clear();
    }

    /// The pictures of the open book.
    fn assets(app: &ReaderApp) -> &crate::book::Assets {
        match &app.screen {
            Screen::Reader(reader) => &reader.book.assets,
            _ => panic!("no book is open"),
        }
    }

    #[test]
    fn a_picture_that_could_not_be_read_is_tried_again() {
        let ctx = context();
        let mut app = app(&ctx);
        let names = ["a.png", "b.png", "c.png"];
        open_test_book(&mut app, names.map(|name| (name, png(4, 4))).to_vec());
        let blocks = names.map(picture_block);
        let loaded = |app: &ReaderApp| names.map(|name| is_loaded(app, name));

        // The first one fails to be read, which holds up the others only for
        // the rest of the frame.
        assets(&app).set("a.png", Err(PictureError::Unreadable));
        frame_at(&ctx, &mut app, &blocks, 1.0);
        assert_eq!((assets(&app).reads(), loaded(&app)), (1, [false; 3]));
        for time in [1.1, 1.2, 2.9] {
            frame_at(&ctx, &mut app, &blocks, time);
            assert_eq!(loaded(&app), [false, true, true]);
            assert_eq!(assets(&app).reads(), 3);
        }
        assets(&app).set("a.png", Ok(png(4, 4)));
        frame_at(&ctx, &mut app, &blocks, 3.1);
        assert_eq!((assets(&app).reads(), loaded(&app)), (4, [true; 3]));
    }

    /// The size may have been found before the picture could not be read.
    #[test]
    fn a_picture_with_a_known_size_is_tried_again() {
        let ctx = context();
        let mut app = app(&ctx);
        let mut long = png(30, 20);
        long.resize(IMAGE_START_BYTES * 2, 0);
        open_test_book(&mut app, vec![("a.png", long.clone())]);
        let mut tally = DrawTally::default();
        assert!(app.image_size(&ctx, "a.png", &mut tally).is_some());
        let blocks = [picture_block("a.png")];
        assets(&app).set("a.png", Err(PictureError::FileGone));
        frame_at(&ctx, &mut app, &blocks, 1.0);
        assert!(!is_loaded(&app, "a.png"));
        assets(&app).set("a.png", Ok(long));
        frame_at(&ctx, &mut app, &blocks, 4.0);
        assert!(is_loaded(&app, "a.png"));
    }

    #[test]
    fn few_reads_are_tried_while_all_of_them_fail() {
        let names: Vec<String> = (0..200).map(|i| format!("{i}.png")).collect();
        let blocks: Vec<Block> = names.iter().map(|name| picture_block(name)).collect();
        for (error, most) in [
            // With the file gone, one try in two seconds does for all.
            (PictureError::FileGone, 5),
            (PictureError::Unreadable, 100),
            // Never looked at again.
            (PictureError::Refused, 200),
        ] {
            let ctx = context();
            let mut app = app(&ctx);
            let pictures = names.iter().map(|name| (name.as_str(), png(2, 2)));
            open_test_book(&mut app, pictures.collect());
            for name in &names {
                assets(&app).set(name, Err(error));
            }
            for i in 0..100 {
                let before = assets(&app).reads();
                frame_at(&ctx, &mut app, &blocks, 1.0 + f64::from(i) * 0.1);
                let tried = assets(&app).reads() - before;
                assert!(tried <= 1 || error == PictureError::Refused && i == 0);
            }
            assert_eq!(assets(&app).reads(), most, "{error:?}");
        }
    }

    /// A PNG with these chunks put in before its pixels. The checksums are not
    /// right, which only matters if a chunk is read.
    fn png_with(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let plain = png(2, 2);
        // The signature and the header chunk take 33 bytes.
        let mut bytes = plain[..33].to_vec();
        for (name, data) in chunks {
            bytes.extend((data.len() as u32).to_be_bytes());
            bytes.extend_from_slice(*name);
            bytes.extend_from_slice(data);
            bytes.extend([0; 4]);
        }
        bytes.extend_from_slice(&plain[33..]);
        bytes
    }

    fn encoded(format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(20, 10)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    fn decodes(bytes: &[u8], size: [u32; 2]) -> bool {
        assert_eq!(image_dimensions(bytes), Some(size.into()));
        decode_image(bytes, size, &mut 0).is_some()
    }

    #[test]
    fn metadata_does_not_stop_a_png() {
        let long = b"XML:com.adobe.xmp\0\0\0\0\0".repeat(200_000);
        let text = &long[..300 << 10];
        for chunks in [
            vec![(b"iTXt", text)],
            vec![(b"tEXt", &long), (b"eXIf", &long)],
            vec![(b"iTXt", b"".as_slice()); 1_000],
        ] {
            let bytes = png_with(&chunks);
            assert!(decodes(&bytes, [2, 2]));
        }
    }

    #[test]
    fn compressed_metadata_in_a_png_is_never_unpacked() {
        // The pixels of a blank picture stand in for a profile: a few
        // kilobytes that unpack to more than a tiny picture is allowed.
        let mut blank = Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(4096, 4096)
            .write_to(&mut blank, image::ImageFormat::Png)
            .unwrap();
        let mut profile = b"a\0\0".to_vec();
        profile.extend_from_slice(&blank.get_ref()[41..]);
        for name in [b"iCCP", b"zTXt", b"iTXt"] {
            let bytes = png_with(&[(name, &profile), (name, &profile)]);
            assert_eq!(without_metadata(&bytes), png(2, 2));
            assert!(decodes(&bytes, [2, 2]));
        }
    }

    #[test]
    fn metadata_does_not_stop_a_jpeg() {
        let plain = encoded(image::ImageFormat::Jpeg);
        let segments = |marker: u8, start: &[u8], count: usize| {
            let data = [start, &vec![0xFF; 65_533 - start.len()]].concat();
            [&[0xFF, marker, 0xFF, 0xFF], data.as_slice()]
                .concat()
                .repeat(count)
        };
        for extra in [
            segments(0xE2, b"ICC_PROFILE\0\x01\x0A", 10),
            segments(0xE2, b"ICC_PROFILE\0\x01\x40", 64),
            segments(0xE1, b"Exif\0\0", 20),
            // Stray bytes and fill bytes between segments.
            [
                segments(0xED, b"Photoshop 3.0\0", 1),
                b"\0\0\xFF\xFF".to_vec(),
                segments(0xE1, b"Exif\0\0", 1),
            ]
            .concat(),
        ] {
            let bytes = [&plain[..2], &extra, &plain[2..]].concat();
            assert!(decodes(&bytes, [20, 10]));
            assert!(without_metadata(&bytes).len() <= plain.len() + 4);
        }
    }

    /// The decoder looks at every part of an unfinished XMP packet again after
    /// each segment, which would take minutes here.
    #[test]
    fn many_unfinished_parts_in_a_jpeg_are_quick() {
        let plain = encoded(image::ImageFormat::Jpeg);
        let mut part = b"\xFF\xE1\0\x4Bhttp://ns.adobe.com/xmp/extension/\0".to_vec();
        part.extend([b'a'; 32]);
        part.extend([0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 1]);
        assert_eq!(part.len(), 0x4B + 4);
        // The length counts itself but not the marker.
        part[3] += 2;
        let bytes = [&plain[..2], &part.repeat(100_000), &plain[2..]].concat();
        let started = std::time::Instant::now();
        assert!(decodes(&bytes, [20, 10]));
        assert!(started.elapsed().as_secs() < 10);
    }

    #[test]
    fn metadata_does_not_stop_a_gif_or_webp() {
        let plain = encoded(image::ImageFormat::Gif);
        // Comments, between the palette and the picture.
        let mut comment = vec![0x21, 0xFE];
        comment.extend([&[0xFF], [b'x'; 255].as_slice()].concat().repeat(4_000));
        comment.push(0);
        // The header takes 13 bytes, and the palette follows if there is one.
        let flags = plain[10];
        let palette = usize::from(flags >> 7) * (3 << ((flags & 7) + 1));
        let bytes = [&plain[..13 + palette], &comment, &plain[13 + palette..]].concat();
        assert!(decodes(&bytes, [20, 10]));

        let plain = encoded(image::ImageFormat::WebP);
        let chunk = |name: &[u8; 4], data: &[u8]| {
            let length = (data.len() as u32).to_le_bytes();
            [name.as_slice(), &length, data].concat()
        };
        let body = [
            b"WEBP".to_vec(),
            // Has a profile, camera details and XMP; the size less one.
            chunk(b"VP8X", &[0x2C, 0, 0, 0, 19, 0, 0, 9, 0, 0]),
            chunk(b"ICCP", &vec![1; 2 << 20]),
            plain[12..].to_vec(),
            chunk(b"EXIF", &vec![2; 2 << 20]),
            chunk(b"XMP ", &vec![3; 2 << 20]),
        ]
        .concat();
        assert!(decodes(&chunk(b"RIFF", &body), [20, 10]));
    }

    #[test]
    fn a_webp_may_not_hold_a_larger_picture() {
        let mut frame = b"VP8 \x0A\0\0\0\x10\0\0\x9D\x01\x2A\xFF\x3F\x01\0".to_vec();
        assert!(has_oversized_frame(&frame, 16_382, 1));
        assert!(!has_oversized_frame(&frame, 16_383, 1));
        frame.splice(
            0..0,
            *b"RIFF\x24\0\0\0WEBPVP8X\x0A\0\0\0\0\0\0\0\x09\0\0\x09\0\0",
        );
        assert_eq!(image_dimensions(&frame), Some((10, 10)));
        assert!(decode_image(&frame, [10, 10], &mut 0).is_none());
    }

    #[test]
    fn a_damaged_header_has_no_size() {
        for plain in [png(3, 2), encoded(image::ImageFormat::Jpeg)] {
            for end in 0..plain.len() {
                let _ = image_dimensions(&plain[..end]);
                let _ = without_metadata(&plain[..end]);
            }
        }
        let mut bytes = png(3, 2);
        bytes[25] = 9;
        assert_eq!(image_dimensions(&bytes), None);
        bytes = png(3, 2);
        bytes[11] = 12;
        assert_eq!(image_dimensions(&bytes), None);
        // Sixteen bits a channel: twice the memory of eight.
        bytes = png_claiming(5000, 5000);
        assert!(image_dimensions(&bytes).is_some());
        bytes[24] = 16;
        assert_eq!(image_dimensions(&bytes), None);
    }

    #[test]
    fn only_the_start_of_an_image_is_read_for_its_size() {
        let ctx = context();
        let mut app = app(&ctx);
        let mut long = png(30, 20);
        long.resize(1 << 20, 0);
        open_test_book(&mut app, vec![("a.png", long)]);
        let mut tally = DrawTally::default();
        assert_eq!(app.image_size(&ctx, "a.png", &mut tally), Some([30, 20]));
        assert_eq!(tally.read, IMAGE_START_BYTES as u64 + 1);
    }

    #[test]
    fn sizes_beyond_the_frame_allowance_wait_their_turn() {
        let ctx = context();
        let mut app = app(&ctx);
        open_test_book(&mut app, vec![("a.png", png(30, 20))]);
        let mut full = DrawTally {
            read: FRAME_READ_BYTES,
            ..DrawTally::default()
        };
        for key in ["a.png", "x/a.png"] {
            assert_eq!(app.image_size(&ctx, key, &mut full), None);
        }
        let mut tally = DrawTally::default();
        for key in ["a.png", "x/a.png"] {
            assert_eq!(app.image_size(&ctx, key, &mut tally), Some([30, 20]));
        }
    }

    #[test]
    fn large_images_are_scaled_to_the_texture_size() {
        for (width, height) in [(3000, 40), (40, 9000)] {
            let size = texture_size(width, height, 16_384).into();
            let mut spent = 0;
            let picture = decode_image(&png(width, height), size, &mut spent).unwrap();
            assert_eq!(picture.size.map(|side| side as u32), size);
            assert!(spent >= DECODE_OVERHEAD);
        }
    }

    #[test]
    fn images_beyond_the_frame_allowance_wait_their_turn() {
        let ctx = context();
        let mut app = app(&ctx);
        let names: Vec<String> = (0..40).map(|i| format!("{i}.png")).collect();
        let assets = names.iter().map(|name| (name.as_str(), png(2, 2)));
        open_test_book(&mut app, assets.collect());
        let rows = names
            .chunks(4)
            .map(|row| row.iter().map(|name| vec![picture_block(name)]).collect())
            .collect();
        let blocks = [table(rows)];
        let loaded = |app: &ReaderApp| names.iter().filter(|name| is_loaded(app, name)).count();
        frame(&ctx, &mut app, &blocks, vec![]);
        let first = loaded(&app);
        assert!((1..40).contains(&first), "{first} loaded at once");
        for _ in 0..10 {
            frame(&ctx, &mut app, &blocks, vec![]);
        }
        assert_eq!(loaded(&app), 40);
    }

    #[test]
    fn textures_not_on_screen_make_room_for_new_ones() {
        let ctx = context();
        let mut app = app(&ctx);
        app.textures.clear();
        // Each counts as 50 MiB, so five fit in the budget.
        let size = [1600, 8192];
        let add = |app: &mut ReaderApp, key: &str, last_drawn| {
            let image = ColorImage::filled([1, 1], theme::BEAK);
            let handle = ctx.load_texture(key, image, TextureOptions::LINEAR);
            let texture = BookTexture::Loaded { handle, last_drawn };
            let image = BookImage::Known { size, texture };
            app.textures.insert(key.to_owned(), image);
        };
        add(&mut app, COVER_KEY, 0);
        for (key, last_drawn) in [("a", 7), ("b", 9), ("c", 8), ("d", 9), ("e", 6)] {
            add(&mut app, key, last_drawn);
        }
        assert!(app.make_room(texture_bytes(size), 9));
        let left = |app: &ReaderApp| {
            let keys = [COVER_KEY, "a", "b", "c", "d", "e"];
            keys.map(|key| is_loaded(app, key))
        };
        assert_eq!(left(&app), [true, true, true, true, true, false]);

        assert!(app.make_room(texture_bytes(size) * 3, 9));
        assert_eq!(left(&app), [true, false, true, false, true, false]);

        // The two in use this frame stay, and so nothing else is freed.
        assert!(!app.make_room(texture_bytes(size) * 4, 9));
        assert_eq!(left(&app), [true, false, true, false, true, false]);
    }

    #[test]
    fn only_safe_links_leave_the_app() {
        for (href, expected) in [
            (
                "https://example.com/a?b#c",
                Some("https://example.com/a?b#c"),
            ),
            ("HTTP://example.com", Some("HTTP://example.com")),
            (
                "MailTo:a@example.com?subject=x&bcc=b",
                Some("mailto:a@example.com"),
            ),
            ("mailto:?to=a@example.com", None),
            (
                "https://example.com/\" --x",
                Some("https://example.com/%22%20--x"),
            ),
            ("https://example.com/\nx", None),
            ("https://example.com/\0", None),
            ("file:///C:/x.exe", None),
            ("javascript:alert(1)", None),
            ("é", None),
            ("", None),
        ] {
            assert_eq!(external_url(href).as_deref(), expected, "{href:?}");
        }
        let url = |len: usize| format!("https://{}", "a".repeat(len - 8));
        assert!(external_url(&url(MAX_LINK_BYTES)).is_some());
        assert!(external_url(&url(MAX_LINK_BYTES + 1)).is_none());
        assert!(matches!(link_action("HTTPS://x"), LinkAction::External(_)));
        assert!(matches!(link_action("file:///x"), LinkAction::Internal(_)));
    }

    #[test]
    fn link_labels_show_where_the_link_goes() {
        assert_eq!(link_label("notes.xhtml#n1"), "notes.xhtml#n1");
        assert_eq!(link_label("mailto:a@b.nz?body=x"), "mailto:a@b.nz");
        assert_eq!(link_label("https://a\u{7}b"), "This link cannot be opened");
        for href in [
            "https://www.bank.example@evil.example/a@b",
            "HTTPS:///x:y@www.bank.example@evil.example/a@b",
        ] {
            assert_eq!(link_label(href), "https://evil.example/a@b");
        }
        assert_eq!(link_label("http://a.example\\@b"), "http://a.example\\@b");
        let long = link_label(&format!("https://example.com/{}", "é".repeat(600)));
        assert_eq!(long.chars().count(), MAX_LINK_LABEL + 1);
        assert!(long.starts_with("https://example.com/é") && long.ends_with("é…"));
    }

    #[test]
    fn resting_on_a_link_shows_its_destination() {
        let ctx = context();
        ctx.global_style_mut(|style| {
            style.interaction.tooltip_delay = 0.0;
            style.interaction.show_tooltips_only_when_still = false;
        });
        let mut app = app(&ctx);
        let blocks = [para(
            vec![text("ab "), link("7", "https://example.com/x"), text(" cd")],
            HtmlAlign::Left,
        )];
        let drawn = frame(&ctx, &mut app, &blocks, vec![]);
        let on_link = glyph_rect(&drawn, '7').center();
        let beside = glyph_rect(&drawn, 'd').center();
        for (pos, shown) in [(on_link, true), (beside, false)] {
            frame(
                &ctx,
                &mut app,
                &blocks,
                vec![egui::Event::PointerMoved(pos)],
            );
            let mut drawn = frame(&ctx, &mut app, &blocks, vec![]);
            for _ in 0..3 {
                drawn = frame(&ctx, &mut app, &blocks, vec![]);
            }
            assert_eq!(has_text(&drawn, "https://example.com/x"), shown);
        }
    }

    fn styled(text: &str, style: SpanStyle) -> Inline {
        Inline::Text {
            text: text.to_owned(),
            style,
            href: None,
        }
    }

    /// Baseline of the first painted `chr`, and its row's height.
    fn baseline(drawn: &Drawn, chr: char) -> (f32, f32) {
        for (pos, galley) in painted(drawn) {
            for row in &galley.rows {
                if let Some(glyph) = row.glyphs.iter().find(|g| g.chr == chr) {
                    return (pos.y + row.pos.y + glyph.pos.y, row.size.y);
                }
            }
        }
        panic!("{chr:?} was not painted");
    }

    /// Every straight line painted in a frame.
    fn painted_lines(drawn: &Drawn) -> Vec<([Pos2; 2], Stroke)> {
        drawn
            .output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::LineSegment { points, stroke } => Some((*points, *stroke)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn superscript_is_raised_and_subscript_lowered() {
        let ctx = context();
        let mut app = app(&ctx);
        let sup = SpanStyle {
            superscript: true,
            ..Default::default()
        };
        let sub = SpanStyle {
            subscript: true,
            ..Default::default()
        };
        let small = SpanStyle { scale: 0.8, ..sup };
        let plain = [para(vec![text("x")], HtmlAlign::Left)];
        let blocks = [para(
            vec![
                text("x"),
                styled("1", sup),
                styled("2", sub),
                styled("3", small),
            ],
            HtmlAlign::Left,
        )];
        for typeface in [Typeface::Sans, Typeface::Serif] {
            for size in [12.0, 17.0, 28.0, 40.0] {
                for line_height in [1.0, 1.2, 1.6, 2.2] {
                    app.state.typeface = typeface;
                    app.state.font_size = size;
                    app.state.line_height = line_height;
                    let (_, plain_height) = baseline(&frame(&ctx, &mut app, &plain, vec![]), 'x');
                    let drawn = frame(&ctx, &mut app, &blocks, vec![]);
                    let (normal, height) = baseline(&drawn, 'x');
                    assert_eq!(height, plain_height);
                    for (chr, raise) in [
                        ('1', SUPERSCRIPT_RAISE),
                        ('2', -SUBSCRIPT_DROP),
                        ('3', SUPERSCRIPT_RAISE),
                    ] {
                        let raised = normal - baseline(&drawn, chr).0;
                        assert!(
                            (raised - raise * size).abs() <= 2.0,
                            "{chr} at {size} is raised by {raised}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn lines_are_drawn_beside_their_own_text() {
        let ctx = context();
        let mut app = app(&ctx);
        let strike = SpanStyle {
            strike: true,
            ..Default::default()
        };
        // The justified row makes room for the first indent with an extra
        // character, which must not shift the lines.
        for align in [HtmlAlign::Left, HtmlAlign::Center, HtmlAlign::Justify] {
            let blocks = [Block::Paragraph {
                inlines: vec![
                    text("a"),
                    link(" L words M", "x"),
                    styled(" S", strike),
                    text(" end"),
                ],
                align,
                first_indent_em: 1.0,
            }];
            for line_height in [1.0, 1.6, 2.2] {
                app.state.line_height = line_height;
                let drawn = frame(&ctx, &mut app, &blocks, vec![]);
                let lines = painted_lines(&drawn);
                assert_eq!(lines.len(), 2, "{lines:?}");
                let (text_baseline, _) = baseline(&drawn, 'L');

                let ([start, end], stroke) = lines[0];
                assert_eq!(stroke.color, theme::MUTED);
                assert!((1.0..5.0).contains(&(start.y - text_baseline)));
                // From the first word to the last, without the space in front.
                assert!((start.x - glyph_rect(&drawn, 'L').left()).abs() < 1.0);
                assert!((end.x - glyph_rect(&drawn, 'M').right()).abs() < 1.0);

                let ([start, end], stroke) = lines[1];
                assert_eq!(stroke.color, theme::TEXT);
                assert!((2.0..8.0).contains(&(text_baseline - start.y)));
                assert!((start.x - glyph_rect(&drawn, 'S').left()).abs() < 1.0);
                assert!((end.x - glyph_rect(&drawn, 'S').right()).abs() < 1.0);
            }
        }
    }

    #[test]
    fn a_wrapped_link_is_underlined_on_every_row() {
        let ctx = context();
        let mut app = app(&ctx);
        let words = "several plain words to wrap ".repeat(8);
        let blocks = [para(vec![link(&words, "x")], HtmlAlign::Left)];
        let drawn = frame(&ctx, &mut app, &blocks, vec![]);
        let (_, galley) = painted(&drawn).remove(0);
        assert!(galley.rows.len() > 3);
        assert_eq!(painted_lines(&drawn).len(), galley.rows.len());
    }

    #[test]
    fn the_space_before_a_run_belongs_to_the_text_around_it() {
        let code = SpanStyle {
            code: true,
            ..Default::default()
        };
        let plain = SpanStyle::default();
        let split = |previous: &Inline, href| split_space(" b", code, href, Some(previous));
        assert_eq!(
            split(&text("a"), None),
            [(" ", plain, None), ("b", code, None)]
        );
        assert_eq!(split(&styled("a", code), None)[0], (" b", code, None));
        assert_eq!(
            split_space(" b", plain, Some("x"), Some(&link("a", "y")))[0],
            (" ", plain, None)
        );
        assert_eq!(
            split_space(" b", plain, Some("x"), Some(&link("a", "x")))[0],
            (" b", plain, Some("x"))
        );
    }

    fn entry(label: &str, chapter: usize, id: &str, children: Vec<TocNode>) -> TocNode {
        TocNode {
            label: label.to_owned(),
            chapter,
            fragment: (!id.is_empty()).then(|| id.to_owned()),
            children,
        }
    }

    /// The labels of the entries marked as current.
    fn marked(nodes: &[TocNode], mut current: Option<usize>) -> Vec<String> {
        let ctx = context();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for node in nodes {
                toc_node(ui, node, 0, &mut current, &mut None);
            }
        });
        output.textures_delta.clear();
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(shape) => Some(&shape.galley.job),
                _ => None,
            })
            .filter(|job| job.sections[0].format.color == theme::BEAK)
            .map(|job| job.text.clone())
            .collect()
    }

    #[test]
    fn only_the_first_entry_for_a_chapter_is_current() {
        let nodes = [
            entry("one", 0, "", vec![entry("in one", 0, "", vec![])]),
            entry("two", 1, "", vec![entry("in two", 1, "", vec![])]),
            entry("also two", 1, "", vec![]),
        ];
        let current = current_entry(&nodes, 1, 0.0, |_| None);
        assert_eq!(marked(&nodes, current), ["two"]);
        assert!(marked(&nodes, None).is_empty());
    }

    #[test]
    fn the_current_entry_follows_the_scroll_position() {
        let nodes = [
            entry("one", 0, "", vec![entry("end of one", 0, "z", vec![])]),
            entry(
                "two",
                2,
                "top",
                vec![
                    entry("middle", 2, "m", vec![]),
                    entry("lost", 2, "gone", vec![]),
                    entry("end", 2, "e", vec![]),
                ],
            ),
            // Out of order, so it must not win by being last.
            entry("cover", 0, "", vec![]),
        ];
        let place = |id: &str| match id {
            "top" => Some(CHAPTER_TOP),
            "m" => Some(500.0),
            "e" => Some(900.0),
            _ => None,
        };
        let current = |chapter, offset| current_entry(&nodes, chapter, offset, place);
        for (offset, expected) in [
            (0.0, "two"),
            (400.0, "two"),
            (500.0 - ANCHOR_MARGIN, "middle"),
            (850.0, "middle"),
            (5000.0, "end"),
        ] {
            assert_eq!(marked(&nodes, current(2, offset)), [expected], "{offset}");
        }
        // A chapter with no entry of its own carries on from the one before.
        assert_eq!(current_entry(&nodes[..1], 1, 0.0, place), Some(1));
        assert_eq!(current_entry(&nodes[1..2], 1, 0.0, place), None);
        // Before the chapter has been drawn.
        assert_eq!(
            marked(&nodes, current_entry(&nodes, 2, 0.0, |_| None)),
            ["two"]
        );
    }

    #[test]
    fn anchors_are_level_with_the_block_after_them() {
        let ctx = context();
        let mut app = app(&ctx);
        let named = |id: &str, chr: &str| {
            vec![
                Block::Anchor(id.into()),
                para(vec![text(chr)], HtmlAlign::Left),
            ]
        };
        let many = vec![named("wide", "W"); 12];
        let blocks = [
            named("plain", "P"),
            vec![Block::Quote(named("quote", "Q"))],
            vec![Block::List {
                ordered: false,
                start: 1,
                items: vec![named("item", "I"), named("next", "N")],
            }],
            vec![table(vec![
                vec![named("cell", "C")],
                vec![named("row", "R")],
            ])],
            vec![table(vec![many])],
            // A second use of an id does not move it.
            named("plain", "X"),
        ]
        .concat();
        let drawn = frame(&ctx, &mut app, &blocks, vec![]);
        for (id, chr) in [
            ("plain", 'P'),
            ("quote", 'Q'),
            ("item", 'I'),
            ("next", 'N'),
            ("cell", 'C'),
            ("row", 'R'),
            ("wide", 'W'),
        ] {
            let gap = glyph_rect(&drawn, chr).top() - drawn.anchors[id];
            assert!((0.0..4.0).contains(&gap), "{id}: {gap}");
        }
    }

    #[test]
    fn header_rows_have_a_rule_under_them() {
        let ctx = context();
        let mut app = app(&ctx);
        let row = |chr: &str| vec![vec![para(vec![text(chr)], HtmlAlign::Left)]; 2];
        let mut lines = |header_rows| {
            let blocks = [Block::Table {
                rows: vec![row("a"), row("b")],
                header_rows,
            }];
            let drawn = frame(&ctx, &mut app, &blocks, vec![]);
            (painted_lines(&drawn), drawn)
        };
        let (found, drawn) = lines(1);
        let [([start, end], stroke)] = found[..] else {
            panic!("expected one line: {found:?}");
        };
        assert_eq!(stroke, Stroke::new(1.0, theme::LINE));
        assert_eq!(end.x - start.x, WIDTH);
        let above = start.y - glyph_rect(&drawn, 'a').bottom();
        let below = glyph_rect(&drawn, 'b').top() - start.y;
        assert!(above > 2.0 && below > 2.0, "{above} {below}");
        assert!((above - below).abs() < 3.0, "{above} {below}");
        // There is nothing to separate without rows of both kinds.
        for header_rows in [0, 2, usize::MAX] {
            assert!(lines(header_rows).0.is_empty(), "{header_rows}");
        }
    }

    #[test]
    fn anchors_do_not_widen_a_table_column() {
        let cell = [
            Block::Anchor("x".into()),
            para(vec![text("four")], HtmlAlign::Left),
        ];
        assert_eq!(cell_length(&cell), 4);
    }

    #[test]
    fn places_to_go_back_to_are_limited() {
        let ctx = context();
        let mut app = app(&ctx);
        assert!(!app.follow_link("#x"));
        app.go_back();
        open_test_book(&mut app, vec![]);
        assert!(!app.follow_link("gone.xhtml#x"));
        for _ in 0..MAX_HISTORY + 5 {
            assert!(app.follow_link("#x"));
        }
        let Screen::Reader(reader) = &app.screen else {
            panic!("expected the reader");
        };
        assert_eq!(reader.history.len(), MAX_HISTORY);
    }

    #[test]
    fn bullets_are_level_with_their_text() {
        let ctx = context();
        let mut app = app(&ctx);
        let blocks = [Block::List {
            ordered: false,
            start: 1,
            items: vec![vec![para(vec![text("x")], HtmlAlign::Left)]],
        }];
        for (size, line_height) in [(12.0, 1.2), (17.0, 1.6), (40.0, 2.2)] {
            app.state.font_size = size;
            app.state.line_height = line_height;
            let drawn = frame(&ctx, &mut app, &blocks, vec![]);
            let bullet = drawn
                .output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(shape) if shape.rect.width() == 4.0 => Some(shape.rect),
                    _ => None,
                })
                .unwrap();
            let raise = baseline(&drawn, 'x').0 - bullet.center().y;
            assert!((raise - size * 0.27).abs() < 2.5, "{raise} at {size}");
        }
    }

    #[test]
    fn a_quote_bar_ends_with_its_text() {
        let ctx = context();
        let mut app = app(&ctx);
        let blocks = [Block::Quote(vec![para(vec![text("x")], HtmlAlign::Left)])];
        let drawn = frame(&ctx, &mut app, &blocks, vec![]);
        let ([start, end], _) = painted_lines(&drawn)[0];
        let (pos, galley) = painted(&drawn).remove(0);
        assert!((start.y - pos.y).abs() < 1.0);
        let gap = end.y - (pos.y + galley.size().y);
        assert!((0.0..5.0).contains(&gap), "{gap}");
    }

    /// Show these blocks as the open book's only chapter, split and measured as
    /// the real thing is, but with nothing measured ahead of time.
    fn open_blocks(app: &mut ReaderApp, blocks: Vec<Block>) {
        open_test_book(app, vec![]);
        let mut anchors = Anchors::new();
        let blocks = split_large(blocks, column_weights);
        for (i, block) in blocks.iter().enumerate() {
            find_anchors(block, i, &mut anchors);
        }
        let chapter = Chapter {
            bytes: 0,
            blocks: Arc::new(blocks),
            anchors: Arc::new(anchors),
            last_drawn: 0,
        };
        app.blocks.insert(0, chapter);
        app.set_measure_limit(0);
    }

    fn reader_page(app: &ReaderApp) -> &PageLayout {
        let Screen::Reader(reader) = &app.screen else {
            panic!("expected the reader");
        };
        reader.page.as_ref().expect("the page has been drawn")
    }

    /// Draw the whole interface for one frame.
    fn app_frame(
        ctx: &Context,
        app: &mut ReaderApp,
        width: f32,
        events: Vec<egui::Event>,
    ) -> Drawn {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 700.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
        output.textures_delta.clear();
        Drawn {
            output,
            actions: Vec::new(),
            bounds: Rect::NOTHING,
            anchors: HashMap::new(),
        }
    }

    fn wheel(distance: f32) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(Pos2::new(400.0, 300.0)),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -distance),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    /// Where the text starting with `P` is painted, from the top down.
    fn places(drawn: &Drawn) -> Vec<(String, f32)> {
        painted(drawn)
            .into_iter()
            .filter(|(_, galley)| galley.text().starts_with('P') && galley.text() != "PREVIOUS")
            .filter(|(pos, _)| (0.0..700.0).contains(&pos.y))
            .map(|(pos, galley)| (galley.text().to_owned(), pos.y))
            .collect()
    }

    /// Paragraphs of all lengths, each starting with its number.
    fn long_chapter(count: usize) -> Vec<Block> {
        (0..count)
            .map(|i| {
                let words = "some words ".repeat(i * 7 % 60);
                para(vec![text(&format!("P{i} {words}"))], HtmlAlign::Left)
            })
            .collect()
    }

    #[test]
    fn a_long_chapter_is_laid_out_only_where_it_is_seen() {
        let ctx = context();
        let mut app = app(&ctx);
        open_blocks(&mut app, long_chapter(50_000));
        let first = app_frame(&ctx, &mut app, 1100.0, vec![]);
        assert!(places(&first)[0].0.starts_with("P0 "));
        assert!((1..80).contains(&app.layout_counts().0));

        app.set_measure_limit(100);
        for events in [vec![], wheel(500.0), wheel(-200.0), vec![], wheel(90_000.0)] {
            app_frame(&ctx, &mut app, 1100.0, events);
            let (laid_out, left) = app.layout_counts();
            assert!((100..250).contains(&laid_out), "{laid_out}");
            assert!(left > 40_000);
        }
    }

    #[test]
    fn the_view_stays_still_while_the_chapter_is_measured() {
        let ctx = context();
        let mut app = app(&ctx);
        for fraction in [0.0, 0.31, 0.5004, 1.0] {
            open_blocks(&mut app, long_chapter(2_000));
            app.scroll_to_fraction(fraction);
            let start = places(&app_frame(&ctx, &mut app, 1100.0, vec![]));
            assert!(start.len() > 1);
            let estimate = reader_page(&app).total();
            app.set_measure_limit(150);
            let mut frames = 0;
            while app.layout_counts().1 > 0 {
                let now = places(&app_frame(&ctx, &mut app, 1100.0, vec![]));
                assert_eq!(now, start, "{fraction}");
                frames += 1;
            }
            assert!((10..20).contains(&frames), "{frames}");
            // It was worth checking: the heights did change.
            assert!((reader_page(&app).total() - estimate).abs() > 1000.0);
            let mut drawn = app_frame(&ctx, &mut app, 1100.0, vec![]);
            for _ in 0..30 {
                drawn = app_frame(&ctx, &mut app, 1100.0, vec![]);
            }
            assert_eq!(places(&drawn), start);
            // Nothing is left to do, so the app rests.
            for viewport in drawn.output.viewport_output.values() {
                assert!(!viewport.repaint_delay.is_zero());
            }
        }
    }

    #[test]
    fn scrolling_up_into_unmeasured_blocks_is_smooth() {
        let ctx = context();
        let mut app = app(&ctx);
        open_blocks(&mut app, long_chapter(3_000));
        app.scroll_to_fraction(0.7);
        let mut before = places(&app_frame(&ctx, &mut app, 1100.0, vec![]));
        let mut travelled = 0.0;
        for _ in 0..40 {
            let offset = reader_page(&app).scroll - reader_page(&app).offset;
            let after = places(&app_frame(&ctx, &mut app, 1100.0, wheel(-120.0)));
            let shared = before
                .iter()
                .find_map(|(name, y)| Some(after.iter().find(|(n, _)| n == name)?.1 - y));
            let moved = shared.expect("some of the text is still in view");
            assert!((moved + offset).abs() <= 1.0, "{moved} for {offset}");
            travelled += moved;
            before = after;
        }
        assert!(travelled > 1000.0);
    }

    #[test]
    fn a_link_far_into_a_long_chapter_lands_at_once() {
        let ctx = context();
        let mut app = app(&ctx);
        let mut blocks = long_chapter(50_000);
        blocks.insert(45_000, Block::Anchor("far".into()));
        let inner = vec![
            para(vec![text(&"Before ".repeat(400))], HtmlAlign::Left),
            Block::Anchor("inside".into()),
            para(vec![text("Pinside")], HtmlAlign::Left),
        ];
        blocks.insert(30_000, Block::Quote(inner));
        open_blocks(&mut app, blocks);
        app_frame(&ctx, &mut app, 1100.0, vec![]);
        for (id, wanted) in [("far", "P45000 "), ("inside", "Pinside")] {
            // The link is to a chapter this test book does not list.
            app.go_to(0, Some(id.to_owned()));
            let mut top = Vec::new();
            for _ in 0..2 {
                top = places(&app_frame(&ctx, &mut app, 1100.0, vec![]));
                assert!(app.layout_counts().0 < 80);
            }
            let found = top.iter().find(|(name, _)| name.starts_with(wanted));
            let (_, y) = found.unwrap_or_else(|| panic!("{wanted} is not in view: {top:?}"));
            assert!((y - BAR_HEIGHT - ANCHOR_MARGIN).abs() <= 1.0, "{id}: {y}");
        }
    }

    #[test]
    fn a_measured_block_is_as_tall_as_when_it_is_drawn() {
        let ctx = context();
        let mut app = app(&ctx);
        let blocks = mixed_chapter();
        for width in [1100.0, 420.0] {
            open_blocks(&mut app, blocks.clone());
            app.set_measure_limit(usize::MAX);
            app_frame(&ctx, &mut app, width, vec![]);
            assert_eq!(app.layout_counts().1, 0);
            let measured = reader_page(&app).heights.clone();
            assert!(measured.iter().all(|height| height.is_sign_positive()));
            for _ in 0..200 {
                app_frame(&ctx, &mut app, width, wheel(300.0));
            }
            let page = reader_page(&app);
            assert_eq!(page.offset, page.max_offset);
            assert_eq!(page.progress, 1.0);
            assert_eq!(page.heights, measured);
        }
    }

    /// Everything painted for blocks laid out in one go: text, and the ends of
    /// vertical lines.
    fn painted_whole(blocks: &[Block]) -> (Vec<(String, Pos2)>, Vec<[Pos2; 2]>) {
        let ctx = context();
        let mut app = app(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(700.0, 2.5e5))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            draw_blocks(ui, &mut app, "", 0, blocks, &mut DrawTally::default());
        });
        output.textures_delta.clear();
        let drawn = Drawn {
            output,
            actions: Vec::new(),
            bounds: Rect::NOTHING,
            anchors: HashMap::new(),
        };
        let texts = painted(&drawn).into_iter();
        let texts = texts.map(|(pos, galley)| (galley.text().to_owned(), pos));
        let lines = painted_lines(&drawn).into_iter().map(|(ends, _)| ends);
        let lines = lines.filter(|[start, end]| start.x == end.x);
        (texts.collect(), lines.collect())
    }

    #[test]
    fn pieces_look_like_the_whole_block() {
        let words = |i: usize| format!("Entry {i} {}", "and more words ".repeat(i % 9));
        let paras = |count: usize| -> Vec<Block> {
            let one = |i| para(vec![text(&words(i))], HtmlAlign::Left);
            (0..count).map(one).collect()
        };
        let list = |ordered, count: usize| Block::List {
            ordered,
            start: 1,
            items: paras(count).into_iter().map(|b| vec![b]).collect(),
        };
        let rows = |count: usize, columns: usize| Block::Table {
            rows: (0..count)
                .map(|i| vec![vec![para(vec![text(&words(i))], HtmlAlign::Left)]; columns])
                .collect(),
            header_rows: 1,
        };
        let after = para(vec![text("after")], HtmlAlign::Left);
        for (name, block) in [
            ("quote", Block::Quote(paras(250))),
            ("bullets", list(false, 250)),
            ("numbers", list(true, 250)),
            ("table", rows(120, 2)),
            ("wide table", rows(25, 12)),
            (
                "list in a quote",
                Block::Quote(vec![
                    paras(1).remove(0),
                    list(false, 250),
                    paras(1).remove(0),
                ]),
            ),
            (
                "quote in a list",
                Block::List {
                    ordered: false,
                    start: 1,
                    items: vec![paras(2), vec![Block::Quote(paras(250))], paras(2)],
                },
            ),
            ("cell", table(vec![vec![paras(250)], vec![paras(2)]])),
            (
                "lines",
                Block::Pre(
                    (0..3_400)
                        .map(|i| format!("a line of code {i}\n"))
                        .collect(),
                ),
            ),
        ] {
            let pieces = split_large(vec![block.clone(), after.clone()], column_weights);
            assert!(pieces.len() > 2, "{name}");
            let (whole, whole_bars) = painted_whole(&[block, after.clone()]);
            let (split, split_bars) = painted_whole(&pieces);
            if name == "lines" {
                assert_eq!(whole.last(), split.last());
                continue;
            }
            assert_eq!(whole.len(), split.len(), "{name}");
            for (a, b) in whole.iter().zip(&split) {
                assert_eq!(a.0, b.0, "{name}");
                assert_eq!(a.1.y, b.1.y, "{name}: {}", a.0);
                // The room for the numbers is for any with as many digits.
                let slack = if name == "numbers" { 6.0 } else { 0.0 };
                assert!((a.1.x - b.1.x).abs() <= slack, "{name}: {a:?} {b:?}");
            }
            // The bar beside a quote has no gaps and ends at the same place.
            let length = |bars: &[[Pos2; 2]]| bars.iter().map(|b| b[1].y - b[0].y).sum::<f32>();
            assert_eq!(length(&whole_bars), length(&split_bars), "{name}");
            assert_eq!(
                whole_bars.last().map(|bar| bar[1]),
                split_bars.last().map(|bar| bar[1]),
                "{name}"
            );
        }
    }

    #[test]
    fn enormous_blocks_are_laid_out_in_part() {
        let one = |i: usize| para(vec![text(&format!("P{i}"))], HtmlAlign::Left);
        let many = |count: usize| (0..count).map(one).collect::<Vec<_>>();
        let cells = |count: usize| many(count).into_iter().map(|b| vec![b]).collect::<Vec<_>>();
        let list = |items| Block::List {
            ordered: true,
            start: 1,
            items,
        };
        let mut nested = Block::Quote(many(30_000));
        for _ in 0..12 {
            nested = list(vec![vec![nested]]);
        }
        let fragments = (0..60_000).map(|i| match i % 3 {
            0 => Inline::Break,
            1 => link(&format!("P{i} "), "x"),
            _ => text("b "),
        });
        for (name, block) in [
            ("list", list(cells(30_000))),
            ("quote", Block::Quote(many(30_000))),
            (
                "table",
                table(cells(30_000).into_iter().map(|c| vec![c]).collect()),
            ),
            ("one row", table(vec![cells(30_000)])),
            ("one cell", table(vec![vec![many(30_000)]])),
            ("nested", nested),
            ("fragments", para(fragments.collect(), HtmlAlign::Justify)),
            (
                "text",
                para(vec![text(&"Plain ".repeat(300_000))], HtmlAlign::Left),
            ),
            (
                "unbroken",
                para(vec![text(&"P".repeat(500_000))], HtmlAlign::Left),
            ),
            ("preformatted", Block::Pre("P line\n".repeat(100_000))),
            (
                "nothing",
                Block::Quote(vec![para(vec![], HtmlAlign::Left); 100_000]),
            ),
        ] {
            let ctx = context();
            let mut app = app(&ctx);
            open_blocks(&mut app, vec![block]);
            for events in [vec![], wheel(400.0), wheel(9_000.0), vec![]] {
                let drawn = app_frame(&ctx, &mut app, 1100.0, events);
                let is_seen = painted(&drawn).iter().any(|(pos, galley)| {
                    let text = galley.text();
                    let area = Rect::from_min_size(*pos, galley.size());
                    text.contains('P') && text != "PREVIOUS" && area.y_range().contains(300.0)
                        || text.starts_with('P') && (100.0..600.0).contains(&pos.y)
                });
                assert!(is_seen || name == "nothing", "{name}");
                let (laid_out, _) = app.layout_counts();
                assert!(laid_out < 3_000, "{name}: {laid_out}");
                let glyphs: usize = painted(&drawn)
                    .iter()
                    .map(|(_, galley)| galley.text().len())
                    .sum();
                assert!(glyphs < 120_000, "{name}: {glyphs}");
            }
        }
    }

    #[test]
    fn a_block_out_of_view_reads_no_picture() {
        let ctx = context();
        let mut app = app(&ctx);
        let mut blocks = long_chapter(400);
        blocks.push(picture_block("late.png"));
        open_blocks(&mut app, blocks);
        app.set_measure_limit(200);
        for _ in 0..5 {
            app_frame(&ctx, &mut app, 1100.0, wheel(50.0));
        }
        // Not even once everything else has been measured.
        assert_eq!(app.layout_counts().1, 0);
        assert!(!app.textures.contains_key("late.png"));
        app.scroll_to_fraction(1.0);
        app_frame(&ctx, &mut app, 1100.0, vec![]);
        assert!(app.textures.contains_key("late.png"));
    }

    #[test]
    fn the_place_survives_a_change_of_size() {
        let ctx = context();
        let mut app = app(&ctx);
        open_blocks(&mut app, long_chapter(2_000));
        app.scroll_to_fraction(900.0 / 2_000.0);
        app.set_measure_limit(40);
        for size in [17.0, 30.0, 12.0, 17.0] {
            for width in [1100.0, 700.0, 380.0, 1100.0] {
                app.state.font_size = size;
                for _ in 0..3 {
                    let drawn = app_frame(&ctx, &mut app, width, vec![]);
                    let (name, y) = places(&drawn).remove(0);
                    assert!(name.starts_with("P900 "), "{name} at {width}, {size}");
                    assert!((y - BAR_HEIGHT).abs() <= 1.0, "{y} at {width}, {size}");
                }
            }
        }
    }

    #[test]
    fn long_chapters_make_room_for_each_other() {
        let ctx = context();
        let mut app = app(&ctx);
        open_test_book(&mut app, vec![]);
        let add = |app: &mut ReaderApp, index: usize, last_drawn| {
            let mut chapter = Chapter::parse("<p>x</p>");
            chapter.bytes = MAX_CHAPTER_BYTES / 2;
            chapter.last_drawn = last_drawn;
            app.blocks.insert(index, chapter);
        };
        for (index, last_drawn) in [(1, 5), (2, 3), (3, 4)] {
            add(&mut app, index, last_drawn);
        }
        app.chapter(4, 6);
        let mut kept: Vec<_> = app.blocks.keys().copied().collect();
        kept.sort_unstable();
        assert_eq!(kept, [1, 3, 4]);
    }
}

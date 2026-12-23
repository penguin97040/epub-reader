//! Screens and widgets, styled with the project visual system: dark only,
//! solid black, square corners, one beak accent.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use egui::{
    Align, Align2, ColorImage, Context, CornerRadius, FontFamily, FontId, Frame, Id, Image, Key,
    Layout, Margin, Order, PointerButton, Pos2, Rangef, Rect, Response, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2, ViewportCommand,
};

use crate::book::{Book, TocNode};
use crate::render::{Align as HtmlAlign, Block, Inline, parse_blocks};
use crate::state::{Position, State, Typeface};
use crate::theme;

const WINDOW_ICON: &[u8] = include_bytes!("../assets/icon-256.png");
const BAR_HEIGHT: f32 = 48.0;
const TOC_WIDTH: f32 = 190.0;
/// How close to the window edge the pointer must be to resize the window.
const RESIZE_MARGIN: i8 = 5;
/// The sidebar cover's key, as stored in the book's assets.
const COVER_KEY: &str = "cover:__";
/// Book images are scaled down to these limits before upload.
const MAX_IMAGE_WIDTH: u32 = 1600;
const MAX_IMAGE_SIDE: u32 = 8192;

pub struct ReaderApp {
    pub state: State,
    screen: Screen,
    error: Option<String>,
    pending_path: Option<PathBuf>,
    /// Images of the chapter on screen; `None` marks one that failed to load.
    textures: HashMap<String, Option<TextureHandle>>,
    blocks: HashMap<usize, Arc<Vec<Block>>>,
    icon: Option<TextureHandle>,
    settings_open: bool,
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
    fraction: f32,
    restore: Option<f32>,
    pending_offset: Option<f32>,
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
    ToggleSettings,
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
        ctx.set_visuals(theme::visuals());
        // We own the zoom shortcuts so the chosen UI scale is saved with the
        // rest of the settings.
        ctx.options_mut(|options| options.zoom_with_keyboard = false);

        ctx.set_zoom_factor(state.ui_scale);
        let icon = window_icon().map(|data| {
            let image = ColorImage::from_rgba_unmultiplied(
                [data.width as usize, data.height as usize],
                data.rgba.as_slice(),
            );
            ctx.load_texture("app-icon", image, TextureOptions::LINEAR)
        });

        Self {
            state,
            screen: Screen::Home,
            error: None,
            pending_path,
            textures: HashMap::new(),
            blocks: HashMap::new(),
            icon,
            settings_open: false,
        }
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
                    book,
                    show_toc: false,
                    pending_offset: None,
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
                    fraction: r.fraction,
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
                            .color(theme::BEAK),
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

    fn texture_for(&mut self, ctx: &Context, key: &str) -> Option<TextureHandle> {
        if let Some(cached) = self.textures.get(key) {
            return cached.clone();
        }
        let handle = self.load_texture(ctx, key);
        self.textures.insert(key.to_owned(), handle.clone());
        handle
    }

    fn load_texture(&self, ctx: &Context, key: &str) -> Option<TextureHandle> {
        let decoded;
        let bytes: &[u8] = if let Some(rest) = key.strip_prefix("data:") {
            let (_, b64) = rest.split_once(',')?;
            use base64::{Engine, engine::general_purpose::STANDARD};
            decoded = STANDARD.decode(b64.trim()).ok()?;
            &decoded
        } else {
            self.current_asset(key)?
        };
        let mut img = image::load_from_memory(bytes).ok()?;
        if img.width() == 0 || img.height() == 0 {
            return None;
        }
        let max_side = ctx.input(|i| i.max_texture_side);
        let (width, height) = texture_size(img.width(), img.height(), max_side);
        if (width, height) != (img.width(), img.height()) {
            img = img.resize_exact(width, height, image::imageops::FilterType::Triangle);
        }
        let rgba = img.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let color = ColorImage::from_rgba_unmultiplied(size, rgba.as_flat_samples().as_slice());
        Some(ctx.load_texture(format!("book-{key}"), color, TextureOptions::LINEAR))
    }

    fn current_asset(&self, key: &str) -> Option<&[u8]> {
        let Screen::Reader(reader) = &self.screen else {
            return None;
        };
        let asset = reader.book.assets.get(key).or_else(|| {
            let needle = key.rsplit('/').next().unwrap_or(key);
            reader
                .book
                .assets
                .iter()
                .find(|(k, _)| k.rsplit('/').next() == Some(needle))
                .map(|(_, v)| v)
        });
        asset.map(Vec::as_slice)
    }

    /// Show another chapter from its top, remembering the place being left.
    fn change_chapter(&mut self, chapter: usize) {
        self.save_position();
        if let Screen::Reader(reader) = &mut self.screen {
            reader.chapter = chapter;
            reader.fraction = 0.0;
            reader.restore = Some(0.0);
            reader.pending_offset = None;
            // Free the old chapter's images; the sidebar still needs the cover.
            self.textures.retain(|key, _| key == COVER_KEY);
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

    /// Scroll the chapter to a fraction of its height, over the next two
    /// frames. Returns whether a book is open.
    pub fn scroll_to_fraction(&mut self, fraction: f32) -> bool {
        let Screen::Reader(reader) = &mut self.screen else {
            return false;
        };
        reader.restore = Some(sanitise_fraction(fraction));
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
        let (open, contents, settings) = ctx.input(|i| {
            let command = i.modifiers.command;
            (
                command && i.key_pressed(Key::O),
                command && first_press(&i.events, Key::B),
                command && first_press(&i.events, Key::Comma),
            )
        });

        if open {
            self.pick_file(ctx);
        }
        if contents && let Screen::Reader(reader) = &mut self.screen {
            reader.show_toc = !reader.show_toc;
        }
        if settings {
            self.settings_open = !self.settings_open;
        }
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
                BarAction::ToggleSettings => {
                    self.settings_open = !self.settings_open;
                    ctx.request_repaint();
                }
            }
        }
    }

    fn top_bar(&self, ui: &mut Ui) -> BarOutput {
        let is_reader = matches!(self.screen, Screen::Reader(_));
        let is_about = matches!(self.screen, Screen::About);
        let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        let settings_open = self.settings_open;
        let narrow = ui.available_width() < 820.0;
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
                    Sense::click_and_drag(),
                );
                if drag.drag_started_by(PointerButton::Primary) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
                }
                if drag.double_clicked() {
                    ui.ctx()
                        .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                }

                ui.allocate_ui_with_layout(
                    rect.size(),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add_space(if cfg!(target_os = "macos") { 78.0 } else { 8.0 });
                        if let Some(icon) = &icon {
                            ui.add(Image::new(icon).fit_to_exact_size(Vec2::splat(22.0)));
                        }

                        if is_reader {
                            ui.add_space(4.0);
                            if icon_button(ui, Icon::Contents, contents_open)
                                .on_hover_text("Contents (Ctrl+B)")
                                .clicked()
                            {
                                actions.push(BarAction::Contents);
                            }
                        }

                        if is_reader || is_about {
                            ui.add_space(4.0);
                            if icon_button(ui, Icon::Back, false)
                                .on_hover_text("Library")
                                .clicked()
                            {
                                actions.push(BarAction::Home);
                            }
                            ui.add_space(6.0);
                            if is_about {
                                ui.label(muted_label("About & licences"));
                            } else if !narrow {
                                let title_width = (ui.available_width() - 330.0).clamp(60.0, 360.0);
                                ui.add_sized(
                                    [title_width, 20.0],
                                    egui::Label::new(
                                        RichText::new(&title)
                                            .font(theme::body_font(15.0))
                                            .color(theme::MUTED),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                            }
                        } else {
                            ui.add_space(8.0);
                            if !narrow {
                                ui.label(
                                    RichText::new("EPUB READER")
                                        .font(FontId::new(
                                            15.0,
                                            FontFamily::Name(theme::FONT_DISPLAY.into()),
                                        ))
                                        .color(theme::TEXT),
                                );
                            }
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if !cfg!(target_os = "macos") {
                                ui.add_space(4.0);
                                if icon_button(ui, Icon::Close, false)
                                    .on_hover_text("Close")
                                    .clicked()
                                {
                                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                                }
                                let (icon, tooltip) = if maximized {
                                    (Icon::Restore, "Restore")
                                } else {
                                    (Icon::Maximise, "Maximise")
                                };
                                if icon_button(ui, icon, false)
                                    .on_hover_text(tooltip)
                                    .clicked()
                                {
                                    ui.ctx()
                                        .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                                }
                                if icon_button(ui, Icon::Minimise, false)
                                    .on_hover_text("Minimise")
                                    .clicked()
                                {
                                    ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
                                }
                                ui.add_space(6.0);
                                bar_separator(ui);
                            }

                            let gear = icon_button(ui, Icon::Settings, settings_open)
                                .on_hover_text("Settings (Ctrl+,)");
                            settings_rect = gear.rect;
                            if gear.clicked() {
                                actions.push(BarAction::ToggleSettings);
                            }

                            ui.add_space(2.0);
                            if icon_button(ui, Icon::Open, false)
                                .on_hover_text("Open book (Ctrl+O)")
                                .clicked()
                            {
                                actions.push(BarAction::Open);
                            }

                            if is_reader {
                                ui.add_space(2.0);
                                if !narrow {
                                    if bar_text_button(ui, "A+")
                                        .on_hover_text("Bigger text")
                                        .clicked()
                                    {
                                        actions.push(BarAction::Bigger);
                                    }
                                    if bar_text_button(ui, "A−")
                                        .on_hover_text("Smaller text")
                                        .clicked()
                                    {
                                        actions.push(BarAction::Smaller);
                                    }
                                    ui.add_space(2.0);
                                }
                            }
                        });
                    },
                );

                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom() - 0.5,
                    Stroke::new(1.0, theme::LINE),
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

        let width = (ctx.content_rect().width() - 24.0).clamp(260.0, 300.0);
        let x = (ctx.content_rect().right() - width - 32.0).max(10.0);
        let mut open_about = false;
        let mut reset = false;

        let popover = egui::Window::new("Settings")
            .id(Id::unique("settings_popover"))
            .order(Order::Tooltip)
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .movable(false)
            .fixed_pos(Pos2::new(x, BAR_HEIGHT + 8.0))
            .frame(
                Frame::NONE
                    .fill(theme::BLACK)
                    .stroke(Stroke::new(1.0, theme::LINE))
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(width);
                ui.set_max_width(width);

                setting_row(ui, "Typeface", |ui| {
                    if let Some(typeface) = typeface_choice(ui, self.state.typeface) {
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
                        self.state.column_width = (self.state.column_width - 20.0).max(480.0);
                        self.state.save();
                    }
                    if plus {
                        self.state.column_width = (self.state.column_width + 20.0).min(900.0);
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
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.settings_open = false;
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
                                        let title_width = (ui.available_width() - 100.0).max(80.0);
                                        let label = ui
                                            .allocate_ui_with_layout(
                                                Vec2::new(title_width, 28.0),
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
                                                        .selectable(false)
                                                        .sense(Sense::click()),
                                                    )
                                                },
                                            )
                                            .inner;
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
                                        .color(theme::BEAK),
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
                        ui.label(
                            RichText::new(include_str!("../assets/fonts/OFL-Geist.txt").trim())
                                .font(FontId::new(
                                    11.0,
                                    FontFamily::Name(theme::FONT_MONO.into()),
                                ))
                                .color(theme::MUTED),
                        );
                        ui.add_space(60.0);
                    });
                });
            });
    }

    // -- Reader -----------------------------------------------------------

    fn reader_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut toc_jump: Option<usize> = None;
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

        let (show_toc, toc, current) = match &self.screen {
            Screen::Reader(reader) => (reader.show_toc, reader.toc.clone(), reader.chapter),
            _ => (false, Arc::default(), 0),
        };

        if show_toc {
            egui::Panel::left("reader_toc")
                .frame(Frame::NONE.fill(theme::BLACK))
                .exact_size(TOC_WIDTH)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.add_space(12.0);
                    if let Some(texture) = self.texture_for(&ctx, COVER_KEY) {
                        ui.add(
                            Image::new(&texture)
                                .max_size(Vec2::new(ui.available_width() - 16.0, 260.0)),
                        );
                        ui.add_space(12.0);
                    }
                    ui.label(muted_label("CONTENTS"));
                    ui.add_space(8.0);
                    ScrollArea::vertical().id_salt("toc").show(ui, |ui| {
                        for node in toc.iter() {
                            toc_node(ui, node, 0, current, &mut toc_jump);
                        }
                    });
                });
        }

        let chapters = match &self.screen {
            Screen::Reader(r) => r.book.chapters.len(),
            _ => 0,
        };

        egui::Panel::bottom("reader_bottom")
            .frame(
                Frame::NONE
                    .fill(theme::BLACK)
                    .inner_margin(Margin::symmetric(16, 8)),
            )
            .show(ui, |ui| {
                let fraction = self.reader_fraction();
                let chapter = match &self.screen {
                    Screen::Reader(r) => r.chapter,
                    _ => 0,
                };
                ui.horizontal(|ui| {
                    if nb_button(ui, "Previous", false).clicked() {
                        chapter_delta -= 1;
                    }
                    let overall = if chapters > 0 {
                        ((chapter as f32 + fraction) / chapters as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if nb_button(ui, "Next", false).clicked() {
                            chapter_delta += 1;
                        }
                        ui.add_space(12.0);
                        let width = ui.available_width().max(40.0);
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(width, 10.0), Sense::hover());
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
                });
            });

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
                let (chapter_index, restore, pending_offset, base) = match &mut self.screen {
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
                            reader.pending_offset.take(),
                            base,
                        )
                    }
                    _ => return Vec::new(),
                };

                let blocks = self
                    .blocks
                    .entry(chapter_index)
                    .or_insert_with(|| match &self.screen {
                        Screen::Reader(reader) => reader
                            .book
                            .chapters
                            .get(chapter_index)
                            .map(|c| Arc::new(parse_blocks(&c.html)))
                            .unwrap_or_default(),
                        _ => Arc::default(),
                    })
                    .clone();

                let mut area = ScrollArea::vertical()
                    .id_salt(("chapter", chapter_index))
                    .auto_shrink(false);
                if let Some(offset) = pending_offset {
                    area = area.vertical_scroll_offset(offset);
                }
                let column_width = self.state.column_width;
                let output = area.show(ui, |ui| {
                    column(ui, column_width, |ui| {
                        ui.add_space(32.0);
                        let actions = draw_blocks(ui, self, &base, chapter_index, &blocks);
                        ui.add_space(64.0);
                        actions
                    })
                });

                let scrollable = (output.content_size.y - output.inner_rect.height()).max(1.0);
                if let Screen::Reader(reader) = &mut self.screen {
                    if let Some(fraction) = restore {
                        let target = (fraction * scrollable).clamp(0.0, scrollable);
                        reader.pending_offset = Some(target);
                        ctx.request_repaint();
                    } else {
                        reader.fraction =
                            (output.state.clamped_offset().y / scrollable).clamp(0.0, 1.0);
                    }
                }
                output.inner
            })
            .inner;

        for action in drawn {
            match action {
                LinkAction::External(url) => {
                    let _ = open::that_detached(url);
                }
                LinkAction::Internal(target) => {
                    let index = match &self.screen {
                        Screen::Reader(reader) => {
                            let base = reader
                                .book
                                .chapters
                                .get(reader.chapter)
                                .map(|c| c.base.as_str())
                                .unwrap_or_default();
                            find_chapter(&reader.book, base, &target)
                        }
                        _ => None,
                    };
                    if let Some(index) = index {
                        self.change_chapter(index);
                    }
                }
            }
        }

        if let Some(jump) = toc_jump
            && jump < chapters
        {
            self.change_chapter(jump);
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

    fn reader_fraction(&self) -> f32 {
        match &self.screen {
            Screen::Reader(r) => r.fraction,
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

fn toc_node(ui: &mut Ui, node: &TocNode, depth: usize, current: usize, jump: &mut Option<usize>) {
    ui.horizontal(|ui| {
        ui.add_space(8.0 + depth as f32 * 16.0);
        let colour = if node.chapter == current {
            theme::BEAK
        } else {
            theme::MUTED
        };
        let response = ui.add(
            egui::Label::new(
                RichText::new(&node.label)
                    .font(theme::body_font(theme::BODY_SIZE - 1.0))
                    .color(colour),
            )
            .truncate()
            .selectable(false)
            .sense(Sense::click()),
        );
        let response = response.on_hover_text(&node.label);
        if response.clicked() {
            *jump = Some(node.chapter);
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand);
    });
    for child in &node.children {
        toc_node(ui, child, depth + 1, current, jump);
    }
}

// -- shared widgets -------------------------------------------------------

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

/// Flat 32 × 30 icon button, matching MD Viewer's toolbar.
fn icon_button(ui: &mut Ui, icon: Icon, active: bool) -> Response {
    // Sense drag as well as click so a drag that starts on a button does not
    // fall through to the title-bar drag region behind it.
    let (rect, response) = ui.allocate_exact_size(Vec2::new(32.0, 30.0), Sense::click_and_drag());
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
    if hovered {
        ui.ctx().request_repaint();
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn draw_icon(painter: &egui::Painter, icon: Icon, rect: Rect, colour: egui::Color32) {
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

fn bar_text_button(ui: &mut Ui, label: &str) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::button_font(), theme::TEXT);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(32.0, 30.0), Sense::click_and_drag());
    let hovered = response.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::LINE);
    }
    let colour = if hovered { theme::TEXT } else { theme::MUTED };
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, colour);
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
            let minus = step_button(ui, "−", minus_enabled).clicked();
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
            let plus = step_button(ui, "+", plus_enabled).clicked();
            (minus, plus)
        })
        .inner
    })
    .inner
}

fn step_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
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
fn typeface_choice(ui: &mut Ui, current: Typeface) -> Option<Typeface> {
    let mut chosen = None;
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
    }
    chosen
}

fn link_button(ui: &mut Ui, label: &str) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_uppercase(), theme::button_font(), theme::BEAK);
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
    let module = (size * 0.03).min(ui.available_width() / modules);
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

/// Square, flat button per style guide §5.6.
fn nb_button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let text = label.to_uppercase();
    let galley = ui
        .painter()
        .layout_no_wrap(text, theme::button_font(), theme::TEXT);
    let size = galley.size() + Vec2::new(28.0, 18.0);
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
    let stroke = theme::BEAK;
    ui.painter().rect_filled(rect, CornerRadius::ZERO, bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
    let text_pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(text_pos, galley, fg);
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

// -- chapter drawing ------------------------------------------------------

/// Narrowest width text or an image is laid out at, however deeply nested.
const MIN_TEXT_WIDTH: f32 = 40.0;
/// Narrowest marker column in a list.
const MARKER_WIDTH: f32 = 28.0;
/// Space between table columns, and between table rows.
const TABLE_GAP: Vec2 = Vec2::new(16.0, 8.0);
/// Text beyond this many characters does not widen a table column further.
const MAX_COLUMN_WEIGHT: usize = 60;

/// Character range of a link in a laid-out text, and its target.
type LinkRange = (Range<usize>, String);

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
fn keep_first_indent(job: &mut egui::text::LayoutJob, links: &mut [LinkRange]) {
    const WORD_JOINER: char = '\u{2060}';
    let Some(first) = job.sections.first() else {
        return;
    };
    if first.leading_space == 0.0 {
        return;
    }
    let format = egui::text::TextFormat {
        underline: Stroke::NONE,
        strikethrough: Stroke::NONE,
        ..first.format.clone()
    };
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
    for (range, _) in links {
        range.start += 1;
        range.end += 1;
    }
}

/// The link under `pos`, which is relative to the galley's origin. The whole
/// height of a line counts, so small footnote markers are easy to hit.
fn link_at<'a>(galley: &egui::Galley, links: &'a [LinkRange], pos: Pos2) -> Option<&'a str> {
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
                        .map(|(_, href)| href.as_str());
                }
            }
            return None;
        }
        row_start += row.char_count_including_newline().0;
    }
    None
}

fn link_action(href: &str) -> LinkAction {
    if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("mailto:") {
        LinkAction::External(href.to_owned())
    } else {
        LinkAction::Internal(href.to_owned())
    }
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
) -> Vec<LinkAction> {
    let mut view = DrawView {
        ui,
        app,
        base,
        chapter,
        tables: &mut 0,
        actions: Vec::new(),
        indent: 0.0,
    };
    view.blocks(blocks);
    view.actions
}

struct DrawView<'a> {
    ui: &'a mut Ui,
    app: &'a mut ReaderApp,
    base: &'a str,
    chapter: usize,
    /// Tables drawn so far in this chapter, to give each its own id.
    tables: &'a mut usize,
    actions: Vec<LinkAction>,
    indent: f32,
}

impl DrawView<'_> {
    fn blocks(&mut self, blocks: &[Block]) {
        for block in blocks {
            if block.is_empty() {
                continue;
            }
            self.block(block);
        }
    }

    fn block(&mut self, block: &Block) {
        match block {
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
                self.ui.add_space(16.0);
                self.paragraph(inlines, *align, 0.0, scale, true);
                self.ui.add_space(8.0);
            }
            Block::Paragraph {
                inlines,
                align,
                first_indent_em,
            } => {
                let first_indent = first_indent_em * self.app.state.font_size;
                self.paragraph(inlines, *align, first_indent, 1.0, false);
                self.ui.add_space(10.0);
            }
            Block::List {
                ordered,
                start,
                items,
            } => {
                self.ui.add_space(6.0);
                let font_size = self.app.state.font_size;
                let line_height = self.app.state.line_height;
                let typeface = self.app.state.typeface;
                let markers: Vec<_> = (0..if *ordered { items.len() } else { 0 })
                    .map(|i| {
                        let marker = egui::text::LayoutJob::single_section(
                            format!("{}.", start.saturating_add(i as u64)),
                            egui::text::TextFormat {
                                font_id: theme::reading_font(typeface, font_size),
                                color: theme::MUTED,
                                line_height: Some(font_size * line_height),
                                ..Default::default()
                            },
                        );
                        self.ui.ctx().fonts_mut(|f| f.layout_job(marker))
                    })
                    .collect();
                let marker_width = marker_column_width(markers.iter().map(|m| m.size().x));
                for (i, item) in items.iter().enumerate() {
                    let indent = self.indent;
                    let app = &mut *self.app;
                    let base = self.base;
                    let chapter = self.chapter;
                    let tables = &mut *self.tables;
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
                            ui.painter().galley(pos, marker.clone(), theme::MUTED);
                        } else {
                            let (rect, _) = ui
                                .allocate_exact_size(Vec2::new(MARKER_WIDTH, 20.0), Sense::hover());
                            ui.painter().rect_filled(
                                Rect::from_center_size(
                                    Pos2::new(rect.left() + 5.0, rect.top() + 10.0),
                                    Vec2::splat(4.0),
                                ),
                                CornerRadius::ZERO,
                                theme::MUTED,
                            );
                        }
                        ui.vertical(|ui| {
                            let mut view = DrawView {
                                ui,
                                app,
                                base,
                                chapter,
                                tables,
                                actions: Vec::new(),
                                indent: 0.0,
                            };
                            view.blocks(item);
                            item_actions = view.actions;
                        });
                    });
                    self.actions.append(&mut item_actions);
                }
                self.ui.add_space(6.0);
            }
            Block::Quote(inner) => {
                self.ui.add_space(8.0);
                let top = self.ui.cursor().min.y;
                let indent = self.indent;
                let app = &mut *self.app;
                let base = self.base;
                let chapter = self.chapter;
                let tables = &mut *self.tables;
                let mut inner_actions = Vec::new();
                let ui = &mut *self.ui;
                ui.horizontal_top(|ui| {
                    ui.add_space(indent + 20.0);
                    ui.vertical(|ui| {
                        let mut view = DrawView {
                            ui,
                            app,
                            base,
                            chapter,
                            tables,
                            actions: Vec::new(),
                            indent: 0.0,
                        };
                        view.blocks(inner);
                        inner_actions = view.actions;
                    });
                });
                let bottom = self.ui.cursor().min.y;
                let x = self.ui.min_rect().left() + indent + 10.0;
                self.ui
                    .painter()
                    .vline(x, top..=bottom, Stroke::new(1.0, theme::LINE));
                self.actions.append(&mut inner_actions);
                self.ui.add_space(8.0);
            }
            Block::Pre(text) => {
                self.ui.add_space(8.0);
                self.ui.add_space(self.indent);
                self.ui.label(
                    RichText::new(text)
                        .font(FontId::new(
                            self.app.state.font_size * 0.85,
                            FontFamily::Name(theme::FONT_MONO.into()),
                        ))
                        .color(theme::TEXT),
                );
                self.ui.add_space(8.0);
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
            Block::Table(rows) => {
                self.ui.add_space(8.0);
                self.table(rows);
                self.ui.add_space(8.0);
            }
        }
    }

    fn table(&mut self, rows: &[Vec<Vec<Block>>]) {
        let available = self.ui.available_width() - self.indent;
        let min = (self.app.state.font_size * 4.0).max(80.0);
        let widths = column_widths(&column_weights(rows), available, min);
        *self.tables = self.tables.wrapping_add(1);
        if table_width(&widths) <= available + 1.0 {
            self.table_rows(rows, &widths);
            return;
        }

        let app = &mut *self.app;
        let base = self.base;
        let chapter = self.chapter;
        let id = ("table", chapter, *self.tables);
        let tables = &mut *self.tables;
        let mut actions = Vec::new();
        ScrollArea::horizontal().id_salt(id).show(self.ui, |ui| {
            let mut view = DrawView {
                ui,
                app,
                base,
                chapter,
                tables,
                actions: Vec::new(),
                indent: 0.0,
            };
            view.table_rows(rows, &widths);
            // Room for the scroll bar, which floats over the content.
            view.ui.add_space(12.0);
            actions = view.actions;
        });
        self.actions.append(&mut actions);
    }

    fn table_rows(&mut self, rows: &[Vec<Vec<Block>>], widths: &[f32]) {
        let origin = self.ui.available_rect_before_wrap().min + Vec2::new(self.indent, 0.0);
        let mut top = origin.y;
        let mut bottom = origin.y;
        for row in rows {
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
                    tables: self.tables,
                    actions: Vec::new(),
                    indent: 0.0,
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
        let mut first_indent = if first_indent.is_finite() {
            first_indent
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

        let mut link_ranges: Vec<LinkRange> = Vec::new();
        let mut char_count = 0;
        for inline in inlines {
            match inline {
                Inline::Text { text, style, href } => {
                    let start = job.text.len();
                    let text = if start == 0 { text.trim_start() } else { text };
                    if text.is_empty() {
                        continue;
                    }
                    job.text.push_str(text);
                    let end = job.text.len();
                    let mut size = safe_font_size(font_size * style.scale);
                    if style.superscript || style.subscript {
                        size *= 0.7;
                    }
                    let family = if style.code {
                        FontFamily::Name(theme::FONT_MONO.into())
                    } else {
                        theme::reading_family(self.app.state.typeface, heading, style.bold)
                    };
                    let underline = if href.is_some() {
                        Stroke::new(1.0, theme::MUTED)
                    } else if style.underline {
                        Stroke::new(1.0, theme::TEXT)
                    } else {
                        Stroke::NONE
                    };
                    let format = egui::text::TextFormat {
                        font_id: FontId::new(size, family),
                        color: theme::TEXT,
                        italics: style.italic,
                        underline,
                        strikethrough: if style.strike {
                            Stroke::new(1.0, theme::TEXT)
                        } else {
                            Stroke::NONE
                        },
                        line_height: Some(size * line_height),
                        ..Default::default()
                    };
                    job.sections.push(egui::text::LayoutSection {
                        leading_space: if start == 0 { first_indent } else { 0.0 },
                        byte_range: egui::text::ByteIndex(start)..egui::text::ByteIndex(end),
                        format,
                    });
                    let char_start = char_count;
                    char_count += text.chars().count();
                    if let Some(href) = href {
                        link_ranges.push((char_start..char_count, href.clone()));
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
            keep_first_indent(&mut job, &mut link_ranges);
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
        }

        let link_under = |pos: Pos2| link_at(&galley, &link_ranges, pos - origin.to_vec2());
        if response.hover_pos().and_then(link_under).is_some() {
            self.ui
                .ctx()
                .set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked()
            && let Some(href) = response.interact_pointer_pos().and_then(link_under)
        {
            self.actions.push(link_action(href));
        }
    }

    fn image(&mut self, src: &str, alt: &str) {
        let key = if src.starts_with("recindex:") || src.starts_with("data:") {
            src.to_owned()
        } else {
            crate::book::resolve_href(self.base, src)
        };
        let ctx = self.ui.ctx().clone();
        let texture = self.app.texture_for(&ctx, &key);
        match texture {
            Some(texture) => {
                let width = self.text_width();
                let [sx, sy] = texture.size();
                let (sx, sy) = (sx as f32, sy as f32);
                let aspect = sy / sx.max(1.0);
                let draw_width = width.min(sx);
                let max = Vec2::new(draw_width, (draw_width * aspect).min(900.0));
                self.ui.add(Image::new(&texture).max_size(max));
            }
            None => {
                // An embedded image's source can be megabytes long.
                let label: String = if alt.is_empty() { src } else { alt }
                    .chars()
                    .take(120)
                    .collect();
                self.ui.label(
                    RichText::new(format!("[image: {label}]"))
                        .font(theme::reading_font(
                            self.app.state.typeface,
                            self.app.state.font_size * 0.9,
                        ))
                        .color(theme::MUTED)
                        .italics(),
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
                assets: HashMap::new(),
            },
            chapter: 0,
            show_toc: false,
            fraction: 0.4,
            restore: None,
            pending_offset: None,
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
    use crate::render::SpanStyle;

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
            textures: HashMap::from([("pic.png".to_owned(), Some(texture))]),
            blocks: HashMap::new(),
            icon: None,
            settings_open: false,
        }
    }

    struct Drawn {
        output: egui::FullOutput,
        actions: Vec<LinkAction>,
        bounds: Rect,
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
        let mut output = ctx.run_ui(input, |ui| {
            let area = ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let column = Rect::from_min_size(ui.max_rect().min, Vec2::new(WIDTH, 600.0));
                let builder = egui::UiBuilder::new()
                    .max_rect(column)
                    .layout(Layout::top_down(Align::Min));
                ui.scope_builder(builder, |ui| {
                    actions.extend(draw_blocks(ui, app, "", 0, blocks));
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
        let blocks = [Block::Table(vec![vec![cell(), cell()]])];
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
        let table = |cols: usize| Block::Table(vec![vec![cell("cell text"); cols]; 3]);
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
            table(2),
            table(2),
            table(40),
            table(40),
            Block::Table(vec![vec![]]),
            Block::Table(vec![vec![vec![table(2), table(40)], cell("beside")]]),
            Block::Quote(vec![table(3), table(3)]),
            Block::List {
                ordered: true,
                start: u64::MAX - 1,
                items: vec![cell("item"), vec![table(40)], vec![], cell("last")],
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
}

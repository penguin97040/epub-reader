//! Design tokens and egui styling, generated from `brand/tokens.json`.
//! Values are kept in sync with the tokens file by hand. The typefaces are
//! the exception: the app uses only the Geist family, from `assets/fonts/`.

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Visuals};

use crate::state::Typeface;

pub const BLACK: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);
pub const LINE: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x2c);
pub const MUTED: Color32 = Color32::from_rgb(0x8f, 0x8f, 0x8f);
pub const TEXT: Color32 = Color32::from_rgb(0xf2, 0xf2, 0xf2);
pub const BEAK: Color32 = Color32::from_rgb(0xdb, 0x77, 0x00);

/// Single reading column, from `size.contentMaxWidth`.
pub const CONTENT_MAX_WIDTH: f32 = 640.0;
/// Body text size, from `typography.body`.
pub const BODY_SIZE: f32 = 17.0;
/// Label size, from `typography.label`.
pub const LABEL_SIZE: f32 = 11.2;
/// Button size, from `typography.button`.
pub const BUTTON_SIZE: f32 = 12.8;

pub const GEIST_REGULAR: &[u8] = include_bytes!("../assets/fonts/Geist-Regular.ttf");
pub const GEIST_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/Geist-SemiBold.ttf");
pub const GEIST_MONO: &[u8] = include_bytes!("../assets/fonts/GeistMono-Regular.ttf");
pub const GEIST_SERIF: &[u8] = include_bytes!("../assets/fonts/GeistSerif-Regular.ttf");

pub const FONT_BODY: &str = "Geist";
pub const FONT_DISPLAY: &str = "Geist SemiBold";
pub const FONT_MONO: &str = "Geist Mono";
pub const FONT_SERIF: &str = "Geist Serif";

pub fn font_definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();

    // Keep any fonts egui bundles behind ours. The current build features
    // bundle none; eframe's `system_fonts` feature then finds an installed
    // font for characters that Geist lacks (other scripts, symbols).
    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    for (name, data) in [
        (FONT_BODY, FontData::from_static(GEIST_REGULAR)),
        (FONT_DISPLAY, FontData::from_static(GEIST_SEMIBOLD)),
        (
            FONT_MONO,
            FontData::from_owned(without_ligatures(GEIST_MONO)),
        ),
        (FONT_SERIF, FontData::from_static(GEIST_SERIF)),
    ] {
        fonts
            .font_data
            .insert(name.to_owned(), std::sync::Arc::new(data));

        // Geist Regular comes next, for Cyrillic that Geist Serif lacks.
        let mut names = vec![name.to_owned()];
        if name != FONT_BODY {
            names.push(FONT_BODY.to_owned());
        }
        names.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), names);
    }

    for (family, name) in [
        (FontFamily::Proportional, FONT_BODY),
        (FontFamily::Monospace, FONT_MONO),
    ] {
        let names = fonts.families[&FontFamily::Name(name.into())].clone();
        fonts.families.insert(family, names);
    }
    fonts
}

/// A copy of a font with its automatic ligatures switched off.
///
/// Geist Mono joins runs such as `--`, `!=` and `...` into one glyph that is
/// only one cell wide, so columns of code no longer line up. egui always shapes
/// text with the standard features and has no setting for them. Here the
/// features that join characters are relabelled in the font's substitution
/// table (`GSUB`) as discretionary ligatures, which are only used on request.
/// Everything else in the table, such as accent composition, still works.
///
/// The font is copied unchanged if its layout is not as expected.
fn without_ligatures(font: &[u8]) -> Vec<u8> {
    let mut font = font.to_vec();
    for start in automatic_ligature_tags(&font).unwrap_or_default() {
        font[start..start + 4].copy_from_slice(b"dlig");
    }
    font
}

/// Where the feature tags for automatic ligatures and contextual alternates
/// start. `None` if the font does not have the expected layout.
fn automatic_ligature_tags(font: &[u8]) -> Option<Vec<usize>> {
    let tag = |at: usize| font.get(at..)?.first_chunk::<4>();
    let long = |at: usize| Some(u32::from_be_bytes(*tag(at)?) as usize);
    let short = |at: usize| {
        let bytes = font.get(at..)?.first_chunk::<2>()?;
        Some(usize::from(u16::from_be_bytes(*bytes)))
    };

    // The table directory: 16 bytes each for tag, checksum, offset and length.
    let table = (0..short(4)?)
        .map(|i| 12 + i * 16)
        .find(|&record| tag(record) == Some(b"GSUB"))?;
    let gsub = long(table + 8)?;
    // The feature list: a count, then 6 bytes each for tag and offset.
    let features = gsub.checked_add(short(gsub.checked_add(6)?)?)?;
    let mut found = Vec::new();
    for i in 0..short(features)? {
        let start = features + 2 + i * 6;
        if matches!(tag(start)?, b"liga" | b"clig" | b"calt") {
            found.push(start);
        }
    }
    Some(found)
}

pub fn visuals() -> Visuals {
    let mut v = Visuals::dark();
    v.override_text_color = Some(TEXT);
    v.panel_fill = BLACK;
    v.window_fill = BLACK;
    v.extreme_bg_color = BLACK;
    v.faint_bg_color = BLACK;
    v.widgets.noninteractive.bg_fill = BLACK;
    v.widgets.inactive.bg_fill = BLACK;
    v.widgets.hovered.bg_fill = BLACK;
    v.widgets.active.bg_fill = BLACK;
    v.widgets.open.bg_fill = BLACK;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, LINE);
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, LINE);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, MUTED);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, TEXT);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0, TEXT);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, MUTED);
    v.selection.bg_fill = BEAK;
    v.selection.stroke = egui::Stroke::new(1.0, BEAK);
    v.hyperlink_color = TEXT;
    v.window_corner_radius = CornerRadius::ZERO;
    v.menu_corner_radius = CornerRadius::ZERO;
    v.popup_shadow = egui::Shadow::NONE;
    v.window_shadow = egui::Shadow::NONE;
    v
}

/// Upper-case, wide-tracked Geist Mono label, per `typography.label`.
pub fn label_font() -> FontId {
    FontId::new(LABEL_SIZE, FontFamily::Name(FONT_MONO.into()))
}

/// Button font, per `typography.button`.
pub fn button_font() -> FontId {
    FontId::new(BUTTON_SIZE, FontFamily::Name(FONT_MONO.into()))
}

/// Interface text font.
pub fn body_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FONT_BODY.into()))
}

/// Interface title font (Geist 600).
pub fn heading_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FONT_DISPLAY.into()))
}

/// Book text font in the reader's chosen typeface and size.
pub fn reading_font(typeface: Typeface, size: f32) -> FontId {
    FontId::new(size, reading_family(typeface, false, false))
}

/// Font family for a run of book text. Geist Serif has a single weight, so
/// its headings stay regular and its bold spans borrow the semi-bold sans.
pub fn reading_family(typeface: Typeface, heading: bool, bold: bool) -> FontFamily {
    let name = match typeface {
        Typeface::Sans if heading || bold => FONT_DISPLAY,
        Typeface::Sans => FONT_BODY,
        Typeface::Serif if bold && !heading => FONT_DISPLAY,
        Typeface::Serif => FONT_SERIF,
    };
    FontFamily::Name(name.into())
}

/// Code 39 patterns: nine alternating bars and spaces, starting with a bar,
/// each narrow (`n`) or wide (`w`). `*` is the start and stop character.
const CODE39: [(char, &str); 44] = [
    ('0', "nnnwwnwnn"),
    ('1', "wnnwnnnnw"),
    ('2', "nnwwnnnnw"),
    ('3', "wnwwnnnnn"),
    ('4', "nnnwwnnnw"),
    ('5', "wnnwwnnnn"),
    ('6', "nnwwwnnnn"),
    ('7', "nnnwnnwnw"),
    ('8', "wnnwnnwnn"),
    ('9', "nnwwnnwnn"),
    ('A', "wnnnnwnnw"),
    ('B', "nnwnnwnnw"),
    ('C', "wnwnnwnnn"),
    ('D', "nnnnwwnnw"),
    ('E', "wnnnwwnnn"),
    ('F', "nnwnwwnnn"),
    ('G', "nnnnnwwnw"),
    ('H', "wnnnnwwnn"),
    ('I', "nnwnnwwnn"),
    ('J', "nnnnwwwnn"),
    ('K', "wnnnnnnww"),
    ('L', "nnwnnnnww"),
    ('M', "wnwnnnnwn"),
    ('N', "nnnnwnnww"),
    ('O', "wnnnwnnwn"),
    ('P', "nnwnwnnwn"),
    ('Q', "nnnnnnwww"),
    ('R', "wnnnnnwwn"),
    ('S', "nnwnnnwwn"),
    ('T', "nnnnwnwwn"),
    ('U', "wwnnnnnnw"),
    ('V', "nwwnnnnnw"),
    ('W', "wwwnnnnnn"),
    ('X', "nwnnwnnnw"),
    ('Y', "wwnnwnnnn"),
    ('Z', "nwwnwnnnn"),
    ('-', "nwnnnnwnw"),
    ('.', "wwnnnnwnn"),
    (' ', "nwwnnnwnn"),
    ('$', "nwnwnwnnn"),
    ('/', "nwnwnnnwn"),
    ('+', "nwnnnwnwn"),
    ('%', "nnnwnwnwn"),
    ('*', "nwnnwnwnn"),
];

/// Encodes text as Code 39: for each character, the widths of its nine bars
/// and spaces in narrow modules. Unsupported characters are skipped.
pub fn code39(text: &str) -> Vec<(char, [f32; 9])> {
    text.chars()
        .filter_map(|c| {
            let (_, pattern) = CODE39.iter().find(|(known, _)| *known == c)?;
            let mut widths = [1.0; 9];
            for (width, element) in widths.iter_mut().zip(pattern.chars()) {
                if element == 'w' {
                    *width = 3.0;
                }
            }
            Some((c, widths))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> FontFamily {
        FontFamily::Name(name.into())
    }

    #[test]
    fn every_named_family_starts_with_its_own_face() {
        let fonts = font_definitions();
        let mono = without_ligatures(GEIST_MONO);
        for (family, face, data) in [
            (FontFamily::Proportional, FONT_BODY, GEIST_REGULAR),
            (FontFamily::Monospace, FONT_MONO, &mono),
            (named(FONT_BODY), FONT_BODY, GEIST_REGULAR),
            (named(FONT_DISPLAY), FONT_DISPLAY, GEIST_SEMIBOLD),
            (named(FONT_MONO), FONT_MONO, &mono),
            (named(FONT_SERIF), FONT_SERIF, GEIST_SERIF),
        ] {
            assert_eq!(fonts.families[&family][0], face);
            assert_eq!((*fonts.font_data[face].font).as_ref(), data);
            for name in &fonts.families[&family] {
                assert!(fonts.font_data.contains_key(name), "{name}");
            }
        }
    }

    /// The width of `text` in the mono font, as the app sets the fonts up.
    fn mono_width(ctx: &egui::Context, text: &str) -> f32 {
        ctx.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), button_font(), TEXT)
                .size()
                .x
        })
    }

    #[test]
    fn every_mono_character_keeps_its_own_cell() {
        let ctx = egui::Context::default();
        ctx.set_fonts(font_definitions());
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .textures_delta
            .clear();

        // From many characters, because a galley's size is rounded.
        let cell = mono_width(&ctx, &"0".repeat(100)) / 100.0;
        let hyphens = "-".repeat(59);
        for text in [
            "-",
            &hyphens,
            "!=",
            "->",
            "=>",
            "==",
            "===",
            "<=",
            "...",
            "//",
            "www",
            "<!--",
            "|||>",
            "??",
            "%%",
            "a != b -> c",
        ] {
            let expected = cell * text.chars().count() as f32;
            let width = mono_width(&ctx, text);
            assert!(
                (width - expected).abs() < 0.1,
                "{text}: {width}, not {expected}"
            );
        }
    }

    #[test]
    fn switching_ligatures_off_changes_only_their_tags() {
        let changed = without_ligatures(GEIST_MONO);
        assert_eq!(changed.len(), GEIST_MONO.len());
        let tags = automatic_ligature_tags(GEIST_MONO).unwrap();
        assert!(!tags.is_empty());
        for (i, (new, old)) in changed.iter().zip(GEIST_MONO).enumerate() {
            let in_tag = tags.iter().any(|&start| (start..start + 4).contains(&i));
            assert!(in_tag || new == old, "byte {i}");
        }
        assert_eq!(automatic_ligature_tags(&changed), Some(Vec::new()));
    }

    #[test]
    fn a_font_with_an_unexpected_layout_is_left_alone() {
        // Cut short at various places, and with no substitution table at all.
        for end in [0, 3, 5, 12, 100, 300] {
            assert_eq!(without_ligatures(&GEIST_MONO[..end]), &GEIST_MONO[..end]);
        }
        let mut wild = GEIST_MONO.to_vec();
        let table = wild.windows(4).position(|tag| tag == b"GSUB").unwrap();
        wild[table + 8..table + 12].fill(0xff);
        assert_eq!(without_ligatures(&wild), wild);
    }

    #[test]
    fn helpers_only_name_defined_families() {
        let fonts = font_definitions();
        let mut families = vec![
            label_font().family,
            button_font().family,
            body_font(17.0).family,
            heading_font(17.0).family,
        ];
        for typeface in [Typeface::Sans, Typeface::Serif] {
            families.push(reading_font(typeface, 17.0).family);
            for (heading, bold) in [(false, false), (false, true), (true, false), (true, true)] {
                families.push(reading_family(typeface, heading, bold));
            }
        }
        for family in families {
            assert!(fonts.families.contains_key(&family), "{family}");
        }
    }

    #[test]
    fn families_fall_back_to_geist_then_the_bundled_fonts() {
        let bundled = FontDefinitions::default().families[&FontFamily::Proportional].clone();
        let fonts = font_definitions();
        for face in [FONT_SERIF, FONT_DISPLAY, FONT_MONO] {
            let mut expected = vec![face.to_owned(), FONT_BODY.to_owned()];
            expected.extend(bundled.iter().cloned());
            assert_eq!(fonts.families[&named(face)], expected);
        }
    }

    #[test]
    fn only_geist_is_added_to_the_bundled_fonts() {
        let bundled = FontDefinitions::default().font_data;
        let mut added: Vec<String> = font_definitions()
            .font_data
            .into_keys()
            .filter(|name| !bundled.contains_key(name))
            .collect();
        added.sort();
        assert_eq!(added, [FONT_BODY, FONT_MONO, FONT_DISPLAY, FONT_SERIF]);
    }

    #[test]
    fn reading_family_follows_the_typeface() {
        let family = |typeface, heading, bold| reading_family(typeface, heading, bold);
        assert_eq!(family(Typeface::Sans, false, false), named(FONT_BODY));
        assert_eq!(family(Typeface::Sans, false, true), named(FONT_DISPLAY));
        assert_eq!(family(Typeface::Sans, true, false), named(FONT_DISPLAY));
        assert_eq!(family(Typeface::Serif, false, false), named(FONT_SERIF));
        assert_eq!(family(Typeface::Serif, false, true), named(FONT_DISPLAY));
        assert_eq!(family(Typeface::Serif, true, false), named(FONT_SERIF));
        assert_eq!(family(Typeface::Serif, true, true), named(FONT_SERIF));
    }

    #[test]
    fn code39_covers_the_standard_characters() {
        let all = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ-. $/+%*";
        let encoded: String = code39(all).into_iter().map(|(c, _)| c).collect();
        assert_eq!(encoded, all);
        let mut patterns: Vec<&str> = CODE39.iter().map(|(_, pattern)| *pattern).collect();
        patterns.sort_unstable();
        patterns.dedup();
        assert_eq!(patterns.len(), all.len());
    }

    #[test]
    fn code39_patterns_have_nine_elements_three_wide() {
        for (c, pattern) in CODE39 {
            assert_eq!(pattern.len(), 9, "{c}");
            assert!(pattern.chars().all(|e| e == 'n' || e == 'w'), "{c}");
            assert_eq!(pattern.matches('w').count(), 3, "{c}");
        }
    }

    #[test]
    fn code39_encodes_known_patterns() {
        assert_eq!(
            code39("*A0"),
            [
                ('*', [1.0, 3.0, 1.0, 1.0, 3.0, 1.0, 3.0, 1.0, 1.0]),
                ('A', [3.0, 1.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 3.0]),
                ('0', [1.0, 1.0, 1.0, 3.0, 3.0, 1.0, 3.0, 1.0, 1.0]),
            ]
        );
    }

    #[test]
    fn code39_skips_unsupported_characters() {
        assert_eq!(code39("Aé!a书0"), code39("A0"));
        assert!(code39("").is_empty());
    }
}

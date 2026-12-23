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
        (FONT_BODY, GEIST_REGULAR),
        (FONT_DISPLAY, GEIST_SEMIBOLD),
        (FONT_MONO, GEIST_MONO),
        (FONT_SERIF, GEIST_SERIF),
    ] {
        fonts.font_data.insert(
            name.to_owned(),
            std::sync::Arc::new(FontData::from_static(data)),
        );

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
        for (family, face, data) in [
            (FontFamily::Proportional, FONT_BODY, GEIST_REGULAR),
            (FontFamily::Monospace, FONT_MONO, GEIST_MONO),
            (named(FONT_BODY), FONT_BODY, GEIST_REGULAR),
            (named(FONT_DISPLAY), FONT_DISPLAY, GEIST_SEMIBOLD),
            (named(FONT_MONO), FONT_MONO, GEIST_MONO),
            (named(FONT_SERIF), FONT_SERIF, GEIST_SERIF),
        ] {
            assert_eq!(fonts.families[&family][0], face);
            assert_eq!((*fonts.font_data[face].font).as_ref(), data);
            for name in &fonts.families[&family] {
                assert!(fonts.font_data.contains_key(name), "{name}");
            }
        }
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

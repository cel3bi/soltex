//! Windows' own fonts, read from the Fonts folder at start. Nothing is shipped with the app.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily, FontId, FontTweak, TextStyle};

pub const TITLE: f32 = 26.0;
pub const SECTION: f32 = 15.0;
pub const BODY: f32 = 13.5;
pub const SMALL: f32 = 12.0;

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}
pub fn light(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("light".into()))
}
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}
pub fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

pub(crate) fn text_styles() -> BTreeMap<TextStyle, FontId> {
    [
        (TextStyle::Heading, light(TITLE)),
        (TextStyle::Body, regular(BODY)),
        (TextStyle::Button, regular(BODY)),
        (TextStyle::Small, regular(SMALL)),
        (TextStyle::Monospace, mono(12.5)),
    ]
    .into()
}

/// Installs the fonts. A missing file falls back to the ones built into egui, so text always shows.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions());
}

fn definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let folder = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("Fonts");
    let fallback: Vec<String> = fonts.families[&FontFamily::Proportional].clone();
    let mut load = |name: &str, files: &[&str], tweak: FontTweak| {
        let found = files.iter().find_map(|file| std::fs::read(folder.join(file)).ok());
        if let Some(bytes) = found {
            fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_owned(bytes).tweak(tweak)));
            true
        } else {
            false
        }
    };
    let text = FontTweak::default();
    // Hinting bends the thin strokes of icon glyphs.
    let glyphs = FontTweak { hinting: Some(false), ..FontTweak::default() };
    let have = [
        ("segoe", load("segoe", &["segoeui.ttf"], text.clone())),
        ("segoe-semibold", load("segoe-semibold", &["seguisb.ttf", "segoeuib.ttf"], text.clone())),
        ("segoe-light", load("segoe-light", &["segoeuil.ttf"], text.clone())),
        ("consolas", load("consolas", &["consola.ttf"], text)),
        ("fluent-icons", load("fluent-icons", &["SegoeIcons.ttf", "segmdl2.ttf"], glyphs.clone())),
        ("symbols", load("symbols", &["seguisym.ttf"], glyphs)),
    ];
    let mut family = |target: FontFamily, wanted: &[&str], rest: &[String]| {
        let mut names: Vec<String> =
            wanted.iter().filter(|name| have.iter().any(|(n, ok)| n == *name && *ok)).map(|name| (*name).to_owned()).collect();
        names.extend(rest.iter().cloned());
        fonts.families.insert(target, names);
    };
    family(FontFamily::Proportional, &["segoe", "symbols"], &fallback);
    family(FontFamily::Name("semibold".into()), &["segoe-semibold", "segoe", "symbols"], &fallback);
    family(FontFamily::Name("light".into()), &["segoe-light", "segoe", "symbols"], &fallback);
    family(FontFamily::Name("icons".into()), &["fluent-icons", "segoe"], &fallback);
    let mono_rest: Vec<String> = ["segoe".to_owned()].into_iter().chain(fallback.iter().cloned()).collect();
    family(FontFamily::Monospace, &["consolas"], &mono_rest);
    fonts
}

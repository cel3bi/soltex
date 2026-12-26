//! Search across every page: Ctrl+K, type what you want in your own words, Enter.

use egui::{Align2, Id, Key, Modifiers, Rect, Sense, pos2, vec2};
use soltex_ui::{Palette, clipped_text, fonts, icon, text_field};

use crate::settings::Destination;

/// Something search can open. `words` are other ways people put it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    pub place: String,
    pub page: Destination,
    pub anchor: Option<String>,
    pub words: String,
}

impl Entry {
    pub fn new(page: Destination, title: &str, place: &str, words: &str) -> Self {
        Self { title: title.to_owned(), place: place.to_owned(), page, anchor: Some(title.to_owned()), words: words.to_owned() }
    }
    /// Reveals another row than the one called like the entry.
    pub fn at(mut self, anchor: &str) -> Self {
        self.anchor = Some(anchor.to_owned());
        self
    }
    /// Opens the page itself.
    pub fn page(page: Destination, title: &str, words: &str) -> Self {
        Self { title: title.to_owned(), place: String::new(), page, anchor: None, words: words.to_owned() }
    }
}

fn plain(text: &str) -> String {
    text.to_lowercase().replace(['-', '\u{2011}', '\'', '\u{2019}', ','], "").replace("colour", "color").replace("behaviour", "behavior")
}

/// How well `word` is found in `text`: a whole word, the start of a word, or somewhere inside.
fn find(text: &str, word: &str) -> u32 {
    let mut best = 0;
    let parts: Vec<&str> = text.split_whitespace().collect();
    // "sign-in" finds "sign in".
    if parts.windows(2).any(|pair| word.strip_prefix(pair[0]) == Some(pair[1])) {
        best = 4;
    }
    for part in parts {
        let score = if part == word {
            4
        } else if part.starts_with(word) {
            3
        } else if word.len() >= 3 && part.contains(word) {
            1
        } else {
            0
        };
        best = best.max(score);
    }
    best
}

/// Entries that match every typed word, best first. When there are none, those that match at least half of them.
pub fn matches<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    const SMALL_WORDS: [&str; 19] =
        ["the", "a", "an", "my", "to", "of", "in", "on", "for", "and", "how", "do", "i", "at", "with", "when", "is", "it", "from"];
    let query = plain(query);
    let all: Vec<&str> = query.split_whitespace().collect();
    let mut words: Vec<&str> = all.iter().copied().filter(|word| !SMALL_WORDS.contains(word)).collect();
    if words.is_empty() {
        words = all;
    }
    if words.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(usize, u32, &Entry)> = entries
        .iter()
        .filter_map(|entry| {
            let (title, also, place) = (plain(&entry.title), plain(&entry.words), plain(&entry.place));
            let (mut score, mut missing) = (0, 0);
            for word in &words {
                let best = (find(&title, word) * 6).max(find(&also, word) * 4).max(find(&place, word) * 2);
                missing += usize::from(best == 0);
                score += best;
            }
            if missing * 2 > words.len() || missing == words.len() {
                return None;
            }
            if title.starts_with(&query) {
                score += 20;
            }
            if entry.anchor.is_none() {
                score += 5;
            }
            Some((missing, (score * 100 / words.len() as u32).saturating_sub((title.len() as u32).min(60)), entry))
        })
        .collect();
    let fewest = found.iter().map(|(missing, ..)| *missing).min().unwrap_or_default();
    found.retain(|(missing, ..)| *missing == fewest);
    found.sort_by(|(_, a, x), (_, b, y)| b.cmp(a).then_with(|| x.title.cmp(&y.title)));
    found.into_iter().map(|(.., entry)| entry).collect()
}

/// The search box over the window.
#[derive(Default)]
pub struct Search {
    open: bool,
    just_opened: bool,
    text: String,
    picked: usize,
}

impl Search {
    pub fn open(&mut self) {
        *self = Self { open: true, just_opened: true, ..Self::default() };
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Draws the box and returns what was chosen.
    pub fn show(&mut self, ctx: &egui::Context, entries: &[Entry], glyph: impl Fn(Destination) -> &'static str) -> Option<Entry> {
        const SHOWN: usize = 9;
        const ROW: f32 = 46.0;
        if !self.open {
            return None;
        }
        let results: Vec<Entry> = matches(entries, &self.text).into_iter().take(SHOWN).cloned().collect();
        let (down, up, enter) = ctx.input_mut(|input| {
            (
                input.consume_key(Modifiers::NONE, Key::ArrowDown),
                input.consume_key(Modifiers::NONE, Key::ArrowUp),
                input.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        if !results.is_empty() {
            self.picked = self.picked.min(results.len() - 1);
            self.picked = (self.picked + results.len() + usize::from(down) - usize::from(up)) % results.len();
        }
        let mut chosen = if enter { results.get(self.picked).cloned() } else { None };

        let p = Palette::from_ctx(ctx);
        let screen = ctx.content_rect();
        let width = 560.0_f32.min(screen.width() - 32.0);
        let area =
            egui::Modal::default_area(Id::unique("search")).anchor(Align2::CENTER_TOP, vec2(0.0, (screen.height() * 0.12).min(110.0)));
        let modal = egui::Modal::new(Id::unique("search"))
            .area(area)
            .frame(egui::Frame::new().fill(p.raised).stroke((1.0, p.edge)).corner_radius(8).inner_margin(10))
            .backdrop_color(egui::Color32::from_black_alpha(110))
            .show(ctx, |ui| {
                ui.set_width(width - 20.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                let field = text_field(ui, "Search settings and tools", &mut self.text, "Search settings and tools", width - 20.0);
                if std::mem::take(&mut self.just_opened) {
                    field.request_focus();
                }
                if field.changed() {
                    self.picked = 0;
                }
                if self.text.trim().is_empty() {
                    ui.add_space(12.0);
                    soltex_ui::hint(ui, "Try \"dark mode\", \"taskbar left\", \"mic noise\" or \"lock\".");
                    ui.add_space(4.0);
                    return;
                }
                ui.add_space(8.0);
                if results.is_empty() {
                    ui.add_space(4.0);
                    soltex_ui::hint(ui, "Nothing found. Try another word.");
                    ui.add_space(4.0);
                }
                for (index, entry) in results.iter().enumerate() {
                    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                    let picked = index == self.picked;
                    response.widget_info(|| {
                        let text = if entry.place.is_empty() { entry.title.clone() } else { format!("{}, {}", entry.title, entry.place) };
                        egui::WidgetInfo::selected(egui::accesskit::Role::ListBoxOption, true, picked, text)
                    });
                    if picked || response.hovered() {
                        ui.painter().rect_filled(rect, soltex_ui::theme::RADIUS, if picked { p.selected } else { p.hover });
                    }
                    let ink = if picked { p.accent } else { p.muted };
                    ui.painter().text(
                        pos2(rect.left() + 22.0, rect.center().y),
                        Align2::CENTER_CENTER,
                        glyph(entry.page),
                        fonts::icons(15.0),
                        ink,
                    );
                    let line = |top: f32, bottom: f32| {
                        Rect::from_min_max(pos2(rect.left() + 44.0, rect.top() + top), pos2(rect.right() - 12.0, rect.top() + bottom))
                    };
                    if entry.place.is_empty() {
                        clipped_text(ui, line(0.0, ROW), &entry.title, fonts::regular(fonts::BODY), p.bright);
                    } else {
                        clipped_text(ui, line(4.0, 25.0), &entry.title, fonts::regular(fonts::BODY), p.bright);
                        clipped_text(ui, line(23.0, 42.0), &entry.place, fonts::regular(fonts::SMALL), p.muted);
                    }
                    if picked {
                        ui.painter().text(
                            pos2(rect.right() - 16.0, rect.center().y),
                            Align2::CENTER_CENTER,
                            icon::CHEVRON_RIGHT,
                            fonts::icons(10.0),
                            p.muted,
                        );
                    }
                    if response.clicked() {
                        chosen = Some(entry.clone());
                    }
                }
            });
        if chosen.is_some() || modal.should_close() {
            self.open = false;
        }
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<Entry> {
        vec![
            Entry::page(Destination::Audio, "Audio", "sound volume"),
            Entry::new(Destination::Settings, "Start when I sign in to Windows", "Settings", "startup login autostart"),
            Entry::new(Destination::Settings, "Start audio after sign-in", "Settings", "resume microphone"),
            Entry::new(Destination::Taskbar, "Alignment", "Taskbar", "left center icons"),
            Entry::new(Destination::Appearance, "Accent color", "Appearance", ""),
        ]
    }

    #[test]
    fn finds_things_the_way_people_say_them() {
        let entries = entries();
        for (query, expected) in [
            ("audio", "Audio"),
            ("start at sign in", "Start when I sign in to Windows"),
            ("Start with login", "Start when I sign in to Windows"),
            ("taskbar left", "Alignment"),
            ("move taskbar to the left", "Alignment"),
            ("accent colour", "Accent color"),
            ("auto", "Start when I sign in to Windows"),
            ("sign-in to windows", "Start when I sign in to Windows"),
            ("something else entirely", ""),
        ] {
            let found = matches(&entries, query);
            assert_eq!(found.first().map_or("", |entry| entry.title.as_str()), expected, "{query}");
        }
        assert_eq!(matches(&entries, "sign-in").len(), 2);
        assert!(matches(&entries, "  ").is_empty());
        assert!(!matches(&entries, "the").iter().any(|entry| entry.title == "Audio"));
    }
}

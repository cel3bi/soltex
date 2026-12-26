//! What is inside the window: navigation, the message bar, the open page and search.

use std::sync::Arc;

use egui::{Align2, Color32, CursorIcon, Frame, Key, KeyboardShortcut, Margin, Modifiers, Panel, Sense, Ui, pos2, vec2};
use soltex_ui::{Button, Palette, fonts, icon, nav_item, notice};

use crate::app::App;
use crate::pages::{self, Page};
use crate::search::{Entry, Search};
use crate::settings::{Destination, HIDDEN_PAGES, HIDE_VIGIL, START_PAGE};

pub struct NavItem {
    pub page: Destination,
    pub label: &'static str,
    pub glyph: &'static str,
    /// What the page is for, in Settings where pages are shown and hidden.
    pub about: &'static str,
}

const fn item(page: Destination, label: &'static str, glyph: &'static str, about: &'static str) -> NavItem {
    NavItem { page, label, glyph, about }
}

/// The navigation, in groups with a little room between them.
pub static NAV: [&[NavItem]; 3] = [
    &[item(Destination::MyPc, "Home", icon::HOME, "Your PC at a glance")],
    &[
        item(Destination::Taskbar, "Taskbar", icon::TASKBAR, "Taskbar look, buttons and behavior"),
        item(Destination::Start, "Start", icon::START, "Start layout, recommendations and search"),
        item(Destination::Explorer, "File Explorer", icon::FOLDER, "Extensions, menus and navigation pane"),
        item(Destination::Appearance, "Appearance", icon::APPEARANCE, "Dark mode, transparency and accent color"),
        item(Destination::Multitasking, "Multitasking", icon::WINDOWS, "Snap, Alt+Tab and mouse"),
        item(Destination::Desktop, "Desktop", icon::DESKTOP, "Groups, widgets and wallpaper"),
        item(Destination::Customize, "Privacy", icon::PRIVACY, "Ads, tips and tracking"),
    ],
    &[
        item(Destination::Audio, "Audio", icon::AUDIO, "Outputs, microphone and app volume"),
        item(Destination::Cooling, "Cooling", icon::COOLING, "Fans, pump and temperatures"),
        item(Destination::Vigil, "Vigil", icon::LOCK, "Locks the PC when you walk away"),
        item(Destination::Tools, "Tools", icon::TOOLS, "Window zones, keys, text and files"),
    ],
];

pub static FOOTER: [NavItem; 2] = [
    item(Destination::History, "History", icon::HISTORY, "Windows settings this app changed, with undo"),
    item(Destination::Settings, "Settings", icon::SETTINGS, "How this app looks and starts"),
];

/// Pages that can be the start page or be hidden.
pub fn main_pages() -> impl Iterator<Item = &'static NavItem> {
    NAV.iter().flat_map(|group| group.iter())
}

fn find(page: Destination) -> &'static NavItem {
    main_pages().chain(&FOOTER).find(|item| item.page == page).unwrap_or(&NAV[0][0])
}

pub fn is_hidden(app: &App, page: Destination) -> bool {
    if page == Destination::Vigil { app.settings.get(&HIDE_VIGIL) } else { app.settings.get(&HIDDEN_PAGES).contains(&page) }
}

/// Below this window width the navigation shows icons only.
const COMPACT_BELOW: f32 = 840.0;

pub struct Shell {
    app: Arc<App>,
    pages: Vec<Box<dyn Page>>,
    open: Destination,
    /// The page that was drawn last, until it was told that it no longer is.
    shown: Option<Destination>,
    search: Search,
    entries: Vec<Entry>,
}

impl Shell {
    pub fn new(app: Arc<App>, start: Option<Destination>) -> Self {
        let pages = pages::all(&app);
        let mut entries: Vec<Entry> = main_pages().chain(&FOOTER).map(|item| Entry::page(item.page, item.label, item.about)).collect();
        for page in &pages {
            entries.extend(page.entries());
        }
        let open = start.unwrap_or_else(|| app.settings.get(&START_PAGE));
        Self { app, pages, open, shown: None, search: Search::default(), entries }
    }

    #[cfg(test)]
    pub fn open_page(&self) -> Destination {
        self.open
    }

    pub fn go(&mut self, ctx: &egui::Context, page: Destination, anchor: Option<&str>) {
        self.open = page;
        if let Some(anchor) = anchor {
            soltex_ui::reveal(ctx, anchor);
        }
        ctx.request_repaint();
    }

    /// Tells the page on screen that it isn't any more.
    pub fn leave(&mut self) {
        if let Some(shown) = self.shown.take()
            && let Some(page) = self.pages.iter_mut().find(|page| page.handles(shown))
        {
            page.hidden(&self.app);
        }
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        let ctx = ui.ctx().clone();
        let find = |key| KeyboardShortcut::new(Modifiers::COMMAND, key);
        if ctx.input_mut(|input| input.consume_shortcut(&find(Key::K)) || input.consume_shortcut(&find(Key::F))) {
            self.search.open();
        }

        let compact = ui.available_width() < COMPACT_BELOW;
        Panel::left("navigation")
            .exact_size(if compact { 60.0 } else { 216.0 })
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(p.rail).inner_margin(Margin { left: 10, right: 10, top: 8, bottom: 12 }))
            .show(ui, |ui| self.navigation(ui, compact));

        egui::CentralPanel::no_frame().frame(Frame::new().fill(p.canvas)).show(ui, |ui| {
            self.banner(ui);
            let app = Arc::clone(&self.app);
            if self.shown != Some(self.open) {
                self.leave();
                self.shown = Some(self.open);
            }
            if let Some(page) = self.pages.iter_mut().find(|page| page.handles(self.open)) {
                ui.push_id(self.open, |ui| page.ui(ui, &app, self.open));
            }
        });

        if self.app.asks_to_quit() {
            let text = "Soltex's channels and your microphone stop when it quits. Closing the window keeps them running.\n\n\
                        You can turn this question off in Settings.";
            if let Some(quit) = soltex_ui::confirm(&ctx, "Quit while audio is running?", text, "Quit", true) {
                self.app.answer_quit(quit);
            }
        }
        if let Some(entry) = self.search.show(&ctx, &self.entries, |page| self::find(page).glyph) {
            self.go(&ctx, entry.page, entry.anchor.as_deref());
        }
    }

    fn navigation(&mut self, ui: &mut Ui, compact: bool) {
        ui.spacing_mut().item_spacing.y = 2.0;
        if search_button(ui, compact) {
            self.search.open();
        }
        ui.add_space(10.0);
        let footer = FOOTER.len() as f32 * 38.0 + 14.0;
        let room = (ui.available_height() - footer).max(60.0);
        let mut chosen = None;
        egui::ScrollArea::vertical().max_height(room).min_scrolled_height(60.0).auto_shrink([false, false]).show(ui, |ui| {
            for (index, group) in NAV.iter().enumerate() {
                if index > 0 {
                    ui.add_space(10.0);
                }
                for item in *group {
                    // A hidden page is listed while it is open, so it is always clear where you are.
                    if (item.page == self.open || !is_hidden(&self.app, item.page))
                        && nav_item(ui, item.glyph, item.label, item.page == self.open, compact).clicked()
                    {
                        chosen = Some(item.page);
                    }
                }
            }
        });
        ui.add_space(6.0);
        soltex_ui::hairline(ui);
        ui.add_space(4.0);
        for item in &FOOTER {
            if nav_item(ui, item.glyph, item.label, item.page == self.open, compact).clicked() {
                chosen = Some(item.page);
            }
        }
        if let Some(page) = chosen {
            self.open = page;
        }
    }

    fn banner(&self, ui: &mut Ui) {
        let Some(banner) = self.app.banner() else { return };
        let side = if ui.available_width() < 640.0 { 20 } else { 36 };
        Frame::new().inner_margin(Margin { left: side, right: side, top: 14, bottom: 0 }).show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(soltex_ui::PAGE_WIDTH));
            notice(ui, banner.tone, &banner.text, |ui| {
                if soltex_ui::icon_button(ui, icon::CLOSE, "Close message").clicked() {
                    self.app.close_banner();
                    if let Some(dismissed) = &banner.dismissed {
                        dismissed(&self.app);
                    }
                }
                if let Some((label, run)) = &banner.action
                    && Button::new(label).show(ui).clicked()
                {
                    self.app.close_banner();
                    run(&self.app);
                }
            });
        });
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.leave();
    }
}

fn search_button(ui: &mut Ui, compact: bool) -> bool {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, "Search"));
    let hot = ui.ctx().animate_bool(response.id, response.hovered());
    let edge = if response.has_focus() { p.bright } else { soltex_ui::theme::mix(p.line, p.edge, hot) };
    let fill: Color32 = soltex_ui::theme::mix(p.canvas, p.control, hot);
    ui.painter().rect(rect, soltex_ui::theme::RADIUS, fill, (1.0, edge), egui::StrokeKind::Inside);
    let x = if compact { rect.center().x } else { rect.left() + 20.0 };
    ui.painter().text(pos2(x, rect.center().y), Align2::CENTER_CENTER, icon::SEARCH, fonts::icons(14.0), p.muted);
    if !compact {
        ui.painter().text(pos2(rect.left() + 40.0, rect.center().y), Align2::LEFT_CENTER, "Search", fonts::regular(fonts::BODY), p.muted);
        ui.painter().text(pos2(rect.right() - 12.0, rect.center().y), Align2::RIGHT_CENTER, "Ctrl K", fonts::regular(11.0), p.muted);
    }
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let response = if compact { response.on_hover_text("Search (Ctrl+K)") } else { response };
    response.clicked()
}

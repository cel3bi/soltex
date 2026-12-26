//! Colours and spacing. Flat surfaces, hairlines instead of boxes, one accent.

use egui::{Color32, Context, CornerRadius, Margin, Shadow, Stroke, Ui, Vec2};

/// Corner radius of every control.
pub const RADIUS: CornerRadius = CornerRadius::same(4);
/// Height of buttons, fields, lists and segmented choices.
pub const CONTROL_HEIGHT: f32 = 32.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Dark,
    Light,
    HighContrast,
}

/// The colour of switches, selection and primary buttons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Accent {
    #[default]
    Coral,
    Teal,
    Blue,
    Violet,
    Pink,
    Amber,
    Green,
    Silver,
    Custom(Color32),
}

impl Accent {
    pub const PRESETS: [Self; 8] = [Self::Coral, Self::Teal, Self::Blue, Self::Violet, Self::Pink, Self::Amber, Self::Green, Self::Silver];

    pub fn name(self) -> &'static str {
        match self {
            Self::Coral => "Coral",
            Self::Teal => "Teal",
            Self::Blue => "Blue",
            Self::Violet => "Violet",
            Self::Pink => "Pink",
            Self::Amber => "Amber",
            Self::Green => "Green",
            Self::Silver => "Silver",
            Self::Custom(_) => "Custom",
        }
    }

    /// The accent as it is drawn on dark surfaces.
    pub fn on_dark(self) -> Color32 {
        match self {
            Self::Coral => Color32::from_rgb(0xF7, 0x6F, 0x53),
            Self::Teal => Color32::from_rgb(0x4E, 0xC9, 0xB0),
            Self::Blue => Color32::from_rgb(0x7F, 0xB4, 0xEA),
            Self::Violet => Color32::from_rgb(0xB9, 0x9C, 0xE8),
            Self::Pink => Color32::from_rgb(0xE8, 0x98, 0xBF),
            Self::Amber => Color32::from_rgb(0xE0, 0xB4, 0x5C),
            Self::Green => Color32::from_rgb(0x98, 0xC3, 0x79),
            Self::Silver => Color32::from_rgb(0xC8, 0xCC, 0xD0),
            Self::Custom(color) => lift(color, Color32::from_rgb(0x1F, 0x1F, 0x1F)),
        }
    }

    /// The accent darkened until it reads on the light rail.
    pub fn on_light(self) -> Color32 {
        let base = match self {
            Self::Custom(color) => color,
            other => other.on_dark(),
        };
        sink(base, Color32::from_rgb(0xF0, 0xF0, 0xF0))
    }
}

/// Everything a control needs to draw itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub mode: Mode,
    /// Navigation and title bar.
    pub rail: Color32,
    /// The page.
    pub canvas: Color32,
    /// Buttons, fields and lists.
    pub control: Color32,
    pub control_hover: Color32,
    pub control_press: Color32,
    /// Popups and dialogs.
    pub raised: Color32,
    /// Selected and hovered rows in the navigation and in lists.
    pub hover: Color32,
    pub selected: Color32,
    /// Opened groups and panels.
    pub inset: Color32,
    /// Hairlines between rows.
    pub line: Color32,
    /// Edges of controls.
    pub edge: Color32,
    /// Empty part of sliders and meters.
    pub track: Color32,
    pub bright: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    /// Text and glyphs on top of the accent.
    pub on_accent: Color32,
    pub good: Color32,
    pub warn: Color32,
    pub bad: Color32,
}

const fn rgb(value: u32) -> Color32 {
    Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

impl Palette {
    pub fn new(mode: Mode, accent: Accent) -> Self {
        match mode {
            Mode::Dark => {
                let accent = accent.on_dark();
                Self {
                    mode,
                    rail: rgb(0x181818),
                    canvas: rgb(0x1F1F1F),
                    control: rgb(0x2D2D2D),
                    control_hover: rgb(0x363636),
                    control_press: rgb(0x282828),
                    raised: rgb(0x262626),
                    hover: rgb(0x252525),
                    selected: rgb(0x303030),
                    inset: rgb(0x252525),
                    line: rgb(0x2C2C2C),
                    edge: rgb(0x414141),
                    track: rgb(0x3A3A3A),
                    bright: rgb(0xFFFFFF),
                    text: rgb(0xD4D4D4),
                    muted: rgb(0x9D9D9D),
                    accent,
                    accent_hover: mix(accent, Color32::WHITE, 0.14),
                    on_accent: readable_on(accent),
                    good: rgb(0x7FC98F),
                    warn: rgb(0xE0B45C),
                    bad: rgb(0xF2797A),
                }
            }
            Mode::Light => {
                let accent = accent.on_light();
                Self {
                    mode,
                    rail: rgb(0xF0F0F0),
                    canvas: rgb(0xFAFAFA),
                    control: rgb(0xFFFFFF),
                    control_hover: rgb(0xF2F2F2),
                    control_press: rgb(0xE8E8E8),
                    raised: rgb(0xFFFFFF),
                    hover: rgb(0xE8E8E8),
                    selected: rgb(0xDFDFDF),
                    inset: rgb(0xF2F2F2),
                    line: rgb(0xE4E4E4),
                    edge: rgb(0xBDBDBD),
                    track: rgb(0xCFCFCF),
                    bright: rgb(0x111111),
                    text: rgb(0x2B2B2B),
                    muted: rgb(0x5C5C5C),
                    accent,
                    accent_hover: mix(accent, Color32::BLACK, 0.12),
                    on_accent: readable_on(accent),
                    good: rgb(0x1F7A3A),
                    warn: rgb(0x8A5A00),
                    bad: rgb(0xB42318),
                }
            }
            Mode::HighContrast => Self {
                mode,
                rail: Color32::BLACK,
                canvas: Color32::BLACK,
                control: Color32::BLACK,
                control_hover: rgb(0x1A1A1A),
                control_press: rgb(0x333333),
                raised: Color32::BLACK,
                hover: rgb(0x1A1A1A),
                selected: rgb(0x333333),
                inset: Color32::BLACK,
                line: rgb(0x808080),
                edge: Color32::WHITE,
                track: rgb(0x808080),
                bright: Color32::WHITE,
                text: Color32::WHITE,
                muted: rgb(0xE0E0E0),
                accent: rgb(0x1AEBFF),
                accent_hover: rgb(0x8AF5FF),
                on_accent: Color32::BLACK,
                good: rgb(0x3FF23F),
                warn: rgb(0xFFFF00),
                bad: rgb(0xFF8A8A),
            },
        }
    }

    /// The palette the window was given with [`apply`].
    pub fn of(ui: &Ui) -> Self {
        Self::from_ctx(ui.ctx())
    }

    pub fn from_ctx(ctx: &Context) -> Self {
        ctx.data(|data| data.get_temp(egui::Id::NULL)).unwrap_or_else(|| Self::new(Mode::Dark, Accent::Coral))
    }
}

/// What the person chose in Settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub mode: Mode,
    pub accent: Accent,
    /// Extra zoom on top of the monitor's scale. 1.0 is normal.
    pub zoom: f32,
    pub motion: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self { mode: Mode::Dark, accent: Accent::Coral, zoom: 1.0, motion: true }
    }
}

/// Gives the whole window its colours, text sizes and spacing.
pub fn apply(ctx: &Context, look: Look) {
    let palette = Palette::new(look.mode, look.accent);
    ctx.data_mut(|data| data.insert_temp(egui::Id::NULL, palette));
    ctx.set_theme(if look.mode == Mode::Light { egui::Theme::Light } else { egui::Theme::Dark });
    ctx.set_zoom_factor(look.zoom.clamp(0.8, 2.0));
    ctx.all_styles_mut(|style| {
        style.animation_time = if look.motion { 0.12 } else { 0.0 };
        style.text_styles = crate::fonts::text_styles();
        style.spacing.item_spacing = Vec2::new(8.0, 4.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.interact_size = Vec2::new(40.0, CONTROL_HEIGHT);
        style.spacing.menu_margin = Margin::same(4);
        // Over the margin, so nothing moves when a page grows long enough to scroll.
        style.spacing.scroll = egui::style::ScrollStyle { floating_allocated_width: 0.0, ..egui::style::ScrollStyle::thin() };
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = 0.45;

        let visuals = &mut style.visuals;
        visuals.dark_mode = look.mode != Mode::Light;
        visuals.panel_fill = palette.canvas;
        visuals.window_fill = palette.raised;
        visuals.window_stroke = Stroke::new(1.0, palette.edge);
        visuals.window_corner_radius = CornerRadius::same(6);
        visuals.menu_corner_radius = CornerRadius::same(6);
        visuals.extreme_bg_color = palette.control;
        visuals.text_edit_bg_color = Some(palette.control);
        visuals.faint_bg_color = palette.hover;
        visuals.hyperlink_color = palette.accent;
        visuals.warn_fg_color = palette.warn;
        visuals.error_fg_color = palette.bad;
        visuals.selection.bg_fill = palette.accent.gamma_multiply(0.35);
        visuals.selection.stroke = Stroke::new(1.0, palette.bright);
        let shadow = Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(90) };
        visuals.popup_shadow = shadow;
        visuals.window_shadow = shadow;
        for (widget, fill, text) in [
            (&mut visuals.widgets.noninteractive, palette.canvas, palette.text),
            (&mut visuals.widgets.inactive, palette.control, palette.text),
            (&mut visuals.widgets.hovered, palette.control_hover, palette.bright),
            (&mut visuals.widgets.active, palette.control_press, palette.bright),
            (&mut visuals.widgets.open, palette.control_hover, palette.bright),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, palette.line);
            widget.fg_stroke = Stroke::new(1.0, text);
            widget.corner_radius = RADIUS;
            widget.expansion = 0.0;
        }
    });
}

pub fn mix(a: Color32, b: Color32, amount: f32) -> Color32 {
    let blend = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * amount).round() as u8;
    Color32::from_rgb(blend(a.r(), b.r()), blend(a.g(), b.g()), blend(a.b(), b.b()))
}

fn luminance(color: Color32) -> f32 {
    let channel = |value: u8| {
        let v = f32::from(value) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

/// WCAG contrast ratio, 1 to 21.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Near-black or white, whichever reads better on `background`.
pub fn readable_on(background: Color32) -> Color32 {
    let dark = rgb(0x17120F);
    if contrast(dark, background) >= contrast(Color32::WHITE, background) { dark } else { Color32::WHITE }
}

fn lift(color: Color32, background: Color32) -> Color32 {
    (0..=20).map(|step| mix(color, Color32::WHITE, step as f32 * 0.05)).find(|c| contrast(*c, background) >= 4.5).unwrap_or(Color32::WHITE)
}

fn sink(color: Color32, background: Color32) -> Color32 {
    (0..=20).map(|step| mix(color, Color32::BLACK, step as f32 * 0.05)).find(|c| contrast(*c, background) >= 4.5).unwrap_or(Color32::BLACK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_reads_on_every_surface() {
        for mode in [Mode::Dark, Mode::Light, Mode::HighContrast] {
            for accent in Accent::PRESETS.into_iter().chain([Accent::Custom(rgb(0x000040)), Accent::Custom(rgb(0xFFFFE0))]) {
                let p = Palette::new(mode, accent);
                for surface in [p.rail, p.canvas, p.control, p.raised, p.selected, p.hover, p.inset] {
                    for (name, ink) in [("bright", p.bright), ("text", p.text), ("muted", p.muted)] {
                        let ratio = contrast(ink, surface);
                        assert!(ratio >= 4.5, "{mode:?} {accent:?}: {name} on {surface:?} is {ratio:.2}");
                    }
                }
                for (name, ink) in [("accent", p.accent), ("good", p.good), ("warn", p.warn), ("bad", p.bad)] {
                    let ratio = contrast(ink, p.canvas);
                    assert!(ratio >= 4.5, "{mode:?} {accent:?}: {name} on the page is {ratio:.2}");
                }
                assert!(contrast(p.on_accent, p.accent) >= 4.5, "{mode:?} {accent:?}: text on the accent");
            }
        }
    }
}

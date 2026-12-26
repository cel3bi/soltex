//! Vigil's settings while its page is open: what every tab reads and changes.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{ColorImage, TextureHandle, TextureOptions, Ui, vec2};
use soltex_ui::{Palette, Tone, hint, icon, icon_button, text_field};
use soltex_vigil::config::Credential;
use soltex_vigil::tones::AlarmPreset;
use soltex_vigil::{AlarmParts, Home, Image, PreviewState, SettingsSession, SoundCheck, VigilConfig, render_preview};

use crate::app::App;
use crate::dialogs::{Ask, Choose};
use crate::hub::Event;
use crate::job::Job;

/// Changes are written together once nothing has moved for this long.
const SETTLE: Duration = Duration::from_millis(400);

type Edit = Box<dyn Fn(&mut VigilConfig) + Send>;

/// Which setting a file that is being picked is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFor {
    Alarm,
    Voice,
    Count,
    AlarmPicture,
    Backdrop,
    IdlePicture,
}

impl FileFor {
    fn is_sound(self) -> bool {
        matches!(self, Self::Alarm | Self::Voice | Self::Count)
    }

    fn put(self, config: &mut VigilConfig, name: String) {
        use soltex_vigil::config::{AlarmVoice, CountSound};
        match self {
            Self::Alarm => (config.alarm_sound, config.alarm_clip) = (true, Some(name)),
            Self::Voice => (config.voice, config.voice_clip) = (AlarmVoice::Clip, Some(name)),
            Self::Count => (config.count_sound, config.count_clip) = (CountSound::Clip, Some(name)),
            Self::AlarmPicture => config.alarm_picture = Some(name),
            Self::Backdrop => config.backdrop = Some(name),
            Self::IdlePicture => config.idle_picture = Some(name),
        }
    }

    pub fn now(self, config: &VigilConfig) -> Option<&String> {
        match self {
            Self::Alarm => config.alarm_clip.as_ref(),
            Self::Voice => config.voice_clip.as_ref(),
            Self::Count => config.count_clip.as_ref(),
            Self::AlarmPicture => config.alarm_picture.as_ref(),
            Self::Backdrop => config.backdrop.as_ref(),
            Self::IdlePicture => config.idle_picture.as_ref(),
        }
    }

    pub fn clear(self, config: &mut VigilConfig) {
        match self {
            Self::Alarm => config.alarm_clip = None,
            Self::Voice => config.voice_clip = None,
            Self::Count => config.count_clip = None,
            Self::AlarmPicture => config.alarm_picture = None,
            Self::Backdrop => config.backdrop = None,
            Self::IdlePicture => config.idle_picture = None,
        }
    }

    pub fn is_there(self, home: &Home, name: &str) -> bool {
        if self.is_sound() { home.sound(Some(name)) } else { home.picture(Some(name)) }.is_some()
    }
}

/// Something slow to find out about this PC. Looked for once, when it's first asked for.
pub struct Found<T> {
    job: Job<T>,
    value: Option<T>,
}

impl<T> Default for Found<T> {
    fn default() -> Self {
        Self { job: Job::default(), value: None }
    }
}

impl<T: Send + 'static> Found<T> {
    /// `None` while it's being looked for.
    pub fn get(&mut self, app: &App, look: impl FnOnce() -> T + Send + 'static) -> Option<&T> {
        if let Some(value) = self.job.take() {
            self.value = Some(value);
        } else if self.value.is_none() && !self.job.running() {
            self.job.start(app, look);
        }
        self.value.as_ref()
    }

    /// Looks again. What it knew stays until then.
    pub fn look_again(&mut self, app: &App, look: impl FnOnce() -> T + Send + 'static) {
        self.job.start(app, look);
    }

    pub fn looking(&self) -> bool {
        self.job.running()
    }
}

const SOUNDS: Ask = Ask { title: "Choose a sound", choose: Choose::File, kinds: &[("Sounds", "*.mp3;*.wav;*.m4a;*.wma;*.aac;*.flac")] };
const PICTURES: Ask = Ask {
    title: "Choose a picture or video",
    choose: Choose::File,
    kinds: &[("Pictures and videos", "*.jpg;*.jpeg;*.png;*.bmp;*.gif;*.mp4;*.mov;*.wmv;*.m4v")],
};

pub struct Desk {
    pub home: Home,
    session: SettingsSession,
    /// The settings as the page shows them, with what isn't saved yet.
    pub config: VigilConfig,
    edits: Vec<(&'static str, Edit)>,
    due: Option<Instant>,
    /// The text box being typed in.
    typing: Option<(&'static str, String)>,
    /// What is playing, and under which name.
    sound: Option<(String, SoundCheck)>,
    picking: Job<Vec<PathBuf>>,
    copying: Job<Result<String, String>>,
    file_for: Option<FileFor>,
    pub file_problem: Option<(FileFor, String)>,
}

impl Desk {
    pub fn new(home: Home) -> Self {
        let session = SettingsSession::open(&home);
        Self {
            config: session.config().clone(),
            home,
            session,
            edits: Vec::new(),
            due: None,
            typing: None,
            sound: None,
            picking: Job::default(),
            copying: Job::default(),
            file_for: None,
            file_problem: None,
        }
    }

    /// "PIN" or "password", whichever unlocks.
    pub fn secret_word(&self) -> &'static str {
        if self.config.credential == Credential::Pin { "PIN" } else { "password" }
    }

    /// The whole alarm these settings are, unless the owner mixed one.
    pub fn preset(&self) -> Option<&'static AlarmPreset> {
        AlarmPreset::current(&self.config)
    }

    /// Changes a setting: shown now, saved in a moment. A later change under the same `key` replaces this one.
    pub fn set(&mut self, key: &'static str, edit: impl Fn(&mut VigilConfig) + Send + 'static) {
        edit(&mut self.config);
        self.config.normalize();
        self.edits.retain(|(other, _)| *other != key);
        self.edits.push((key, Box::new(edit)));
        self.due = Some(Instant::now() + SETTLE);
    }

    /// Before the page is drawn: saves what has settled, and takes files that were picked.
    pub fn tick(&mut self, ui: &Ui, app: &Arc<App>) {
        if let Some(due) = self.due {
            let now = Instant::now();
            if now >= due {
                self.save(app);
            } else {
                ui.ctx().request_repaint_after(due - now);
            }
        }
        if self.sound.as_ref().is_some_and(|(_, sound)| sound.is_over()) {
            self.sound = None;
        }
        if let (Some(file), Some(what)) = (self.picking.take().and_then(|files| files.into_iter().next()), self.file_for) {
            let home = self.home.clone();
            self.file_problem = None;
            self.copying.start(app, move || if what.is_sound() { home.add_sound(&file) } else { home.add_picture(&file) });
        }
        if let (Some(copied), Some(what)) = (self.copying.take(), self.file_for) {
            match copied {
                Ok(name) => self.set("file", move |config| what.put(config, name.clone())),
                Err(problem) => self.file_problem = Some((what, problem)),
            }
            // Another file must not replace this change before it is saved.
            self.save(app);
        }
    }

    /// Writes what isn't saved yet.
    pub fn save(&mut self, app: &Arc<App>) {
        self.due = None;
        let edits = std::mem::take(&mut self.edits);
        if edits.is_empty() {
            return;
        }
        if let Err(problem) = self.session.change(|config| edits.iter().for_each(|(_, edit)| edit(config))) {
            app.show(Tone::Warn, "Vigil", problem);
        }
        self.config = self.session.config().clone();
        app.vigil_changed();
    }

    /// The lock, or another copy of Vigil, may have saved something.
    pub fn reload(&mut self) {
        if self.edits.is_empty() {
            self.session.refresh();
            self.config = self.session.config().clone();
        }
    }

    /// The settings after a worker thread changed the PIN.
    pub fn take_session(&mut self, app: &Arc<App>, session: SettingsSession) {
        self.session = session;
        self.config = self.session.config().clone();
        app.vigil_changed();
    }

    pub fn leave(&mut self, app: &Arc<App>) {
        self.sound = None;
        self.typing = None;
        self.save(app);
    }

    /// A text box for a setting. Empty means the usual words, shown as the hint.
    pub fn text(
        &mut self,
        ui: &mut Ui,
        name: &'static str,
        usual: &str,
        (width, most): (f32, usize),
        now: Option<String>,
        put: fn(&mut VigilConfig, Option<String>),
    ) {
        let mut text = match &self.typing {
            Some((other, text)) if *other == name => text.clone(),
            _ => now.unwrap_or_default(),
        };
        let field = text_field(ui, name, &mut text, usual, width);
        if field.changed() {
            text = text.chars().take(most).collect();
            let words = Some(text.trim().to_owned()).filter(|words| !words.is_empty());
            self.set(name, move |config| put(config, words.clone()));
        }
        if field.has_focus() {
            self.typing = Some((name, text));
        } else if self.typing.as_ref().is_some_and(|(other, _)| *other == name) {
            self.typing = None;
        }
    }

    pub fn pick(&mut self, app: &Arc<App>, what: FileFor) {
        self.file_for = Some(what);
        app.ask_for_files(&mut self.picking, if what.is_sound() { SOUNDS } else { PICTURES });
    }

    /// A file is being chosen or copied.
    pub fn busy(&self) -> bool {
        self.picking.running() || self.copying.running()
    }

    /// Plays some of the alarm with `config`, or stops it.
    pub fn play_button(
        &mut self,
        ui: &mut Ui,
        app: &Arc<App>,
        name: &str,
        parts: AlarmParts,
        config: impl FnOnce(&VigilConfig) -> VigilConfig,
    ) {
        let playing = self.sound.as_ref().is_some_and(|(what, _)| what == name);
        let (glyph, words) = if playing { (icon::STOP, format!("Stop {name}")) } else { (icon::PLAY, format!("Play {name}")) };
        if icon_button(ui, glyph, &words).clicked() {
            self.sound = None;
            if !playing {
                let mut config = config(&self.config);
                config.alarm_sound = true;
                let hub = Arc::clone(&app.hub);
                let over = Arc::new(move || hub.send(Event::Refresh));
                self.sound = Some((name.to_owned(), SoundCheck::start(&self.home, &config, parts, over)));
            }
        }
    }
}

type Wanted = (VigilConfig, PreviewState, [u32; 2]);

/// The lock screen in little, as it will look with these settings.
#[derive(Default)]
pub struct Preview {
    drawing: Job<(Wanted, Result<Image, String>)>,
    shown: Option<(Wanted, Result<TextureHandle, String>)>,
}

impl Preview {
    pub fn show(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &Desk, state: PreviewState, width: f32) {
        let size = vec2(width, (width * 9.0 / 16.0).round());
        let scale = ui.ctx().pixels_per_point();
        let wanted: Wanted = (desk.config.clone(), state, [(size.x * scale).round() as u32, (size.y * scale).round() as u32]);
        if let Some((what, result)) = self.drawing.take() {
            let picture = result.map(|image| {
                let picture = ColorImage::from_rgba_unmultiplied([image.width as usize, image.height as usize], &image.rgba);
                ui.ctx().load_texture("vigil-preview", picture, TextureOptions::LINEAR)
            });
            self.shown = Some((what, picture));
        }
        if self.shown.as_ref().is_none_or(|(what, _)| *what != wanted) && !self.drawing.running() {
            let home = desk.home.clone();
            self.drawing.start(app, move || {
                let (config, state, [width, height]) = &wanted;
                let image = render_preview(&home, config, *state, (*width, *height));
                (wanted, image)
            });
        }
        let p = Palette::of(ui);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Image, true, "How it looks"));
        let whole = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        ui.painter().rect_filled(rect, soltex_ui::theme::RADIUS, egui::Color32::BLACK);
        match self.shown.as_ref().map(|(_, picture)| picture) {
            Some(Ok(texture)) => {
                egui::Image::new((texture.id(), size)).corner_radius(soltex_ui::theme::RADIUS).uv(whole).paint_at(ui, rect);
            }
            Some(Err(problem)) => {
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect.shrink(16.0)), |ui| hint(ui, problem));
            }
            None => {}
        }
        ui.painter().rect_stroke(rect, soltex_ui::theme::RADIUS, egui::Stroke::new(1.0, p.edge), egui::StrokeKind::Inside);
    }
}

//! The Camera tab: a photo and a video of whoever sets off the alarm, and where they go.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{ColorImage, TextureHandle, TextureOptions, Ui, vec2};
use soltex_ui::{Button, Palette, Row, Tone, hint, link, section, select};
use soltex_vigil::{GOOGLE_DRIVE_DOWNLOAD, Recording, SavePlace, kept, recordings, save_problem, test_photo};

use super::desk::{Desk, Found};
use super::{Tab, entry};
use crate::app::App;
use crate::dialogs::{Ask, Choose};
use crate::job::Job;
use crate::search::Entry;
use crate::system;

const RECORD: &str = "Use the camera";
const WHICH: &str = "Which camera";
const PHOTOS: &str = "Photos to send";
const SEND_PHOTO: &str = "Send the photo";
const SEND_VIDEO: &str = "Send the video";
const KEEP: &str = "Keep recordings on this PC";
const FOLDER: &str = "Recordings folder";
const COPY: &str = "Copy them somewhere else too";
const DELETE: &str = "Delete recordings after";
const PAST: &str = "Past alarms";
/// How many are listed.
const SHOWN: usize = 6;

pub fn entries() -> Vec<Entry> {
    vec![
        entry(Tab::Camera, RECORD, "webcam record picture photo video who"),
        entry(Tab::Camera, WHICH, "webcam device"),
        entry(Tab::Camera, PHOTOS, "webcam alert"),
        entry(Tab::Camera, SEND_PHOTO, "webcam alert phone"),
        entry(Tab::Camera, SEND_VIDEO, "webcam alert phone"),
        entry(Tab::Camera, KEEP, "webcam videos save"),
        entry(Tab::Camera, FOLDER, "webcam videos save location"),
        entry(Tab::Camera, COPY, "google drive onedrive backup usb"),
        entry(Tab::Camera, DELETE, "webcam videos days clean"),
        entry(Tab::Camera, PAST, "recordings who was here videos photos"),
    ]
}

/// Which folder is being chosen.
#[derive(Clone, Copy, PartialEq)]
enum FolderFor {
    Keep,
    Copy,
}

#[derive(Default)]
pub struct CameraTab {
    cameras: Found<Vec<String>>,
    places: Found<Vec<SavePlace>>,
    past: Found<Vec<Recording>>,
    taking: Job<Result<(PathBuf, ColorImage), String>>,
    photo: Option<Result<TextureHandle, String>>,
    asking: Job<Vec<PathBuf>>,
    checking: Job<(PathBuf, Option<String>)>,
    folder_for: Option<FolderFor>,
    problem: Option<(FolderFor, String)>,
}

/// Takes a photo and reads it back. It isn't kept.
fn take(home: &soltex_vigil::Home, config: &soltex_vigil::VigilConfig) -> Result<(PathBuf, ColorImage), String> {
    let file = test_photo(home, config)?;
    let picture = image::open(&file).map_err(|_| "The photo couldn't be read.".to_owned());
    let _ = std::fs::remove_file(&file);
    let picture = picture?.thumbnail(1280, 720).to_rgba8();
    let size = [picture.width() as usize, picture.height() as usize];
    Ok((file, ColorImage::from_rgba_unmultiplied(size, picture.as_raw())))
}

impl CameraTab {
    /// The tab was opened: recordings may have come since.
    pub fn opened(&mut self, app: &App, desk: &Desk) {
        self.look_for_past(app, desk);
    }

    pub fn leave(&mut self) {
        self.photo = None;
    }

    fn look_for_past(&mut self, app: &App, desk: &Desk) {
        let (home, config) = (desk.home.clone(), desk.config.clone());
        self.past.look_again(app, move || recordings(&home, &config));
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        section(ui, "Camera", "Takes a picture of whoever sets off the alarm.");
        let row = Row::new(RECORD).hint("If other people use this room, tell them there's a camera.");
        desk.switch(ui, row, RECORD, |c| c.camera_on, |c, on| c.camera_on = on);
        self.which(ui, app, desk);
        if desk.config.camera_on {
            let alerts = desk.config.alert_sealed.is_some();
            section(ui, "With the alert", if alerts { "" } else { "These go out once you've set up alerts, on the Alerts tab." });
            let row = Row::new(SEND_PHOTO).hint("A few seconds in.");
            desk.switch(ui, row, SEND_PHOTO, |c| c.send_photo, |c, on| c.send_photo = on);
            if desk.config.send_photo {
                let choices = [(1, "1"), (2, "2"), (3, "3"), (4, "4"), (5, "5")];
                let row = Row::new(PHOTOS).hint("A few seconds apart.").child();
                desk.choose(ui, row, (PHOTOS, 90.0), &choices, |c| c.photos, |c, photos| c.photos = photos);
            }
            let row = Row::new(SEND_VIDEO).hint("If the countdown runs out.").last();
            desk.switch(ui, row, SEND_VIDEO, |c| c.send_video, |c, on| c.send_video = on);
            self.keeping(ui, app, desk);
        }
        self.past(ui, app, desk);
    }

    fn which(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        if !desk.config.camera_on {
            return;
        }
        let home = desk.home.clone();
        let made_up = app.made_up_cameras();
        let look = move || made_up.unwrap_or_else(|| soltex_vigil::cameras(&home));
        let cameras = self.cameras.get(app, look.clone()).cloned();
        let looking = self.cameras.looking();
        let mut chosen = desk.config.camera_device.clone();
        let mut choices = vec![(String::new(), "The first one found".to_owned())];
        choices.extend(cameras.iter().flatten().map(|name| (name.clone(), name.clone())));
        if choices.iter().all(|(name, _)| *name != chosen) {
            let about = if cameras.is_some() { format!("{chosen} (not connected)") } else { chosen.clone() };
            choices.push((chosen.clone(), about));
        }
        let none = cameras.as_ref().is_some_and(Vec::is_empty);
        let about = if looking && cameras.is_none() {
            "Looking for cameras\u{2026}"
        } else if none {
            "No camera found. Plug one in, then look again."
        } else {
            ""
        };
        let mut again = false;
        let changed = Row::new(WHICH).hint(about).show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if none {
                again = Button::new("Look again").enabled(!looking).show(ui).clicked();
            }
            select(ui, WHICH, &mut chosen, &choices, 240.0).changed()
        });
        if again {
            self.cameras.look_again(app, look);
        }
        if changed {
            desk.set(WHICH, move |config| config.camera_device.clone_from(&chosen));
        }
        self.test(ui, app, desk);
    }

    fn test(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &Desk) {
        if let Some(taken) = self.taking.take() {
            let picture = taken.map(|(_, picture)| ui.ctx().load_texture("test photo", picture, TextureOptions::LINEAR));
            self.photo = Some(picture);
        }
        let taking = self.taking.running();
        let (hint_text, problem) = match &self.photo {
            Some(Ok(_)) => ("That's what it'll send.", ""),
            Some(Err(problem)) => ("", problem.as_str()),
            None => ("It isn't kept.", ""),
        };
        let bad = Palette::of(ui).bad;
        let mut go = false;
        Row::new("See what it sees").hint(hint_text).status(bad, problem).last().show(ui, |ui| {
            let words = if taking { "Taking it" } else { "Take a test photo" };
            go = Button::new(words).enabled(!taking).show(ui).clicked();
        });
        if go {
            let (home, config) = (desk.home.clone(), desk.config.clone());
            self.taking.start(app, move || take(&home, &config));
        }
        if let Some(Ok(photo)) = &self.photo {
            let most = vec2(420.0_f32.min(ui.available_width()), 300.0);
            ui.add(egui::Image::new(photo).max_size(most).corner_radius(soltex_ui::theme::RADIUS).alt_text("Your test photo"));
            ui.add_space(8.0);
        }
    }

    fn keeping(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        self.take_folder(app, desk);
        section(ui, "Where recordings go", "");
        let alone = !desk.config.keep_recordings
            && desk.config.copy_dir.is_none()
            && (desk.config.alert_sealed.is_none() || !desk.config.send_photo && !desk.config.send_video);
        let p = Palette::of(ui);
        let warning = if alone { "Nothing keeps or sends the recordings, so they'll be deleted." } else { "" };
        let row = Row::new(KEEP).status(p.warn, warning);
        desk.switch(ui, row, KEEP, |c| c.keep_recordings, |c, on| c.keep_recordings = on);
        let busy = self.asking.running() || self.checking.running();
        let problem = |what| self.problem.as_ref().filter(|(about, _)| *about == what).map_or("", |(_, text)| text.as_str());
        let mut ask = None;
        if desk.config.keep_recordings {
            let folder = kept(&desk.home, &desk.config);
            Row::new(FOLDER).hint(&folder.display().to_string()).status(p.bad, problem(FolderFor::Keep)).child().show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if Button::new("Change\u{2026}").name("Change the recordings folder").enabled(!busy).show(ui).clicked() {
                    ask = Some(FolderFor::Keep);
                }
                if Button::new("Open").quiet().name("Open the recordings folder").show(ui).clicked() {
                    open_folder(app, &folder);
                }
            });
            let now = desk.config.keep_days;
            let own = format!("{now} days");
            let mut choices = vec![(0, "Never"), (7, "7 days"), (30, "30 days"), (90, "90 days")];
            if choices.iter().all(|(days, _)| *days != now) {
                choices.push((now, &own));
            }
            let row = Row::new(DELETE).hint("The ones on this PC.").child();
            desk.choose(ui, row, (DELETE, 120.0), &choices, |c| c.keep_days, |c, days| c.keep_days = days);
        }
        let made_up = app.made_up_places();
        let places = self.places.get(app, move || made_up.unwrap_or_else(soltex_vigil::save_places)).cloned().unwrap_or_default();
        let copy = desk.config.copy_dir.as_deref().map(PathBuf::from);
        let known = copy.as_ref().and_then(|copy| places.iter().find(|place| same(&place.folder, copy)));
        let about = match (&copy, known) {
            (_, Some(place)) if !place.about.is_empty() => place.about.to_owned(),
            (Some(copy), _) => copy.display().to_string(),
            (None, _) => "So they're safe even if the PC is taken.".to_owned(),
        };
        // The last choice opens Windows' folder dialog.
        #[derive(Clone, PartialEq)]
        enum Place {
            Nowhere,
            At(PathBuf),
            Choose,
        }
        let now = copy.clone().map_or(Place::Nowhere, |copy| Place::At(known.map_or(copy, |place| place.folder.clone())));
        let mut chosen = now.clone();
        let mut choices = vec![(Place::Nowhere, "Nowhere else".to_owned())];
        choices.extend(places.iter().map(|place| (Place::At(place.folder.clone()), place.name.clone())));
        if let (Some(copy), None) = (&copy, known) {
            choices.push((Place::At(copy.clone()), copy.file_name().unwrap_or(copy.as_os_str()).to_string_lossy().into_owned()));
        }
        choices.push((Place::Choose, "Another folder\u{2026}".to_owned()));
        let row = Row::new(COPY).hint(&about).status(p.bad, problem(FolderFor::Copy)).last();
        if row.show(ui, |ui| select(ui, COPY, &mut chosen, &choices, 220.0).changed()) {
            match chosen {
                Place::Nowhere => desk.set(COPY, |config| config.copy_dir = None),
                Place::At(folder) => self.check(app, FolderFor::Copy, folder),
                Place::Choose => ask = Some(FolderFor::Copy),
            }
        }
        if !places.is_empty() && places.iter().all(|place| !place.name.contains("Google Drive")) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                hint(ui, "Google Drive isn't on this PC.");
                if link(ui, "Get it").clicked() {
                    system::open(GOOGLE_DRIVE_DOWNLOAD);
                }
            });
        }
        if let Some(what) = ask {
            self.folder_for = Some(what);
            self.problem = None;
            let title = if what == FolderFor::Keep { "Where to keep recordings" } else { "Where to copy recordings" };
            app.ask_for_files(&mut self.asking, Ask { title, choose: Choose::Folder, kinds: &[] });
        }
    }

    fn check(&mut self, app: &App, what: FolderFor, folder: PathBuf) {
        self.folder_for = Some(what);
        self.problem = None;
        self.checking.start(app, move || {
            let problem = save_problem(&folder);
            (folder, problem)
        });
    }

    /// A folder was picked, or found fit to save in.
    fn take_folder(&mut self, app: &Arc<App>, desk: &mut Desk) {
        let Some(what) = self.folder_for else { return };
        if let Some(folder) = self.asking.take().and_then(|folders| folders.into_iter().next()) {
            self.check(app, what, folder);
        }
        match self.checking.take() {
            Some((_, Some(problem))) => self.problem = Some((what, problem)),
            Some((folder, None)) => {
                let folder = folder.display().to_string();
                match what {
                    FolderFor::Keep => desk.set(FOLDER, move |config| config.capture_dir = Some(folder.clone())),
                    FolderFor::Copy => desk.set(COPY, move |config| config.copy_dir = Some(folder.clone())),
                }
                desk.save(app);
                self.look_for_past(app, desk);
            }
            None => {}
        }
    }

    fn past(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &Desk) {
        let (home, config) = (desk.home.clone(), desk.config.clone());
        let Some(past) = self.past.get(app, move || recordings(&home, &config)) else { return };
        if past.is_empty() {
            return;
        }
        section(ui, PAST, "");
        let shown = past.len().min(SHOWN);
        for (index, recording) in past.iter().take(shown).enumerate() {
            let at = &recording.at;
            let title = format!("{}-{:02}-{:02}  {:02}:{:02}", at.year, at.month, at.day, at.hour, at.minute);
            let about = match recording.photos.len() {
                0 => String::new(),
                1 => "1 photo".to_owned(),
                photos => format!("{photos} photos"),
            };
            let row = Row::new(&title).hint(&about);
            if index + 1 == shown { row.last() } else { row }.show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(video) = &recording.video
                    && Button::new("Watch").name(&format!("Watch the video from {title}")).show(ui).clicked()
                {
                    system::open(&video.display().to_string());
                }
                if let Some(photo) = recording.photos.first()
                    && Button::new("Photo").name(&format!("See the photo from {title}")).show(ui).clicked()
                {
                    system::open(&photo.display().to_string());
                }
            });
        }
        if past.len() > shown {
            ui.add_space(8.0);
            hint(ui, &format!("{} more are in the folder.", past.len() - shown));
        }
        if link(ui, "Open the folder").clicked() {
            open_folder(app, &kept(&desk.home, &desk.config));
        }
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

fn open_folder(app: &App, folder: &Path) {
    let _ = std::fs::create_dir_all(folder);
    if !system::open(&folder.display().to_string()) {
        app.show(Tone::Warn, crate::vigil::AREA, "Windows couldn't open that folder.");
    }
}

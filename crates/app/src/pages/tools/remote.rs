//! Remote help with RustDesk: letting somebody help here, or helping somebody else. Soltex only ever starts a copy whose
//! signature checks out.

use std::path::PathBuf;
use std::sync::Arc;

use egui::Ui;
use soltex_system::{Error, PeerId, RustDesk, remote_help_status};
use soltex_ui::{Button, Palette, Row, Tone, confirm, expander, hint, icon, section, text_field};

use crate::app::App;
use crate::dialogs::{Ask, Choose};
use crate::job::Job;
use crate::search::Entry;
use crate::settings::Destination;

const SHARE: &str = "Let someone help me";
const CONNECT: &str = "Help someone else";
pub const ANCHORS: [&str; 2] = [SHARE, CONNECT];

#[derive(Clone)]
enum Start {
    Share,
    Connect(PeerId),
}

#[derive(Default)]
pub struct RemoteTab {
    looked: bool,
    looking: Job<Result<Option<RustDesk>, Error>>,
    found: Option<Arc<RustDesk>>,
    file: Job<Vec<PathBuf>>,
    peer: String,
    question: Option<Start>,
    starting: Job<Result<String, Error>>,
    details_open: bool,
}

impl RemoteTab {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        if !self.looked && app.security().is_some() {
            self.looked = true;
            self.looking.start(app, || Ok(RustDesk::find()));
        }
        match self.looking.take() {
            Some(Ok(found)) => self.found = found.map(Arc::new),
            Some(Err(problem)) => app.show(Tone::Warn, "Remote help", format!("That file can't be used: {problem}")),
            None => {}
        }
        if let Some(path) = self.file.take().and_then(|files| files.into_iter().next()) {
            self.looking.start(app, move || RustDesk::choose(&path).map(Some));
        }
        match self.starting.take() {
            Some(Ok(text)) => app.show(Tone::Good, "Remote help", text),
            Some(Err(problem)) => {
                app.show(Tone::Warn, "Remote help", problem.to_string());
                // It may have changed since it was checked.
                self.looked = false;
            }
            None => {}
        }

        section(ui, "RustDesk", "");
        let trusted = self.found.as_ref().is_some_and(|copy| copy.trusted());
        self.status(ui, app, trusted);
        let ready = trusted && !self.starting.running();
        Row::new(SHARE).hint("RustDesk opens and shows your ID. It asks you before anyone can see or control your screen.").show(
            ui,
            |ui| {
                if Button::new("Open RustDesk").enabled(ready).name("Open RustDesk so someone can help me").show(ui).clicked() {
                    self.question = Some(Start::Share);
                }
            },
        );
        let peer = PeerId::new(&self.peer);
        let about = match &peer {
            _ if self.peer.is_empty() => "Type the ID shown in their RustDesk window.",
            Ok(_) => "Only connect to a PC whose owner asked for your help.",
            Err(problem) => problem,
        };
        Row::new(CONNECT).hint(about).last().show(ui, |ui| {
            let connect = Button::new("Connect").primary().enabled(ready && peer.is_ok()).show(ui).clicked();
            let typed = text_field(ui, "Their RustDesk ID", &mut self.peer, "123 456 789", 170.0);
            let entered = typed.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if (connect || (entered && ready))
                && let Ok(peer) = peer
            {
                self.question = Some(Start::Connect(peer));
            }
        });
        if let Some(copy) = &self.found {
            ui.add_space(14.0);
            expander(
                ui,
                "Technical details",
                "",
                &mut self.details_open,
                |_| {},
                |ui| {
                    ui.add_space(8.0);
                    hint(ui, &copy.technical());
                    ui.add_space(8.0);
                },
            );
        }
        self.ask(ui, app);
    }

    fn status(&mut self, ui: &mut Ui, app: &Arc<App>, trusted: bool) {
        let p = Palette::of(ui);
        let looking = self.looking.running();
        let (title, about) = if looking && self.found.is_none() {
            ("Looking for RustDesk\u{2026}", String::new())
        } else {
            remote_help_status(self.found.as_deref())
        };
        let color = if trusted { p.good } else { p.muted };
        Row::new(title).anchor("RustDesk").icon(icon::REMOTE).tint(color).hint(&about).show(ui, |ui| {
            if !trusted && Button::new("Choose\u{2026}").enabled(!looking).name("Choose RustDesk").show(ui).clicked() {
                let kinds: &[_] = &[("RustDesk", "RustDesk.exe")];
                app.ask_for_files(&mut self.file, Ask { title: "Choose RustDesk.exe", choose: Choose::File, kinds });
            }
        });
    }

    fn ask(&mut self, ui: &Ui, app: &Arc<App>) {
        let Some(start) = &self.question else { return };
        let (title, text, action) = match start {
            Start::Share => (
                SHARE,
                "RustDesk opens so you can share this PC with someone you trust. RustDesk asks before anyone can see or control your screen.",
                "Open RustDesk",
            ),
            Start::Connect(_) => {
                (CONNECT, "Connect only to a PC whose owner asked for your help. RustDesk asks them to accept.", "Connect")
            }
        };
        let Some(yes) = confirm(ui.ctx(), title, text, action, false) else { return };
        let Some(start) = self.question.take().filter(|_| yes) else { return };
        let (Some(copy), Some(security)) = (self.found.clone(), app.security()) else { return };
        self.starting.start(app, move || match start {
            Start::Share => security.share_screen(&copy),
            Start::Connect(peer) => security.connect(&copy, &peer),
        });
    }
}

pub fn entries() -> Vec<Entry> {
    [(SHARE, "remote help rustdesk share screen support"), (CONNECT, "remote control rustdesk connect id support")]
        .map(|(title, words)| Entry::new(Destination::Tools, title, "Tools, Remote help", words))
        .into()
}

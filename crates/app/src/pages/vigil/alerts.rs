//! The Alerts tab: a message on the owner's phone, and locking from Discord.

use std::sync::Arc;

use egui::{Key, Ui};
use soltex_ui::{Button, Palette, Row, Tone, checkbox, hint, inset, link, notice, section, text_field};
use soltex_vigil::config::{AlertPing, MAX_ALERT_NAME, MAX_ALERT_TEXT};
use soltex_vigil::{PORTAL, invite_link, is_alert_link, is_discord_link, mask_link, send_test_alert, set_up_bot};

use super::desk::Desk;
use super::{Tab, entry};
use crate::app::App;
use crate::job::Job;
use crate::search::Entry;
use crate::system;

const LINK: &str = "Where alerts go";
const WHEN: &str = "Also tell me when";
const NAME: &str = "Call this PC";
const TEXT: &str = "The alarm message";
const PING: &str = "Who Discord pings";
const BOT: &str = "Lock from Discord";

pub fn entries() -> Vec<Entry> {
    vec![
        entry(Tab::Alerts, LINK, "discord webhook ntfy phone notify message link"),
        entry(Tab::Alerts, WHEN, "notify wrong try touched locked unlocked"),
        entry(Tab::Alerts, NAME, "alert pc name"),
        entry(Tab::Alerts, TEXT, "alert words"),
        entry(Tab::Alerts, PING, "discord here everyone mention"),
        entry(Tab::Alerts, BOT, "discord bot command slash lock status remote"),
    ]
}

/// How something with Discord went.
type Said = Option<(Tone, String)>;

#[derive(Default)]
pub struct AlertsTab {
    link: String,
    how: bool,
    testing: Job<bool>,
    said: Said,
    token: String,
    connecting: Job<Result<(String, String), String>>,
    bot_said: Said,
    bot_open: bool,
}

fn say(ui: &mut Ui, said: &Said) {
    if let Some((tone, text)) = said {
        ui.add_space(8.0);
        notice(ui, *tone, text, |_| {});
    }
}

impl AlertsTab {
    pub fn leave(&mut self) {
        self.token.clear();
        self.link.clear();
        (self.said, self.bot_said) = (None, None);
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        section(ui, "Messages", "When the alarm goes off, Vigil can message you, so you see it on your phone.");
        let saved = desk.config.alert_url();
        if let Some(works) = self.testing.take() {
            self.said = Some(if works {
                (Tone::Good, "It works. Look at your phone.".to_owned())
            } else {
                (Tone::Bad, "The message didn't arrive. Check the link and your connection.".to_owned())
            });
        }
        match &saved {
            Some(url) => self.has_link(ui, app, desk, url),
            None => self.no_link(ui, app, desk),
        }
        say(ui, &self.said);
        if let Some(url) = &saved {
            Self::details(ui, desk, is_discord_link(url));
        }
        self.bot(ui, app, desk);
    }

    fn has_link(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, url: &str) {
        let testing = self.testing.running();
        let (mut test, mut remove) = (false, false);
        Row::new(LINK).hint(&mask_link(url)).last().show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            remove = Button::new("Remove").quiet().name("Remove the alert link").show(ui).clicked();
            test = Button::new(if testing { "Sending" } else { "Send a test" }).enabled(!testing).show(ui).clicked();
        });
        if test {
            desk.save(app);
            self.said = None;
            let (home, config) = (desk.home.clone(), desk.config.clone());
            self.testing.start(app, move || send_test_alert(&home, &config));
        }
        if remove {
            self.said = None;
            self.set_link(app, desk, None);
        }
    }

    fn set_link(&mut self, app: &Arc<App>, desk: &mut Desk, url: Option<String>) -> bool {
        // Sealed first: a link Windows couldn't protect must never reach the file.
        let mut sealed = desk.config.clone();
        if let Err(problem) = sealed.set_alert_url(url.as_deref()) {
            self.said = Some((Tone::Bad, problem));
            return false;
        }
        let sealed = sealed.alert_sealed;
        desk.set("alert link", move |config| config.alert_sealed.clone_from(&sealed));
        desk.save(app);
        true
    }

    fn no_link(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        let typed = self.link.trim().to_owned();
        let usable = is_alert_link(&typed);
        let p = Palette::of(ui);
        let problem = if typed.len() > 8 && !typed.starts_with("https://") { "The link needs to start with https://" } else { "" };
        let mut save = false;
        let row = Row::new(LINK).hint("Paste a Discord webhook link, or an ntfy address.").status(p.bad, problem).last();
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            save = Button::new("Save").primary().enabled(usable).name("Save the alert link").show(ui).clicked();
            let field = text_field(ui, LINK, &mut self.link, "https://", 280.0);
            save |= usable && field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
        });
        if save && self.set_link(app, desk, Some(typed.clone())) {
            self.link.clear();
            let known = is_discord_link(&typed) || typed.contains("ntfy");
            self.said = Some(if known {
                (Tone::Good, "Saved. Send a test to see it arrive.".to_owned())
            } else {
                (Tone::Info, "Saved. It isn't Discord or ntfy, so it only gets the message, without photos.".to_owned())
            });
        }
        if self.how {
            inset(ui, |ui| {
                ui.add_space(10.0);
                for step in [
                    "1. In Discord, make a server of your own if you don't have one.",
                    "2. Click the gear next to a channel, then Integrations, then Webhooks.",
                    "3. Click New Webhook, then Copy Webhook URL, and paste it above.",
                    "Anyone who has the link can post there, so keep it to yourself.",
                ] {
                    hint(ui, step);
                    ui.add_space(6.0);
                }
                ui.add_space(4.0);
            });
        } else if link(ui, "Where do I get one?").clicked() {
            self.how = true;
        }
    }

    fn details(ui: &mut Ui, desk: &mut Desk, discord: bool) {
        ui.add_space(8.0);
        type Which = (&'static str, fn(&mut soltex_vigil::VigilConfig) -> &mut bool);
        let choices: [Which; 4] = [
            ("Someone gets it wrong", |c| &mut c.tell_wrong_try),
            ("Someone touches the keyboard or mouse", |c| &mut c.tell_touched),
            ("It's locked", |c| &mut c.tell_locked),
            ("It's unlocked", |c| &mut c.tell_unlocked),
        ];
        Row::new(WHEN).hint("You always hear about the alarm, and anyone trying to get past the lock.").last().show(ui, |_| {});
        for (name, of) in choices {
            let mut on = *of(&mut desk.config);
            if checkbox(ui, &mut on, name).changed() {
                desk.set(name, move |config| *of(config) = on);
            }
            ui.add_space(6.0);
        }
        ui.add_space(6.0);
        soltex_ui::hairline(ui);
        Row::new(NAME).hint("In the messages.").show(ui, |ui| {
            let usual = std::env::var("COMPUTERNAME").unwrap_or_default();
            let now = desk.config.alert_name.clone();
            desk.text(ui, NAME, &usual, (240.0, MAX_ALERT_NAME), now, |c, text| c.alert_name = text);
        });
        let row = Row::new(TEXT);
        if discord { row } else { row.last() }.show(ui, |ui| {
            let now = desk.config.alert_text.clone();
            let usual = "Someone's trying to get into this PC.";
            desk.text(ui, TEXT, usual, (320.0, MAX_ALERT_TEXT), now, |c, text| c.alert_text = text);
        });
        if discord {
            let choices = [(AlertPing::Nobody, "Nobody"), (AlertPing::Here, "@here"), (AlertPing::Everyone, "@everyone")];
            let row = Row::new(PING).hint("When the alarm goes off.").last();
            desk.choose(ui, row, (PING, 160.0), &choices, |c| c.alert_ping, |c, ping| c.alert_ping = ping);
        }
    }

    fn bot(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        section(ui, BOT, "Type /lock in your Discord server and this PC locks. /status says whether it's locked.");
        match self.connecting.take() {
            Some(Ok((sealed, bot))) => {
                desk.set("bot", move |config| {
                    (config.bot_sealed, config.bot_app) = (Some(sealed.clone()), Some(bot.clone()));
                });
                desk.save(app);
                self.bot_said = Some((Tone::Good, "Connected. Now add it to your server.".to_owned()));
            }
            Some(Err(problem)) => self.bot_said = Some((Tone::Bad, problem)),
            None => {}
        }
        if desk.config.bot_sealed.is_some() {
            let mut off = false;
            Row::new("Your bot is connected").hint("Add it to your server, then type /lock or /status there.").last().show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                off = Button::new("Turn off").quiet().name("Turn off locking from Discord").show(ui).clicked();
                if let Some(bot) = &desk.config.bot_app
                    && Button::new("Add it to my server").show(ui).clicked()
                {
                    system::open(&invite_link(bot));
                }
            });
            if off {
                desk.set("bot", |config| (config.bot_sealed, config.bot_app) = (None, None));
                desk.save(app);
                let text = "Discord can't lock this PC any more. Delete the bot in the Developer Portal if you like.";
                self.bot_said = Some((Tone::Info, text.to_owned()));
            }
        } else if self.bot_open {
            self.connect(ui, app, desk);
        } else {
            let about = "Only admins of servers you own can use it, and nothing in Discord can unlock it.";
            Row::new("Not set up").hint(about).last().show(ui, |ui| {
                self.bot_open = Button::new("Set it up").name("Set up locking from Discord").show(ui).clicked();
            });
        }
        say(ui, &self.bot_said);
    }

    fn connect(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &Desk) {
        Row::new("1. Make a bot").hint("In Discord's Developer Portal, click New Application and call it Vigil.").show(ui, |ui| {
            if Button::new("Open the Developer Portal").show(ui).clicked() {
                system::open(PORTAL);
            }
        });
        Row::new("2. Copy its token").hint("Click Bot, then Reset Token, then Copy.").show(ui, |_| {});
        let busy = self.connecting.running();
        let mut go = false;
        Row::new("3. Paste it here").last().show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let ready = !busy && !self.token.trim().is_empty();
            go = Button::new(if busy { "Checking" } else { "Connect" }).primary().enabled(ready).show(ui).clicked();
            soltex_ui::secret_field(ui, "The bot's token", &mut self.token, "", 260.0);
        });
        if go {
            self.bot_said = None;
            let token = std::mem::take(&mut self.token);
            let (home, mut config) = (desk.home.clone(), desk.config.clone());
            self.connecting.start(app, move || {
                let bot = set_up_bot(&home, &token)?;
                config.set_bot(Some(&token), Some(&bot))?;
                config.bot_sealed.map(|sealed| (sealed, bot)).ok_or_else(|| "Windows couldn't protect that. Try again.".to_owned())
            });
        }
    }
}

//! The apps that start when the person signs in, with the same switches as Task Manager's.

use std::sync::Arc;

use egui::Ui;
use soltex_tools::{StartupApp, StartupApps};
use soltex_ui::{Button, Row, Tone, hint, icon, section};

use crate::app::App;
use crate::system;

#[derive(Default)]
pub struct StartupTab {
    apps: StartupApps,
    list: Vec<StartupApp>,
}

impl StartupTab {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, opened: bool) {
        if opened {
            self.list = self.apps.list();
        }
        ui.add_space(8.0);
        let on = self.list.iter().filter(|app| app.enabled).count();
        let text = match (on, self.list.len()) {
            (_, 0) => "No apps start when you sign in.".to_owned(),
            (0, _) => "All of these are turned off.".to_owned(),
            (1, _) => "1 app starts when you sign in.".to_owned(),
            (on, _) => format!("{on} apps start when you sign in. Fewer make signing in faster."),
        };
        hint(ui, &text);
        let mut asked = None;
        for (everyone, title) in [(false, "Only for you"), (true, "For every user")] {
            let group: Vec<(usize, &StartupApp)> = self.list.iter().enumerate().filter(|(_, app)| app.can_change() != everyone).collect();
            if group.is_empty() {
                continue;
            }
            section(ui, title, "");
            if everyone {
                Row::new("Windows asks for an administrator to change these").show(ui, |ui| {
                    let open = Button::new("Open Windows Settings").name("Open startup apps in Windows Settings").show(ui);
                    if open.clicked() && !system::open("ms-settings:startupapps") {
                        app.show(Tone::Warn, super::STARTUP, "Windows Settings could not be opened.");
                    }
                });
            }
            let last = group.len() - 1;
            for (place, (index, entry)) in group.into_iter().enumerate() {
                let row = Row::new(&entry.name).icon(icon::APP).hint(short(&entry.command)).anchor(&entry.command);
                let row = if place == last { row.last() } else { row };
                let mut enabled = entry.enabled;
                if ui.add_enabled_ui(!everyone, |ui| row.switch(ui, &mut enabled)).inner {
                    asked = Some((index, enabled));
                }
            }
        }
        if let Some((index, enabled)) = asked {
            if let Err(problem) = self.apps.set_enabled(&self.list[index], enabled) {
                app.show(Tone::Warn, super::STARTUP, format!("{}: {problem}", self.list[index].name));
            }
            self.list = self.apps.list();
        }
    }
}

/// The program's file name: whole command lines are long and look alike.
fn short(command: &str) -> &str {
    let path = command.trim();
    let path = path.strip_prefix('"').map_or(path, |rest| rest.split('"').next().unwrap_or(rest));
    let end = path.to_ascii_lowercase().find(".exe").map_or(path.len(), |at| at + 4);
    let path = path.get(..end).unwrap_or(path);
    path.rsplit('\\').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::short;

    #[test]
    fn the_program_is_found_in_a_command_line() {
        assert_eq!(short(r#""C:\Program Files\Some App\app.exe" --hidden --flag="C:\x""#), "app.exe");
        assert_eq!(short(r"C:\Program Files\Some App\App.EXE /background"), "App.EXE");
        assert_eq!(short(r"C:\Start Menu\Startup\Notes.lnk"), "Notes.lnk");
        assert_eq!(short(""), "");
    }
}

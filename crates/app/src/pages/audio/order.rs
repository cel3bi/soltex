//! A list of outputs in the order they are preferred.

use egui::Ui;
use soltex_ui::{Row, icon, icon_button, select};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Yes,
    No,
    /// Not even when it is the only one.
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub used: Use,
}

/// Draws the list. Returns true when something was moved or changed.
pub fn list(ui: &mut Ui, lines: &mut [Line]) -> bool {
    let choices = [(Use::Yes, "Use".to_owned()), (Use::No, "Don't use".to_owned()), (Use::Never, "Never use".to_owned())];
    let mut swap = None;
    let mut changed = false;
    let last = lines.len().saturating_sub(1);
    for (index, line) in lines.iter_mut().enumerate() {
        let hint = if line.connected { "" } else { "Not connected" };
        let row = Row::new(&line.name).anchor(&line.id).hint(hint);
        let row = if index == last { row.last() } else { row };
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.add_enabled_ui(index < last, |ui| {
                if icon_button(ui, icon::CHEVRON_DOWN, &format!("Move {} down", line.name)).clicked() {
                    swap = Some((index, index + 1));
                }
            });
            ui.add_enabled_ui(index > 0, |ui| {
                if icon_button(ui, icon::CHEVRON_UP, &format!("Move {} up", line.name)).clicked() {
                    swap = Some((index - 1, index));
                }
            });
            changed |= select(ui, &format!("Use {}", line.name), &mut line.used, &choices, 112.0).changed();
        });
    }
    if let Some((above, below)) = swap {
        lines.swap(above, below);
        changed = true;
    }
    changed
}

//! The Cooling page with made-up coolers. No test opens a device or installs the helper.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use egui::accesskit::Role;
use egui::{Key, vec2};
use egui_kittest::kittest::Queryable;
use soltex_cooling::{
    CoolingPreset, CoolingProblem, CoolingSettings, CoolingSnapshot, CoolingTarget, HelperSetup, HelperState, ProblemSeverity,
};

use crate::app::App;
use crate::hub::lock;
use crate::settings::{COOLING, Destination};
use crate::shell_tests::{Window, still, window};

/// Counts instead of installing.
#[derive(Default)]
struct Setup {
    installs: AtomicU32,
    refusal: Mutex<Option<&'static str>>,
}

impl HelperSetup for Setup {
    fn available(&self) -> bool {
        true
    }
    fn install(&self) -> Result<(), String> {
        self.installs.fetch_add(1, Ordering::Relaxed);
        lock(&self.refusal).map_or(Ok(()), |problem| Err(problem.to_owned()))
    }
    fn remove(&self) -> Result<(), String> {
        Ok(())
    }
}

fn open(size: egui::Vec2, settings: CoolingSettings, now: CoolingSnapshot) -> (Window, Arc<Setup>) {
    let setup = Arc::new(Setup::default());
    let helper = Arc::clone(&setup);
    let window = window(size, still(), Some(Destination::Cooling), move |app: &App| {
        app.set(&COOLING, settings);
        app.use_cooling_helper(helper);
        lock(&app.made_up).cooling = now;
    });
    (window, setup)
}

fn both() -> (CoolingSettings, CoolingSnapshot) {
    let settings = CoolingSettings { control_kraken: true, ..CoolingSettings::default() };
    let now = soltex_cooling::page::preview(&settings);
    (settings, now)
}

#[test]
fn a_preset_changes_every_curve_and_a_dragged_point_makes_it_custom() {
    let (settings, now) = both();
    let (mut window, _) = open(vec2(1120.0, 1500.0), settings, now);
    window.shot("page-cooling");
    let quiet = window.app.settings.get(&COOLING);
    window.click(Role::RadioButton, "Preset: Performance");
    let loud = window.app.settings.get(&COOLING);
    assert_eq!(loud.preset, CoolingPreset::Performance);
    assert!(CoolingTarget::ALL.iter().all(|target| loud.curve_for(*target) != quiet.curve_for(*target)));

    window.click(Role::RadioButton, "Curve: Case fans");
    let curve = window.view.get_by_role_and_label(Role::Group, "Case fans curve");
    curve.focus();
    window.view.run_steps(2);
    assert_eq!(window.app.settings.get(&COOLING), loud, "looking at a curve changes nothing");
    window.keys(&[Key::ArrowUp]);
    let custom = window.app.settings.get(&COOLING);
    assert_eq!(custom.preset, CoolingPreset::Custom);
    assert_eq!(custom.curve_for(CoolingTarget::CaseFans).points[0].duty, loud.curve_for(CoolingTarget::CaseFans).points[0].duty + 1);
    assert_eq!(custom.curve_for(CoolingTarget::Pump), loud.curve_for(CoolingTarget::Pump));
    window.shot("page-cooling-custom");
    window.click(Role::Button, "Put every curve back to the Quiet preset");
    assert_eq!(window.app.settings.get(&COOLING), quiet);
}

#[test]
fn motherboard_control_installs_the_helper_first() {
    let (settings, mut now) = both();
    now.board = soltex_cooling::BoardView::default();
    let (mut window, setup) = open(vec2(1120.0, 900.0), settings, now);
    *lock(&setup.refusal) = Some("Windows didn't get permission, so nothing changed.");
    window.click(Role::Switch, "Control motherboard fans");
    window.until("the refusal", |w| !w.app.events().is_empty());
    assert!(!window.app.settings.get(&COOLING).control_board_fans);

    *lock(&setup.refusal) = None;
    window.click(Role::Switch, "Control motherboard fans");
    window.until("the helper", |w| w.app.settings.get(&COOLING).control_board_fans);
    assert_eq!(setup.installs.load(Ordering::Relaxed), 2);
}

#[test]
fn removing_the_helper_turns_its_control_off() {
    let (mut settings, _) = both();
    settings.control_board_fans = true;
    let now = soltex_cooling::page::preview(&settings);
    assert_eq!(now.board.state, HelperState::Running);
    let (mut window, _) = open(vec2(460.0, 1700.0), settings, now);
    window.shot("page-cooling-narrow");
    window.click(Role::Button, "Remove the cooling helper");
    window.until("the removal", |w| !w.app.settings.get(&COOLING).control_board_fans);
}

#[test]
fn a_pc_without_these_coolers_says_so_and_offers_no_switch() {
    let now = CoolingSnapshot {
        searched: true,
        problems: vec![CoolingProblem {
            severity: ProblemSeverity::Critical,
            message: "The pump stopped. Shut the PC down and check the cooler.".into(),
        }],
        ..CoolingSnapshot::default()
    };
    let (mut window, _) = open(vec2(1120.0, 900.0), CoolingSettings::default(), now);
    window.shot("page-cooling-none");
    assert!(!window.has(Role::Switch, "Control pump and radiator fans") && !window.has(Role::Switch, "Control case fans"));
    assert!(window.view.query_by_label_contains("The pump stopped").is_some());
}

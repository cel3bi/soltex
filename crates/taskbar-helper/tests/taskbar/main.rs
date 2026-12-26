//! The helper end to end, against a program with two stand-ins for taskbars, never Explorer: loaded the way the app loads
//! it, and checked by the brushes and values the XAML elements then really have.
//!
//! `SOLTEX_TASKBAR_HELPER` runs the same checks with another build of the DLL. `SOLTEX_TASKBAR_EARLIER_HELPER` names an
//! earlier build for the check of the two together in one process.
#![cfg(windows)]

mod host;
mod process;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use process::{Host, ROLE};
use soltex_taskbar::TaskbarLookKind::{self, Acrylic, Blur, Clear, Opaque};
use soltex_taskbar::catalog::StyleRule;
use soltex_taskbar::helper::{Confirmed, Helper};
use soltex_taskbar::states::Drawn;
use soltex_win::registry::{self, Hive, Value};

const OWN: &str = "fill=#FF202020 stroke=#FF404040";
const GREEN: &str = "fill=#FF00AA00 stroke=#FF404040";
const RED: &str = "fill=#80FF0000 stroke=#FF404040";
const BLUE: &str = "fill=#FF0000FF stroke=#00000000";
const PLAIN: &str = "inside=o:1.00,v:0,w:40 outside=o:1.00,v:0,w:40 templated=r:3";
const STACK_PANEL: &str = "Windows.UI.Xaml.Controls.StackPanel";
const BORDER: &str = "Windows.UI.Xaml.Controls.Border";

/// Not a test: what the copies of this program do that the tests start.
#[test]
#[ignore = "only for the processes the other tests start"]
fn stand_in() {
    match std::env::var(ROLE).as_deref() {
        Ok("explorer") => host::run(),
        Ok("app") => drop(std::io::stdin().read_line(&mut String::new())),
        _ => {}
    }
}

fn drawn(kind: TaskbarLookKind, color: u32, line: bool) -> Drawn {
    Drawn { kind, color, line }
}

fn green() -> Drawn {
    drawn(Opaque, 0xFF00_AA00, true)
}

fn dll() -> PathBuf {
    if let Some(path) = std::env::var_os("SOLTEX_TASKBAR_HELPER") {
        return path.into();
    }
    // Cargo builds it with this test, in a folder that depends on its version: next to the program, in one beside it, or
    // further up. Of several, the last one built is the one.
    let program = std::env::current_exe().unwrap();
    let in_folder = |folder: &Path| {
        let beside = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path().join("out"));
        std::iter::once(folder.to_owned())
            .chain(beside)
            .map(|folder| folder.join("SoltexTaskbar.dll"))
            .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
            .max()
    };
    program.ancestors().skip(1).take(6).find_map(in_folder).expect("the DLL is built with this test").1
}

fn helper_of(host: &Host, dll: &Path) -> Helper {
    let event = format!(r"Local\SoltexTests-{}", host.name);
    let mut helper = Helper::new(&host.key, &event, &host.folder, Some(&host.folder.join("helper.log")), Some(dll));
    helper.options = format!("|taskbarClasses={}", host::CLASSES);
    helper
}

fn pause(time: Duration) -> bool {
    std::thread::sleep(time);
    true
}

/// Writes the settings, has the helper read them and waits for its report.
fn apply(host: &Host, helper: &mut Helper, look: Drawn, rules: &[StyleRule], own: &[(isize, Drawn)]) -> Confirmed {
    helper.write(look, rules, own).unwrap();
    if helper.is_loaded(host.id) {
        helper.signal(host.id);
    } else {
        helper.load(host.id, host.thread, &pause).unwrap_or_else(|error| panic!("{error:?}\n{}", host.log()));
    }
    helper.confirm(look != Drawn::WINDOWS, &pause).unwrap()
}

/// The same, and checks both taskbars.
fn show(host: &mut Host, helper: &mut Helper, look: Drawn, own: &[(isize, Drawn)], first: &str, second: &str) {
    assert_eq!(apply(host, helper, look, &[], own), Confirmed::default(), "{look:?}\n{}", host.log());
    let seen = (host.ask("fill 1"), host.ask("fill 2"));
    assert_eq!((seen.0.as_str(), seen.1.as_str()), (first, second), "{look:?} {own:?}\n{}", host.log());
}

fn style(host: &mut Host, helper: &mut Helper, rules: &[StyleRule], expected: &str) {
    assert_eq!(apply(host, helper, Drawn::WINDOWS, rules, &[]), Confirmed::default(), "{rules:?}\n{}", host.log());
    for island in 1..=2 {
        assert_eq!(host.ask(&format!("probe {island}")), expected, "{rules:?}\n{}", host.log());
    }
}

/// A stand-in for the app, which runs until it is ended.
fn start_app() -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "stand_in", "--ignored"])
        .env(ROLE, "app")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

fn mapped(helper: &Helper) -> u32 {
    helper.status().and_then(|status| status.mapped).unwrap_or(u32::MAX)
}

fn assert_no_failure(host: &Host) {
    assert!(!host.log().contains("hr=0x8") && !host.log().contains("fault:"), "{}", host.log());
}

#[test]
fn every_look_and_back() {
    let Some(mut host) = Host::start("looks") else { return };
    let host = &mut host;
    let helper = &mut helper_of(host, &dll());
    assert_eq!(host.ask("fill 1"), OWN);
    let both = |host: &mut Host, helper: &mut Helper, look, seen: &str| show(host, helper, look, &[], seen, seen);

    both(host, helper, drawn(Clear, 0, true), "fill=#00000000 stroke=#FF404040");
    let status = helper.status().unwrap();
    assert_eq!((status.targets, status.applied, status.result), (4, 4, 0));
    both(host, helper, drawn(Opaque, 0x40CC_3300, false), "fill=#FFCC3300 stroke=#00000000");
    both(host, helper, drawn(Clear, 0x8000_0000, true), "fill=#80000000 stroke=#FF404040");
    // While acrylic cannot be drawn, its colour shows.
    both(
        host,
        helper,
        drawn(Acrylic, 0x8033_6699, true),
        "fill=acrylic:source=0,tint=#FF336699,opacity=0.502,fallback=#FF336699 stroke=#FF404040",
    );
    // The blurred look has no colour to choose, so a colour left from another look must not show.
    let light =
        registry::read_u32(Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme");
    let theme = if light.unwrap_or(0) != 0 { "#FFF3F3F3" } else { "#FF202020" };
    both(
        host,
        helper,
        drawn(Blur, 0x00C4_2B5C, true),
        &format!("fill=acrylic:source=0,tint=#FFC42B5C,opacity=0.000,fallback={theme} stroke=#FF404040"),
    );
    both(host, helper, Drawn::WINDOWS, OWN);
    both(host, helper, green(), GREEN);
    both(host, helper, Drawn::WINDOWS, OWN);
    assert_no_failure(host);
}

#[test]
fn style_rules_and_back() {
    let Some(mut host) = Host::start("rules") else { return };
    let host = &mut host;
    let helper = &mut helper_of(host, &dll());
    host.wait_for("probe 1", PLAIN); // once the template is applied
    host.wait_for("probe 2", PLAIN);

    let rules = [
        StyleRule::new(STACK_PANEL, BORDER, "", "UIElement.Opacity", "0.5"), // only the Border in the StackPanel
        StyleRule::new("", "", "Outside", "FrameworkElement.Width", "12"),
        StyleRule::new("", BORDER, "Inside", "UIElement.Visibility", "Collapsed"),
    ];
    style(host, helper, &rules, "inside=o:0.50,v:1,w:40 outside=o:1.00,v:0,w:12 templated=r:3");
    let status = helper.status().unwrap();
    assert_eq!((status.styled, status.style_applied, status.style_result), (6, 6, 0));

    // A value bound to the template's owner comes back.
    let corner = StyleRule::new("Windows.UI.Xaml.Controls.ContentControl", BORDER, "TemplatedBorder", "Border.CornerRadius", "0");
    style(host, helper, &[corner], "inside=o:1.00,v:0,w:40 outside=o:1.00,v:0,w:40 templated=r:0");

    // The old values come back before new rules change them.
    let two = [
        StyleRule::new("", "", "Outside", "FrameworkElement.Width", "20"),
        StyleRule::new(STACK_PANEL, BORDER, "", "UIElement.Opacity", "0.5"),
    ];
    let applied = "inside=o:0.50,v:0,w:40 outside=o:1.00,v:0,w:20 templated=r:3";
    style(host, helper, &two, applied);
    assert!(!host.log().contains("restore style hr"), "{}", host.log());

    // The same rules again, as with every change of the look, stay in place without another walk of the tree.
    let replaced = |host: &Host| host.log().matches("rules replaced").count();
    let before = replaced(host);
    style(host, helper, &two, applied);
    style(host, helper, &two, applied);
    assert_eq!(replaced(host), before);
    style(host, helper, &[], PLAIN);
    assert_eq!(helper.status().unwrap().styled, 0);
    assert_no_failure(host);

    // A property this version of Windows does not have is reported and changes nothing.
    let problem = apply(host, helper, Drawn::WINDOWS, &[StyleRule::new("", "", "Inside", "Nope.Missing", "1")], &[]);
    assert!(problem.details.is_some_and(|text| text.contains("could not be applied")));
    assert_eq!(host.ask("probe 1"), PLAIN);
}

#[test]
fn a_look_for_each_taskbar() {
    let Some(mut host) = Host::start("each") else { return };
    let host = &mut host;
    let helper = &mut helper_of(host, &dll());
    let red = (host.windows[0], drawn(Clear, 0x80FF_0000, true));
    let blue = (host.windows[1], drawn(Opaque, 0x4000_00FF, false));

    show(host, helper, green(), &[red, blue], RED, BLUE);
    assert_eq!(mapped(helper), 4);
    assert!(host.log().contains("in the island of window"), "{}", host.log());
    // A background that leaves the tree and comes back still follows its taskbar.
    assert_eq!((host.ask("detach 1 BackgroundHost"), host.ask("attach 1 BackgroundHost")), ("detached".into(), "attached".into()));
    show(host, helper, green(), &[red, blue], RED, BLUE);
    assert_eq!(mapped(helper), 4);
    // Without a look of its own, a taskbar shows the common one.
    show(host, helper, green(), &[blue], GREEN, BLUE);
    assert_eq!(mapped(helper), 2);
    show(host, helper, green(), &[], GREEN, GREEN);
    assert_eq!(mapped(helper), 0);

    // Taskbars of the same size: once they were told apart, and from the start.
    show(host, helper, green(), &[red, blue], RED, BLUE);
    host.ask("resize 2 1200 48");
    host.wait_for("size 2", "1200x48");
    show(host, helper, drawn(Opaque, 0xFF00_8800, true), &[red, blue], RED, BLUE);
    show(host, helper, green(), &[], GREEN, GREEN);
    show(host, helper, green(), &[red, blue], RED, BLUE);
    assert_eq!(mapped(helper), 4);

    // Entries that make no sense are skipped.
    helper.write(green(), &[], &[]).unwrap();
    let entries = [
        "hwnd=abc;look=1;color=0;line=1".to_owned(),
        format!("hwnd={};look=9;color=0;line=1", red.0),
        format!("hwnd={};look=1;color=0", red.0),
        "garbage".to_owned(),
        format!("hwnd={};look=2;color=4278190335;line=0;later=1", blue.0),
    ];
    registry::write(Hive::CurrentUser, &host.key, "Taskbars", &Value::Multi(entries.to_vec())).unwrap();
    helper.signal(host.id);
    assert_eq!(helper.confirm(true, &pause).unwrap(), Confirmed::default());
    assert_eq!((host.ask("fill 1").as_str(), host.ask("fill 2").as_str(), mapped(helper)), (GREEN, BLUE, 2));

    show(host, helper, Drawn::WINDOWS, &[], OWN, OWN);
    assert_no_failure(host);
}

#[test]
fn taskbars_told_apart_by_size() {
    let Some(mut host) = Host::start("size") else { return };
    let host = &mut host;
    let helper = &mut helper_of(host, &dll());
    helper.options += "|match=size";
    let red = (host.windows[0], drawn(Clear, 0x80FF_0000, true));
    let blue = (host.windows[1], drawn(Opaque, 0x4000_00FF, false));

    show(host, helper, green(), &[red, blue], RED, BLUE);
    assert!(!host.log().contains("in the island of window"), "{}", host.log());
    // They stay apart when they become the same size.
    host.ask("resize 2 1200 48");
    host.wait_for("size 2", "1200x48");
    show(host, helper, drawn(Opaque, 0xFF00_8800, true), &[red, blue], RED, BLUE);
    // But they cannot be told apart afresh.
    show(host, helper, green(), &[], GREEN, GREEN);
    show(host, helper, green(), &[red, blue], GREEN, GREEN);
    assert_eq!(mapped(helper), 0);
    host.ask("resize 2 800 48");
    host.wait_for("size 2", "800x48");
    show(host, helper, green(), &[red, blue], RED, BLUE);
    show(host, helper, Drawn::WINDOWS, &[], OWN, OWN);
    assert_no_failure(host);
}

#[test]
fn rests_when_its_app_ends() {
    let Some(mut host) = Host::start("rest") else { return };
    let host = &mut host;
    let mut app = start_app();
    let rest = "fill=#FF336699 stroke=#00000000";
    let own = [(host.windows[0], drawn(Clear, 0x80FF_0000, true)), (host.windows[1], drawn(Opaque, 0x4000_00FF, false))];
    let owned = &mut helper_of(host, &dll()).owned_by(app.id());
    let helper = &mut helper_of(host, &dll());
    (owned.resting, helper.resting) = (drawn(Opaque, 0xFF33_6699, false), drawn(Opaque, 0xFF33_6699, false));

    show(host, owned, green(), &own, RED, BLUE);
    assert!(!owned.status().unwrap().resting);
    app.kill().unwrap();
    app.wait().unwrap();
    host.wait_for("fill 1", rest);
    host.wait_for("fill 2", rest);
    let status = owned.status().unwrap();
    assert_eq!((status.resting, status.mapped), (true, Some(0)));

    // An app that runs takes over again.
    show(host, helper, green(), &own, RED, BLUE);
    assert!(!helper.status().unwrap().resting);

    // The app's number with another start time belongs to another program.
    helper.write(green(), &[], &own).unwrap();
    registry::write(Hive::CurrentUser, &host.key, "OwnerStart", &Value::Qword(12_345)).unwrap();
    helper.signal(host.id);
    host.wait_for("fill 1", rest);
    host.wait_for("fill 2", rest);

    show(host, helper, Drawn::WINDOWS, &[], OWN, OWN);
    assert_no_failure(host);
}

#[test]
fn keeps_up_with_what_windows_changes() {
    let Some(mut host) = Host::start("changes") else { return };
    let host = &mut host;
    let helper = &mut helper_of(host, &dll());
    host.wait_for("probe 1", PLAIN);
    show(host, helper, green(), &[], GREEN, GREEN);
    let tells_windows = helper.status().unwrap().windows.is_some();

    // A new background, as for a display that was plugged in, gets the look, and its own brush back.
    host.ask("rebuild 1");
    host.wait_for("fill 1", GREEN);
    show(host, helper, Drawn::WINDOWS, &[], OWN, OWN);
    // One that was away while the look was cleared.
    show(host, helper, green(), &[], GREEN, GREEN);
    host.ask("detach 1 BackgroundHost");
    apply(host, helper, Drawn::WINDOWS, &[], &[]);
    host.ask("attach 1 BackgroundHost");
    host.wait_for("fill 1", OWN);

    // Windows gives the background another brush of its own while a look is on: that one comes back.
    show(host, helper, green(), &[], GREEN, GREEN);
    host.ask("refill 1 #FFF3F3F3");
    show(host, helper, green(), &[], GREEN, GREEN);
    show(host, helper, Drawn::WINDOWS, &[], "fill=#FFF3F3F3 stroke=#FF404040", OWN);

    // A styled element that leaves with its parents and comes back keeps its value, and gets its own back later.
    let rule = [StyleRule::new(STACK_PANEL, BORDER, "", "UIElement.Opacity", "0.5")];
    let styled = "inside=o:0.50,v:0,w:40 outside=o:1.00,v:0,w:40 templated=r:3";
    style(host, helper, &rule, styled);
    host.ask("detach 1 StyleHost");
    host.ask("attach 1 StyleHost");
    std::thread::sleep(Duration::from_millis(300));
    style(host, helper, &rule, styled);
    assert_eq!(helper.status().unwrap().styled, 2);
    // The rules go while it is away: it comes back as it was.
    host.ask("detach 1 StyleHost");
    apply(host, helper, Drawn::WINDOWS, &[], &[]);
    host.ask("attach 1 StyleHost");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(host.ask("probe 1"), PLAIN);
    assert_no_failure(host);
    assert!(tells_windows);
}

/// Explorer keeps an earlier build of the helper until it restarts. It follows the app too, so when that ends both show
/// the resting look; still, Windows' own look comes back.
#[test]
#[ignore = "needs an earlier build of the DLL in SOLTEX_TASKBAR_EARLIER_HELPER"]
fn takes_over_from_an_earlier_helper() {
    let Some(earlier) = std::env::var_os("SOLTEX_TASKBAR_EARLIER_HELPER").map(PathBuf::from) else { return };
    let Some(mut host) = Host::start("earlier") else { return };
    let host = &mut host;
    let mut app = start_app();
    let old = &mut helper_of(host, &earlier);
    let new = &mut helper_of(host, &dll()).owned_by(app.id());
    new.resting = drawn(Opaque, 0xFF33_6699, false);
    let rest = "fill=#FF336699 stroke=#00000000";
    let rule = [StyleRule::new(STACK_PANEL, BORDER, "", "UIElement.Opacity", "0.5")];
    host.wait_for("probe 1", PLAIN);

    assert_eq!(apply(host, old, drawn(Opaque, 0xFFCC_3300, true), &rule, &[]), Confirmed::default());
    assert_eq!(host.ask("fill 1"), "fill=#FFCC3300 stroke=#FF404040");
    assert_ne!(host.ask("probe 1"), PLAIN);
    assert!(new.others_loaded(host.id));
    new.retire_others(host.id, &pause).unwrap();
    assert_eq!((host.ask("fill 1").as_str(), host.ask("probe 1").as_str()), (OWN, PLAIN));

    show(host, new, green(), &[], GREEN, GREEN);
    host.ask("rebuild 1");
    host.wait_for("fill 1", GREEN);
    show(host, new, Drawn::WINDOWS, &[], OWN, OWN);
    app.kill().unwrap();
    app.wait().unwrap();
    host.wait_for("fill 1", rest);
    host.wait_for("fill 2", rest);
    std::thread::sleep(Duration::from_millis(500));

    let next = &mut helper_of(host, &dll());
    show(host, next, Drawn::WINDOWS, &[], OWN, OWN);
    show(host, next, green(), &[], GREEN, GREEN);
    host.ask("rebuild 2");
    host.wait_for("fill 2", GREEN);
    show(host, next, Drawn::WINDOWS, &[], OWN, OWN);
    // The earlier one was not told that the first taskbar's old rectangles are gone, and fails on those.
    assert!(!host.log().contains("fault:"), "{}", host.log());
}

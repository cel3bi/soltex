//! Soltex: make Windows yours.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod args;
mod crash;
mod dialogs;
mod hub;
mod icons;
mod instance;
mod job;
mod menu;
mod pages;
mod search;
mod settings;
mod shell;
#[cfg(test)]
mod shell_tests;
mod shortcuts;
mod startup;
mod system;
mod tray;
mod vigil;
mod window;

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use crate::app::App;
use crate::hub::{Event, Hub};
use crate::instance::Instance;
use crate::settings::{Destination, TRAY_NOTICE_SHOWN};
use crate::tray::Tray;
use crate::window::Closed;

fn main() -> ExitCode {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments == [args::LOCK] {
        arguments = vec![soltex_vigil::VIGIL_ARGUMENT.to_owned(), args::LOCK.to_owned()];
    }
    if soltex_vigil::is_lock_request(&arguments) {
        let code = soltex_vigil::run_lock(&arguments);
        // Without a PIN nothing was locked: Vigil's page is where to choose one.
        let page = args::Options { vigil: true, ..args::Options::default() };
        return if code == soltex_vigil::NEEDS_SETUP { open(&page) } else { ExitCode::from(code as u8) };
    }
    if soltex_customize::is_system_request(&arguments) {
        return ExitCode::from(soltex_customize::run_system_request(&arguments) as u8);
    }
    if let Some((mode, rest)) = arguments.split_first()
        && mode == args::AUDIO_HOST
    {
        return ExitCode::from(soltex_engine::host::run_audio_host(rest) as u8);
    }
    let options = match args::Options::parse(arguments) {
        Ok(options) => options,
        Err(problem) => {
            crash::message(&problem, true);
            return ExitCode::from(2);
        }
    };
    open(&options)
}

fn open(options: &args::Options) -> ExitCode {
    match start(options) {
        Ok(code) => code,
        Err(problem) => {
            crash::message(&format!("Soltex could not start: {problem}"), true);
            ExitCode::FAILURE
        }
    }
}

/// Lets the running copy come to the front: this process was just started by the person, so it has that right.
fn let_running_copy_in_front() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

fn start(options: &args::Options) -> Result<ExitCode, String> {
    let name = instance::name(options.profile.as_deref()).map_err(|error| error.to_string())?;
    if options.quit {
        // Setup runs this too, often silently: no window and no message, only the exit code.
        let_running_copy_in_front();
        return Ok(ExitCode::from(instance::quit_running_copy(&name, instance::QUIT_TIMEOUT) as u8));
    }

    let hub = Arc::new(Hub::new().map_err(|error| error.to_string())?);
    let inbox = Arc::clone(&hub);
    let running = Instance::acquire(&name, move |command| command_from_later_launch(&inbox, command)).map_err(|error| error.to_string())?;
    let Some(running) = running else {
        let_running_copy_in_front();
        let command = match options {
            args::Options { audio: true, .. } => instance::AUDIO,
            args::Options { vigil: true, .. } => instance::VIGIL,
            _ => instance::SHOW,
        };
        if !instance::send(&name, command, Duration::from_secs(3)) {
            crash::message(
                "The running copy of Soltex did not respond. Use its icon in the notification area to reopen or quit it.",
                false,
            );
        }
        return Ok(ExitCode::SUCCESS);
    };

    let data =
        options.profile.clone().or_else(soltex_win::paths::soltex_data).ok_or("Windows did not say where your app data folder is.")?;
    let app = Arc::new(App::new(Arc::clone(&hub), data, options.profile.is_some()));
    crash::install(app.crash_folder());
    app.start();
    if options.tray && app.settings.get(&settings::START_AUDIO) {
        app.start_channels();
    }
    app.welcome();
    let menu = Arc::clone(&app);
    let tray = Tray::start(Arc::clone(&hub), move || menu::items(&menu));
    if let Some(tray) = &tray {
        app.use_notifications(tray.speaker());
    }

    let first = match options {
        args::Options { audio: true, .. } => Some((Destination::Audio, None)),
        args::Options { vigil: true, .. } => Some((Destination::Vigil, None)),
        _ => None,
    };
    // With no tray icon a hidden start would leave nothing to click.
    let hidden = options.tray && tray.is_some();
    run(&app, tray.as_ref(), first, !hidden)?;
    app.stop();
    drop(tray);
    drop(running);
    Ok(ExitCode::SUCCESS)
}

fn run(app: &Arc<App>, tray: Option<&Tray>, first: Option<(Destination, Option<String>)>, show: bool) -> Result<(), String> {
    let mut open = show.then_some(first);
    loop {
        if let Some(page) = open.take() {
            if window::run(app, page)? == Closed::ToQuit {
                return Ok(());
            }
            let Some(tray) = tray else { return Ok(()) };
            if !app.settings.get(&TRAY_NOTICE_SHOWN) {
                tray.say("Soltex is still running", "Your settings stay active. Use this icon to open Soltex again or quit it.");
                app.settings.set_quietly(&TRAY_NOTICE_SHOWN, true);
            }
        }
        match app.hub.wait() {
            Event::Show => open = Some(None),
            Event::Go(page, anchor) => open = Some(Some((page, anchor))),
            Event::Quit(answer) => {
                let goes = app.may_quit(answer.is_some());
                if let Some(answer) = answer {
                    let _ = answer.send(goes);
                }
                if goes {
                    return Ok(());
                }
                // It has a question to ask.
                open = Some(None);
            }
            Event::SystemLook => app.follow_look(),
            Event::Refresh => {}
        }
    }
}

/// Runs on the instance thread. For Quit, returns whether quitting goes ahead.
fn command_from_later_launch(hub: &Hub, command: u8) -> bool {
    match command {
        instance::QUIT => {
            let (answer, decided) = mpsc::channel();
            hub.send(Event::Quit(Some(answer)));
            // No answer means the app is already on its way out.
            decided.recv_timeout(instance::QUIT_TIMEOUT).unwrap_or(true)
        }
        instance::AUDIO => {
            hub.send(Event::Go(Destination::Audio, None));
            true
        }
        instance::VIGIL => {
            hub.send(Event::Go(Destination::Vigil, None));
            true
        }
        instance::SHOW => {
            hub.send(Event::Show);
            true
        }
        _ => false,
    }
}

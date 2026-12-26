//! Install and removal, run as administrator by Soltex and by its uninstaller.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::files::{EXECUTABLE, Files, NOTICES, remove_tree};
use crate::service::{Services, command};

/// Built in, so the installed copy always has the notices it needs.
const NOTICES_TEXT: &str = include_str!("../THIRD-PARTY-NOTICES.txt");

/// Copies the helper at `source` under Program Files, registers it as a service that starts with Windows, and starts it.
/// One that is installed is replaced and keeps its settings.
pub fn install(files: &Files, services: &dyn Services, source: &Path, app: &Path) -> Result<(), String> {
    let installed = services.exists()?;
    if installed {
        services.stop()?;
    }
    let result = put_in_place(files, services, source, app);
    if result.is_err() && installed {
        // The one that was there can go on with its work.
        let _ = services.start();
    }
    result?;
    services.start()?;
    files.log(&format!("Installed for {}.", app.display()));
    Ok(())
}

fn put_in_place(files: &Files, services: &dyn Services, source: &Path, app: &Path) -> Result<(), String> {
    let executable = files.executable();
    let command = command(&executable)?;
    fs::create_dir_all(&files.program).map_err(|error| format!("The helper's folder couldn't be made: {error}"))?;
    let same = matches!((fs::canonicalize(source), fs::canonicalize(&executable)), (Ok(a), Ok(b)) if a == b);
    if !same {
        copy(source, &executable).map_err(|error| format!("The helper couldn't be copied: {error}"))?;
        soltex_win::files::write_atomic(&files.program.join(NOTICES), NOTICES_TEXT.as_bytes())
            .map_err(|error| format!("The helper couldn't be copied: {error}"))?;
    }
    files.protect_data().map_err(|error| format!("The helper's settings folder couldn't be protected: {error}"))?;
    files.save_install(app).map_err(|error| format!("The helper's settings couldn't be saved: {error}"))?;
    services.register(&command)
}

/// Puts a whole copy in place at once. A service that has just stopped keeps its file for a moment longer.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let new = to.with_extension("new");
    fs::copy(from, &new)?;
    let mut tries = 0;
    loop {
        match soltex_win::files::replace(&new, to) {
            Err(_) if tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(error) => {
                let _ = fs::remove_file(&new);
                return Err(error);
            }
            Ok(()) => return Ok(()),
        }
    }
}

/// Stops the service (the BIOS gets the fans back), removes it and deletes its files and settings.
pub fn uninstall(files: &Files, services: &dyn Services) -> Result<(), String> {
    if services.exists()? {
        services.stop()?;
        services.delete()?;
    }
    let result = remove_tree(&files.data).and(remove_tree(&files.program));
    for parent in [&files.program, &files.data].into_iter().filter_map(|folder| folder.parent()) {
        let _ = fs::remove_dir(parent); // only when nothing else is in it
    }
    result.map_err(|error| format!("The helper's files couldn't be deleted: {error}"))
}

/// From inside the running service. Its program file goes when Windows restarts.
pub fn remove_self(files: &Files, services: &dyn Services) {
    if let Err(problem) = services.delete() {
        files.log(&format!("Could not remove the service: {problem}"));
        return;
    }
    let _ = remove_tree(&files.data);
    let _ = remove_tree(&files.program);
}

/// Checks what Soltex handed over: the full path of an existing Soltex.exe.
pub fn is_soltex(app: &Path) -> bool {
    app.is_absolute() && app.is_file() && app.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Soltex.exe"))
}

/// The helper's own name, wherever Soltex keeps it.
pub fn is_helper(source: &Path) -> bool {
    source.file_name().is_some_and(|name| name.eq_ignore_ascii_case(EXECUTABLE))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    use super::*;
    use crate::files::tests::Temporary;

    #[derive(Default)]
    struct FakeServices {
        registered: RefCell<Option<String>>,
        calls: RefCell<Vec<&'static str>>,
        refuses: Cell<Option<&'static str>>,
    }

    impl FakeServices {
        fn call(&self, name: &'static str) -> Result<(), String> {
            self.calls.borrow_mut().push(name);
            if self.refuses.get() == Some(name) { Err(format!("It could not {name}.")) } else { Ok(()) }
        }
    }

    impl Services for FakeServices {
        fn exists(&self) -> Result<bool, String> {
            Ok(self.registered.borrow().is_some())
        }
        fn register(&self, command: &str) -> Result<(), String> {
            self.call("register")?;
            *self.registered.borrow_mut() = Some(command.into());
            Ok(())
        }
        fn start(&self) -> Result<(), String> {
            self.call("start")
        }
        fn stop(&self) -> Result<(), String> {
            self.call("stop")
        }
        fn delete(&self) -> Result<(), String> {
            self.call("delete")?;
            *self.registered.borrow_mut() = None;
            Ok(())
        }
    }

    /// Soltex's folder with the helper in it. The settings folder is left out: protecting it takes an administrator.
    fn package(root: &Path) -> (PathBuf, PathBuf) {
        let folder = root.join("Soltex");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(EXECUTABLE), "new helper").unwrap();
        let app = folder.join("Soltex.exe");
        fs::write(&app, "").unwrap();
        (folder.join(EXECUTABLE), app)
    }

    #[test]
    fn an_installed_helper_is_replaced_and_keeps_its_settings() {
        let Temporary(root, files) = &Temporary::new("install");
        let (source, app) = package(root);
        fs::create_dir_all(&files.program).unwrap();
        fs::write(files.executable(), "old helper").unwrap();
        fs::write(files.data.join("config.json"), "{}").unwrap();
        let services = FakeServices::default();
        *services.registered.borrow_mut() = Some("old".into());
        let result = install(files, &services, &source, &app);
        // Up to here nothing needs an administrator.
        assert_eq!(fs::read_to_string(files.executable()).unwrap(), "new helper");
        assert!(fs::read_to_string(files.program.join(NOTICES)).unwrap().contains("GNU LESSER GENERAL PUBLIC LICENSE"));
        assert!(!files.executable().with_extension("new").exists());
        if result.is_ok() {
            assert_eq!(*services.calls.borrow(), ["stop", "register", "start"]);
            let command = services.registered.borrow().clone().unwrap();
            assert!(command.starts_with('"') && command.ends_with(r#"SoltexCoolingHelper.exe" --service"#));
            assert!(files.soltex_installed());
        } else {
            // An ordinary user: the old service is started again.
            assert_eq!(*services.calls.borrow(), ["stop", "start"]);
        }
    }

    #[test]
    fn a_failed_install_leaves_the_old_helper_running() {
        let Temporary(root, files) = &Temporary::new("failed");
        let (source, app) = package(root);
        let services = FakeServices::default();
        *services.registered.borrow_mut() = Some("old".into());
        fs::remove_file(&source).unwrap();
        let problem = install(files, &services, &source, &app).unwrap_err();
        assert!(problem.starts_with("The helper couldn't be copied: "), "{problem}");
        assert_eq!(*services.calls.borrow(), ["stop", "start"]);
        services.calls.borrow_mut().clear();
        services.refuses.set(Some("stop"));
        assert_eq!(install(files, &services, &source, &app).unwrap_err(), "It could not stop.");
        assert_eq!(*services.calls.borrow(), ["stop"], "a helper that didn't stop is left alone");
    }

    #[test]
    fn uninstalling_stops_the_service_before_anything_is_deleted() {
        let Temporary(root, files) = &Temporary::new("uninstall");
        fs::create_dir_all(&files.program).unwrap();
        fs::write(files.executable(), "helper").unwrap();
        fs::write(files.data.join("config.json"), "{}").unwrap();
        let services = FakeServices::default();
        *services.registered.borrow_mut() = Some("helper".into());
        services.refuses.set(Some("stop"));
        assert!(uninstall(files, &services).is_err() && files.executable().exists());
        services.refuses.set(None);
        services.calls.borrow_mut().clear();
        uninstall(files, &services).unwrap();
        assert_eq!(*services.calls.borrow(), ["stop", "delete"]);
        assert!(!root.join("ProgramData").join("Soltex").exists() && !root.join("Program Files").join("Soltex").exists());
        services.calls.borrow_mut().clear();
        uninstall(files, &services).unwrap(); // nothing is left to remove
        assert!(services.calls.borrow().is_empty());
    }

    #[test]
    fn a_registration_that_stays_keeps_its_files() {
        let Temporary(_, files) = &Temporary::new("self");
        fs::create_dir_all(&files.program).unwrap();
        fs::write(files.executable(), "helper").unwrap();
        let services = FakeServices::default();
        services.refuses.set(Some("delete"));
        remove_self(files, &services);
        assert!(files.executable().exists());
        assert!(fs::read_to_string(files.data.join("helper.log")).unwrap().contains("Could not remove the service: It could not delete."));
        services.refuses.set(None);
        remove_self(files, &services);
        assert!(!files.program.exists() && !files.data.exists());
    }

    #[test]
    fn only_an_existing_soltex_is_accepted() {
        let Temporary(root, _) = &Temporary::new("app");
        let (source, app) = package(root);
        assert!(is_soltex(&app) && is_soltex(&app.with_file_name("SOLTEX.EXE")));
        assert!(!is_soltex(&source) && !is_soltex(Path::new("Soltex.exe")) && !is_soltex(&root.join("Soltex.exe")));
        assert!(is_helper(&source) && !is_helper(&app));
    }
}

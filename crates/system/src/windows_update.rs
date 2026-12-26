//! Asks Windows Update what is waiting. Nothing is downloaded or installed.

use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::UpdateAgent::{IUpdateSession, UpdateSession};
use windows::core::{BSTR, HRESULT, Result};

use crate::com::{Apartment, reason};
use crate::facts::units;
use crate::outcome::Error;

/// The titles of the updates that are neither installed nor hidden. Very slow, as Windows asks its server first: call from
/// a worker thread. It can't be stopped.
pub fn check_for_updates() -> std::result::Result<Vec<String>, Error> {
    let _apartment = Apartment::enter();
    search(true).map_err(|error| Error::Problem(explain(error.code())))
}

/// Offline, Windows answers from what it already knows.
fn search(online: bool) -> Result<Vec<String>> {
    unsafe {
        let session: IUpdateSession = CoCreateInstance(&UpdateSession, None, CLSCTX_ALL)?;
        session.SetClientApplicationID(&BSTR::from("Soltex"))?;
        let searcher = session.CreateUpdateSearcher()?;
        searcher.SetOnline(VARIANT_BOOL::from(online))?;
        let found = searcher.Search(&BSTR::from("IsInstalled=0 and IsHidden=0"))?.Updates()?;
        (0..found.Count()?).map(|index| Ok(String::from_utf16_lossy(&found.get_Item(index)?.Title()?))).collect()
    }
}

fn explain(code: HRESULT) -> String {
    const NOT_THERE: u32 = 0x8004_0154;
    const TURNED_OFF: u32 = 0x8007_0422;
    match code.0 as u32 {
        NOT_THERE => "Windows Update is not available on this PC.".into(),
        TURNED_OFF => "Windows Update is turned off on this PC.".into(),
        _ => format!("Could not check for updates: {}", reason(code).unwrap_or("Windows gave no reason.".into())),
    }
}

/// "Up to date", or how many there are and the first three by name.
pub fn updates_text(titles: &[String]) -> String {
    if titles.is_empty() {
        return "Up to date".into();
    }
    let names = titles.iter().take(3).map(String::as_str).collect::<Vec<_>>().join(", ");
    format!("{} available: {names}", units(titles.len() as u64, "update"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wording() {
        let titles = |count| (1..=count).map(|i| format!("Update {i}")).collect::<Vec<_>>();
        assert_eq!(updates_text(&titles(0)), "Up to date");
        assert_eq!(updates_text(&titles(1)), "1 update available: Update 1");
        assert_eq!(updates_text(&titles(5)), "5 updates available: Update 1, Update 2, Update 3");
        let explain = |code: u32| explain(HRESULT(code as i32));
        assert_eq!(explain(0x8004_0154), "Windows Update is not available on this PC.");
        assert_eq!(
            explain(0x8024_402C),
            "Could not check for updates: The update service could not be reached. Check your internet connection."
        );
        assert_eq!(explain(0x8024_9999), "Could not check for updates: Windows gave no reason.");
    }

    /// Read by hand: `cargo test -p soltex-system -- --ignored --nocapture real_`
    #[test]
    #[ignore = "asks this PC's Windows Update what it already knows"]
    fn real_updates() {
        let _apartment = Apartment::enter();
        let started = std::time::Instant::now();
        let found = search(false).unwrap();
        println!("{} in {:?}", updates_text(&found), started.elapsed());
    }
}

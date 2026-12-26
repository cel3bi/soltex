//! Microsoft Defender: how it is doing, and the only three things it is ever asked to do.
//!
//! [`Request`] is the whole list. No setting of Defender is written anywhere, so nothing here can turn protection off or
//! make an exception to it.

use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, HRESULT, w};

use crate::com::reason;
use crate::events::{self, DefenderEvent};
use crate::outcome::{Cancel, Error};
use crate::security_center::{self, ChangeNotices, WindowsHealth};
use crate::stamp;
use crate::wmi::{Failure, Patience, Wmi};

const NAMESPACE: &str = r"ROOT\Microsoft\Windows\Defender";
const STATUS_LIMIT: Duration = Duration::from_secs(20);

/// What one look at this PC's protection found.
#[derive(Clone, Debug, PartialEq)]
pub struct Health {
    pub checked: SystemTime,
    /// Windows' verdict on the antivirus, whichever one it is.
    pub windows: WindowsHealth,
    /// `None` when Microsoft Defender didn't answer.
    pub defender: Option<DefenderStatus>,
}

/// What Microsoft Defender says about itself. It answers even while another antivirus is in charge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefenderStatus {
    /// "Normal" while it is the one in charge.
    pub mode: Option<String>,
    pub antivirus: bool,
    pub real_time: bool,
    pub behavior: bool,
    /// `None` when it didn't say.
    pub cloud: Option<bool>,
    pub tamper_protection: bool,
    pub out_of_date: bool,
    pub version: Option<String>,
    pub updated: Option<SystemTime>,
}

impl Health {
    /// Neither Windows nor Defender knew anything.
    #[cfg(test)]
    pub(crate) fn unknown() -> Self {
        Self { checked: SystemTime::now(), windows: WindowsHealth::Unknown, defender: None }
    }

    /// Somebody answered.
    pub fn answered(&self) -> bool {
        self.windows != WindowsHealth::Unknown || self.defender.is_some()
    }

    /// Windows' own verdict counts; Defender's word is only taken when Windows gave none.
    pub fn protected(&self) -> bool {
        match self.windows {
            WindowsHealth::Good => true,
            WindowsHealth::Poor | WindowsHealth::Snoozed | WindowsHealth::NotMonitored => false,
            WindowsHealth::Unknown => self.defender.as_ref().is_some_and(DefenderStatus::in_charge),
        }
    }
}

impl DefenderStatus {
    /// Defender is the antivirus that guards this PC, not a second opinion next to another one.
    pub fn in_charge(&self) -> bool {
        self.antivirus && self.real_time && self.mode.as_ref().is_some_and(|mode| mode.eq_ignore_ascii_case("Normal"))
    }
}

/// Everything Defender can be asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    QuickScan,
    /// A full path of a file or folder.
    Scan(PathBuf),
    Update,
}

impl Request {
    fn limit(&self) -> Duration {
        const MINUTE: u64 = 60;
        Duration::from_secs(match self {
            Self::QuickScan => 60 * MINUTE,
            Self::Scan(_) => 4 * 60 * MINUTE,
            Self::Update => 20 * MINUTE,
        })
    }
}

pub(crate) trait Defender: Send + Sync {
    fn health(&self, cancel: &Cancel) -> Health;
    /// Waits until Defender is done.
    fn run(&self, request: &Request, cancel: &Cancel) -> Result<(), Error>;
    fn events(&self) -> Result<Vec<DefenderEvent>, Error>;
    /// Has `changed` called whenever the state of the protection changes, for as long as the result is kept. `None` when
    /// Windows can't tell.
    fn listen(&self, changed: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn Any>>;
}

/// The one on this PC.
pub(crate) struct ThisDefender;

impl Defender for ThisDefender {
    fn health(&self, cancel: &Cancel) -> Health {
        let windows = security_center::antivirus_health();
        Health { checked: SystemTime::now(), windows, defender: status(cancel).ok() }
    }

    fn run(&self, request: &Request, cancel: &Cancel) -> Result<(), Error> {
        ask(request, cancel).map_err(explain)
    }

    fn events(&self) -> Result<Vec<DefenderEvent>, Error> {
        events::recent()
    }

    fn listen(&self, changed: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn Any>> {
        ChangeNotices::listen(changed).map(|notices| Box::new(notices) as Box<dyn Any>)
    }
}

fn status(cancel: &Cancel) -> Result<DefenderStatus, Failure> {
    let patience = Patience::new(STATUS_LIMIT, cancel);
    let wmi = Wmi::connect(NAMESPACE)?;
    let status = wmi.first("MSFT_MpComputerStatus", &patience)?.ok_or(Failure::TimedOut)?;
    // Sending samples to Microsoft at any level is what Windows Security calls cloud-delivered protection.
    let cloud = wmi.first("MSFT_MpPreference", &patience).ok().flatten().and_then(|preferences| preferences.number(w!("MAPSReporting")));
    let on = |name| status.flag(name).unwrap_or(false);
    Ok(DefenderStatus {
        mode: status.text(w!("AMRunningMode")),
        antivirus: on(w!("AntivirusEnabled")),
        real_time: on(w!("RealTimeProtectionEnabled")),
        behavior: on(w!("BehaviorMonitorEnabled")),
        cloud: cloud.map(|level| level > 0),
        tamper_protection: on(w!("IsTamperProtected")),
        out_of_date: on(w!("DefenderSignaturesOutOfDate")),
        version: status.text(w!("AntivirusSignatureVersion")),
        updated: status.text(w!("AntivirusSignatureLastUpdated")).and_then(|time| stamp::from_wmi(&time)),
    })
}

fn ask(request: &Request, cancel: &Cancel) -> Result<(), Failure> {
    const QUICK: u8 = 1;
    const CUSTOM: u8 = 3;
    let wmi = Wmi::connect(NAMESPACE)?;
    let patience = Patience::new(request.limit(), cancel);
    let kind = |kind: u8| (w!("ScanType"), VARIANT::from(kind));
    let result = match request {
        Request::QuickScan => wmi.call("MSFT_MpScan", "Start", vec![kind(QUICK)], &patience),
        Request::Scan(path) => {
            let path = VARIANT::from(BSTR::from(path.to_string_lossy().as_ref()));
            wmi.call("MSFT_MpScan", "Start", vec![kind(CUSTOM), (w!("ScanPath"), path)], &patience)
        }
        Request::Update => wmi.call("MSFT_MpSignature", "Update", Vec::new(), &patience),
    }?;
    if result == 0 { Ok(()) } else { Err(Failure::Windows(HRESULT(result as i32))) }
}

fn explain(failure: Failure) -> Error {
    let code = match failure {
        Failure::Stopped => return Error::Stopped,
        Failure::TimedOut => return Error::problem("Windows took too long to answer."),
        Failure::Windows(code) => code,
    };
    let known = match code.0 as u32 {
        // The service is off or missing: another antivirus is in charge, or a policy turned Defender off.
        0x8007_06BA | 0x8001_06BA | 0x8007_0422 | 0x8007_0426 | 0x8004_100E | 0x8004_1010 | 0x8004_1013 => {
            "Microsoft Defender isn't running."
        }
        0x8050_8007 => "There isn't enough memory.",
        0x8050_8022 => "Windows needs a restart first.",
        _ => return Error::problem(reason(code).unwrap_or("Windows gave no reason. Windows Security may say more.".into())),
    };
    Error::problem(known)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn healthy() -> DefenderStatus {
        DefenderStatus {
            mode: Some("Normal".into()),
            antivirus: true,
            real_time: true,
            behavior: true,
            cloud: Some(true),
            tamper_protection: true,
            out_of_date: false,
            version: Some("1.449.1.0".into()),
            updated: Some(SystemTime::now() - Duration::from_secs(3 * 3_600)),
        }
    }

    pub(crate) fn health(windows: WindowsHealth, defender: Option<DefenderStatus>) -> Health {
        Health { checked: SystemTime::now(), windows, defender }
    }

    #[test]
    fn windows_has_the_last_word_on_protection() {
        use WindowsHealth::{Good, NotMonitored, Poor, Snoozed, Unknown};
        assert!(health(Good, None).protected());
        for verdict in [Poor, Snoozed, NotMonitored] {
            let health = health(verdict, Some(healthy()));
            assert!(health.answered() && !health.protected(), "{verdict:?}");
        }
        assert!(health(Unknown, Some(healthy())).protected());
        assert!(!health(Unknown, None).protected() && !health(Unknown, None).answered());
    }

    #[test]
    fn defender_alone_must_be_in_charge_and_watching() {
        let unsure = |change: fn(&mut DefenderStatus)| {
            let mut status = healthy();
            change(&mut status);
            health(WindowsHealth::Unknown, Some(status)).protected()
        };
        assert!(unsure(|_| {}) && unsure(|s| s.mode = Some("NORMAL".into())));
        assert!(!unsure(|s| s.mode = Some("Passive Mode".into())));
        assert!(!unsure(|s| s.mode = None));
        assert!(!unsure(|s| s.real_time = false));
        assert!(!unsure(|s| s.antivirus = false));
    }

    #[test]
    fn failures_are_explained_without_codes() {
        let text = |code: u32| explain(Failure::Windows(HRESULT(code as i32))).to_string();
        assert_eq!(text(0x8007_0005), "Windows denied access.");
        assert_eq!(text(0x8001_06BA), "Microsoft Defender isn't running.");
        // One Windows has words for, in its own language, and one nobody has.
        for code in [0x8007_0057, 0x8050_1234] {
            let text = text(code);
            assert!(text.ends_with('.') && !text.contains("0x") && text.len() > 5, "{text}");
        }
        assert_eq!(explain(Failure::Stopped), Error::Stopped);
    }

    /// The crate must have no way to weaken Defender: neither its settings commands nor the calls that could write them.
    #[test]
    fn nothing_here_can_change_a_setting_of_defender() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        // Put together here, so that this file doesn't contain them itself.
        let forbidden = [
            ["Put", "Instance"],
            ["Delete", "Instance"],
            ["-Mp", "Preference"],
            ["Exclusion", "Path"],
            ["Exclusion", "Process"],
            ["Disable", "Realtime"],
            ["Windows ", "Defender\\"],
            ["power", "shell.exe"],
        ];
        let mut calls = Vec::new();
        for file in std::fs::read_dir(folder).unwrap() {
            let path = file.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            for word in forbidden.map(|parts| parts.concat()) {
                assert!(!text.to_lowercase().contains(&word.to_lowercase()), "{} mentions {word}", path.display());
            }
            // Tests come last in every file; what they call never ships.
            let shipped = text.lines().take_while(|line| !line.ends_with("mod tests {"));
            calls.extend(shipped.filter(|line| line.contains(".call(")).map(|line| line.trim().to_owned()));
        }
        // However it is reached, no method of WMI is called but these.
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls.iter().all(|call| call.contains(r#""MSFT_MpScan", "Start""#) || call.contains(r#""MSFT_MpSignature", "Update""#)));
    }

    /// Read by hand: `cargo test -p soltex-system -- --ignored --nocapture real_`
    #[test]
    #[ignore = "asks this PC's Microsoft Defender"]
    fn real_status() {
        let started = std::time::Instant::now();
        let health = ThisDefender.health(&Cancel::new());
        println!("{health:#?}\nin {:?}, protected: {}", started.elapsed(), health.protected());
        println!("Defender itself: {:?}", status(&Cancel::new()).map(|_| "answered"));
        assert!(health.answered());
    }
}

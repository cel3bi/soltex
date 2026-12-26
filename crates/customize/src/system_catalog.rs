//! Full De-Windows: the changes that need an administrator.
//!
//! Telemetry, advertising and AI data collection off by policy, telemetry services and tasks disabled and blocked from
//! the network, Windows Update set to ask before downloading (it still checks), OneDrive, Edge and chosen built-in apps
//! removed. Defender, the firewall itself, UAC, Secure Boot and driver signing are never weakened: the firewall entries
//! only add blocks, and nothing here, not even an undo, turns updates off.

use soltex_win::registry::Hive;

use crate::guard::{contains, starts_with};
use crate::value::RegistryValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SystemArea {
    Telemetry,
    Ads,
    SearchAndAi,
    Updates,
    Apps,
}

impl SystemArea {
    pub fn title(self) -> &'static str {
        match self {
            Self::Telemetry => "Telemetry and diagnostics",
            Self::Ads => "Ads and suggestions",
            Self::SearchAndAi => "Search and AI",
            Self::Updates => "Windows Update",
            Self::Apps => "Apps",
        }
    }
}

/// An app that can be removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum App {
    OneDrive,
    Edge,
    /// A Store app, by package name.
    Store(&'static str),
}

/// What a firewall rule keeps off the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Blocked {
    Service(&'static str),
    /// A program in `System32`.
    Program(&'static str),
}

/// One change. Only these entries are ever run; a request names items by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SystemAction {
    /// Sets a policy value.
    Policy { hive: Hive, path: &'static str, name: &'static str, value: i32 },
    /// Disables a service and stops it.
    DisableService(&'static str),
    /// Disables a scheduled task.
    DisableTask(&'static str),
    /// Adds a rule that blocks outgoing traffic. Its name is "Soltex - Block " and `rule`.
    BlockNetwork { rule: &'static str, blocked: Blocked },
    /// Removes an app. This can't be undone; the item says how to get it back.
    RemoveApp { app: App, name: &'static str },
}

#[derive(Clone, Debug)]
pub struct SystemItem {
    /// Saved in the journal: never changes.
    pub id: &'static str,
    pub area: SystemArea,
    pub title: &'static str,
    /// A short name of what the item is about, for sentences such as "Windows turned back on: OneDrive".
    pub subject: &'static str,
    /// Ticked when the list opens.
    pub default: bool,
    /// The page a removed app can be downloaded from; `None` for the Microsoft Store.
    pub download: Option<&'static str>,
    pub actions: &'static [SystemAction],
}

impl SystemItem {
    /// Removals can't be undone here; the item's other changes can.
    pub fn removes_apps(&self) -> bool {
        self.actions.iter().any(|action| matches!(action, SystemAction::RemoveApp { .. }))
    }

    /// How to get the item's removed apps back, or `None` when it removes nothing.
    pub fn reinstall_hint(&self) -> Option<String> {
        self.removes_apps().then(|| match self.download {
            Some(link) => {
                let host = link.trim_start_matches("https://").split('/').next().unwrap_or(link);
                format!("To get {} back, download it from {host}.", self.subject)
            }
            None => format!("To get {} back, use the Microsoft Store.", self.subject),
        })
    }
}

/// Starts the name of every firewall rule Soltex adds.
pub(crate) const RULE_TAG: &str = "Soltex - Block ";
/// The tag of the first versions; their rules are still recognised and removed by undo.
const EARLIER_RULE_TAG: &str = "Lintel - Block ";

/// Every name a rule may have: the current one first.
pub(crate) fn rule_names(rule: &str) -> [String; 2] {
    [format!("{RULE_TAG}{rule}"), format!("{EARLIER_RULE_TAG}{rule}")]
}

pub fn system_item(id: &str) -> Option<&'static SystemItem> {
    ITEMS.iter().find(|item| item.id == id)
}

/// Every administrator item, in list order (grouped by area).
pub fn system_items() -> &'static [SystemItem] {
    ITEMS
}

macro_rules! windows_policy {
    ($($rest:literal)?) => { concat!(r"SOFTWARE\Policies\Microsoft\Windows", $($rest)?) };
}

const DATA_COLLECTION: &str = windows_policy!(r"\DataCollection");
const CLOUD_CONTENT: &str = windows_policy!(r"\CloudContent");
const USER_CLOUD_CONTENT: &str = r"Software\Policies\Microsoft\Windows\CloudContent";
const APP_COMPAT: &str = windows_policy!(r"\AppCompat");
const SYSTEM: &str = windows_policy!(r"\System");
const SEARCH: &str = windows_policy!(r"\Windows Search");
const WINDOWS_UPDATE: &str = windows_policy!(r"\WindowsUpdate");
const AUTO_UPDATE: &str = windows_policy!(r"\WindowsUpdate\AU");

const fn pc(path: &'static str, name: &'static str, value: i32) -> SystemAction {
    SystemAction::Policy { hive: Hive::LocalMachine, path, name, value }
}

const fn user(path: &'static str, name: &'static str, value: i32) -> SystemAction {
    SystemAction::Policy { hive: Hive::CurrentUser, path, name, value }
}

const fn store(name: &'static str, package: &'static str) -> SystemAction {
    SystemAction::RemoveApp { app: App::Store(package), name }
}

const fn item(
    id: &'static str,
    area: SystemArea,
    title: &'static str,
    subject: &'static str,
    actions: &'static [SystemAction],
) -> SystemItem {
    SystemItem { id, area, title, subject, default: true, download: None, actions }
}

impl SystemItem {
    /// Not ticked when the list opens.
    const fn optional(mut self) -> Self {
        self.default = false;
        self
    }

    const fn downloaded_from(mut self, link: &'static str) -> Self {
        self.download = Some(link);
        self
    }
}

use SystemAction::{BlockNetwork, DisableService, DisableTask, RemoveApp};
use SystemArea::{Ads, Apps, SearchAndAi, Telemetry, Updates};

static ITEMS: &[SystemItem] = &[
    item(
        "system.telemetry.policy",
        Telemetry,
        "Send the minimum diagnostic data",
        "Full diagnostic data",
        &[
            pc(DATA_COLLECTION, "AllowTelemetry", 0),
            pc(DATA_COLLECTION, "MaxTelemetryAllowed", 0),
            pc(DATA_COLLECTION, "AllowDeviceNameInTelemetry", 0),
            pc(DATA_COLLECTION, "DoNotShowFeedbackNotifications", 1),
            pc(DATA_COLLECTION, "LimitDiagnosticLogCollection", 1),
            pc(DATA_COLLECTION, "LimitDumpCollection", 1),
            pc(DATA_COLLECTION, "DisableOneSettingsDownloads", 1),
            pc(DATA_COLLECTION, "DisableEnterpriseAuthProxy", 1),
        ],
    ),
    item(
        "system.telemetry.services",
        Telemetry,
        "Turn off the telemetry services",
        "Telemetry services",
        &[DisableService("DiagTrack"), DisableService("dmwappushservice")],
    ),
    item(
        "system.telemetry.tasks",
        Telemetry,
        "Turn off telemetry scheduled tasks",
        "Telemetry tasks",
        &[
            DisableTask(r"\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser"),
            DisableTask(r"\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser Exp"),
            DisableTask(r"\Microsoft\Windows\Application Experience\ProgramDataUpdater"),
            DisableTask(r"\Microsoft\Windows\Application Experience\StartupAppTask"),
            DisableTask(r"\Microsoft\Windows\Customer Experience Improvement Program\Consolidator"),
            DisableTask(r"\Microsoft\Windows\Customer Experience Improvement Program\UsbCeip"),
            DisableTask(r"\Microsoft\Windows\Autochk\Proxy"),
            DisableTask(r"\Microsoft\Windows\DiskDiagnostic\Microsoft-Windows-DiskDiagnosticDataCollector"),
            DisableTask(r"\Microsoft\Windows\Feedback\Siuf\DmClient"),
            DisableTask(r"\Microsoft\Windows\Feedback\Siuf\DmClientOnScenarioDownload"),
            DisableTask(r"\Microsoft\Windows\Windows Error Reporting\QueueReporting"),
            DisableTask(r"\Microsoft\Windows\Maps\MapsUpdateTask"),
            DisableTask(r"\Microsoft\Windows\CloudExperienceHost\CreateObjectTask"),
        ],
    ),
    item(
        "system.telemetry.firewall",
        Telemetry,
        "Block telemetry programs from the network",
        "Network access for telemetry programs",
        &[
            BlockNetwork { rule: "DiagTrack", blocked: Blocked::Service("DiagTrack") },
            BlockNetwork { rule: "CompatTelRunner", blocked: Blocked::Program("CompatTelRunner.exe") },
            BlockNetwork { rule: "DeviceCensus", blocked: Blocked::Program("DeviceCensus.exe") },
        ],
    ),
    item(
        "system.telemetry.ceip",
        Telemetry,
        "Turn off the improvement program and app inventory",
        "Improvement program and app inventory",
        &[
            pc(r"SOFTWARE\Policies\Microsoft\SQMClient\Windows", "CEIPEnable", 0),
            pc(APP_COMPAT, "AITEnable", 0),
            pc(APP_COMPAT, "DisableInventory", 1),
            pc(APP_COMPAT, "DisableUAR", 1),
        ],
    ),
    item(
        "system.telemetry.errorreporting",
        Telemetry,
        "Don't send error reports",
        "Error reports",
        &[
            pc(windows_policy!(r"\Windows Error Reporting"), "Disabled", 1),
            pc(r"SOFTWARE\Policies\Microsoft\PCHealth\ErrorReporting", "DoReport", 0),
        ],
    ),
    item(
        "system.telemetry.activity",
        Telemetry,
        "Don't collect or upload activity history",
        "Activity history",
        &[pc(SYSTEM, "EnableActivityFeed", 0), pc(SYSTEM, "PublishUserActivities", 0), pc(SYSTEM, "UploadUserActivities", 0)],
    ),
    item(
        "system.telemetry.input",
        Telemetry,
        "Don't send typing and inking data",
        "Typing and inking data",
        &[
            pc(r"SOFTWARE\Policies\Microsoft\InputPersonalization", "AllowInputPersonalization", 0),
            pc(windows_policy!(r"\TabletPC"), "PreventHandwritingDataSharing", 1),
            pc(windows_policy!(r"\HandwritingErrorReports"), "PreventHandwritingErrorReports", 1),
        ],
    ),
    item(
        "system.telemetry.location",
        Telemetry,
        "Turn off location for all apps",
        "Location",
        &[pc(windows_policy!(r"\LocationAndSensors"), "DisableLocation", 1)],
    )
    .optional(),
    item(
        "system.ads.consumer",
        Ads,
        "No suggested apps, games or promotions",
        "Suggested apps and promotions",
        &[
            pc(CLOUD_CONTENT, "DisableWindowsConsumerFeatures", 1),
            pc(CLOUD_CONTENT, "DisableSoftLanding", 1),
            pc(CLOUD_CONTENT, "DisableCloudOptimizedContent", 1),
            pc(CLOUD_CONTENT, "DisableConsumerAccountStateContent", 1),
            user(USER_CLOUD_CONTENT, "DisableTailoredExperiencesWithDiagnosticData", 1),
            user(USER_CLOUD_CONTENT, "DisableWindowsSpotlightFeatures", 1),
        ],
    ),
    item(
        "system.ads.advertisingid",
        Ads,
        "Turn off the advertising ID for everyone",
        "Advertising ID",
        &[pc(windows_policy!(r"\AdvertisingInfo"), "DisabledByGroupPolicy", 1)],
    ),
    item(
        "system.search.web",
        SearchAndAi,
        "Search only this PC, not Bing",
        "Bing in search",
        &[
            pc(SEARCH, "AllowCortana", 0),
            pc(SEARCH, "DisableWebSearch", 1),
            pc(SEARCH, "ConnectedSearchUseWeb", 0),
            pc(SEARCH, "AllowCloudSearch", 0),
            user(r"Software\Policies\Microsoft\Windows\Explorer", "DisableSearchBoxSuggestions", 1),
        ],
    ),
    item(
        "system.ai.copilot",
        SearchAndAi,
        "Turn off Copilot",
        "Copilot",
        &[
            pc(windows_policy!(r"\WindowsCopilot"), "TurnOffWindowsCopilot", 1),
            user(r"Software\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot", 1),
        ],
    ),
    item(
        "system.ai.recall",
        SearchAndAi,
        "Turn off Recall snapshots",
        "Recall snapshots",
        &[
            pc(windows_policy!(r"\WindowsAI"), "DisableAIDataAnalysis", 1),
            user(r"Software\Policies\Microsoft\Windows\WindowsAI", "DisableAIDataAnalysis", 1),
        ],
    ),
    item(
        "system.updates.notify",
        Updates,
        "Ask before downloading updates; never restart while signed in",
        "Automatic update downloads",
        &[pc(AUTO_UPDATE, "NoAutoUpdate", 0), pc(AUTO_UPDATE, "AUOptions", 2), pc(AUTO_UPDATE, "NoAutoRebootWithLoggedOnUsers", 1)],
    ),
    item(
        "system.updates.p2p",
        Updates,
        "Don't share updates with other PCs",
        "Update sharing with other PCs",
        &[pc(windows_policy!(r"\DeliveryOptimization"), "DODownloadMode", 0)],
    ),
    item(
        "system.updates.drivers",
        Updates,
        "Don't install drivers through Windows Update",
        "Driver updates",
        &[pc(WINDOWS_UPDATE, "ExcludeWUDriversInQualityUpdate", 1)],
    )
    .optional(),
    item(
        "system.apps.onedrive",
        Apps,
        "Remove OneDrive",
        "OneDrive",
        &[RemoveApp { app: App::OneDrive, name: "OneDrive" }, pc(windows_policy!(r"\OneDrive"), "DisableFileSyncNGSC", 1)],
    )
    .downloaded_from("https://www.microsoft.com/microsoft-365/onedrive/download"),
    item(
        "system.apps.edge",
        Apps,
        "Remove Microsoft Edge (keeps WebView2, which other apps need)",
        "Microsoft Edge",
        &[RemoveApp { app: App::Edge, name: "Microsoft Edge" }, pc(r"SOFTWARE\Microsoft\EdgeUpdate", "DoNotUpdateToEdgeWithChromium", 1)],
    )
    .downloaded_from("https://www.microsoft.com/edge/download"),
    item("system.apps.copilot", Apps, "Remove the Copilot app", "Copilot app", &[store("Copilot", "Microsoft.Copilot")]),
    item(
        "system.apps.news",
        Apps,
        "Remove News and Weather",
        "News and Weather",
        &[store("News", "Microsoft.BingNews"), store("Weather", "Microsoft.BingWeather")],
    ),
    item(
        "system.apps.tips",
        Apps,
        "Remove Tips and Get Help",
        "Tips and Get Help",
        &[store("Tips", "Microsoft.Getstarted"), store("Get Help", "Microsoft.GetHelp")],
    ),
    item(
        "system.apps.office",
        Apps,
        "Remove the Microsoft 365 (Office) hub",
        "Microsoft 365 hub",
        &[store("Microsoft 365", "Microsoft.MicrosoftOfficeHub")],
    ),
    item("system.apps.solitaire", Apps, "Remove Solitaire", "Solitaire", &[store("Solitaire", "Microsoft.MicrosoftSolitaireCollection")]),
    item("system.apps.clipchamp", Apps, "Remove Clipchamp", "Clipchamp", &[store("Clipchamp", "Clipchamp.Clipchamp")]),
    item("system.apps.feedback", Apps, "Remove Feedback Hub", "Feedback Hub", &[store("Feedback Hub", "Microsoft.WindowsFeedbackHub")]),
    item(
        "system.apps.todo",
        Apps,
        "Remove To Do and Power Automate",
        "To Do and Power Automate",
        &[store("To Do", "Microsoft.Todos"), store("Power Automate", "Microsoft.PowerAutomateDesktop")],
    ),
    item(
        "system.apps.outlook",
        Apps,
        "Remove the new Outlook and Mail",
        "Outlook and Mail",
        &[store("Outlook", "Microsoft.OutlookForWindows"), store("Mail and Calendar", "microsoft.windowscommunicationsapps")],
    ),
    // Only the personal app: MSTeams is the work and school app and is never removed here.
    item("system.apps.teams", Apps, "Remove Teams (personal)", "Teams (personal)", &[store("Teams (personal)", "MicrosoftTeams")]),
    item(
        "system.apps.people",
        Apps,
        "Remove People and Maps",
        "People and Maps",
        &[store("People", "Microsoft.People"), store("Maps", "Microsoft.WindowsMaps")],
    ),
    item("system.apps.phone", Apps, "Remove Phone Link", "Phone Link", &[store("Phone Link", "Microsoft.YourPhone")]).optional(),
    item(
        "system.apps.xbox",
        Apps,
        "Remove the Xbox apps (Game Bar stays)",
        "Xbox apps",
        &[
            store("Xbox", "Microsoft.GamingApp"),
            store("Xbox Console Companion", "Microsoft.XboxApp"),
            store("Xbox Identity", "Microsoft.XboxIdentityProvider"),
        ],
    )
    .optional(),
];

/// The only places the administrator helper writes policies, whatever an entry says.
pub(crate) fn allowed_policy(hive: Hive, path: &str) -> bool {
    let path = path.trim_end_matches('\\');
    let edge = hive == Hive::LocalMachine && path.eq_ignore_ascii_case(r"SOFTWARE\Microsoft\EdgeUpdate");
    edge || (matches!(hive, Hive::LocalMachine | Hive::CurrentUser) && starts_with(path, r"SOFTWARE\Policies\Microsoft\"))
}

/// Policies that weaken protection are refused even if an entry asked for them.
pub(crate) fn weakens_protection(path: &str, name: &str) -> bool {
    let full = format!(r"{path}\{name}");
    [
        r"\Windows Defender",
        r"\Microsoft Defender",
        r"\WindowsFirewall",
        r"\SmartScreen",
        "EnableSmartScreen",
        r"\DeviceGuard",
        r"\System\EnableLUA",
    ]
    .iter()
    .any(|denied| contains(&full, denied))
}

/// Writing `value` would turn automatic updates off: `NoAutoUpdate` other than 0, or an `AUOptions` that isn't one of
/// Windows' documented modes. Such a value is never written, not even to restore what was there before. Mode 2 (find
/// updates, ask before downloading) is the one `system.updates.notify` sets.
pub(crate) fn weakens_updates(path: &str, name: &str, value: &RegistryValue) -> bool {
    let path = path.trim_end_matches('\\').to_ascii_lowercase();
    if !value.exists() || !path.ends_with(r"\windowsupdate\au") {
        return false;
    }
    let number = if let RegistryValue::Dword(number) = value { *number } else { -1 };
    match name.to_ascii_lowercase().as_str() {
        "noautoupdate" => number != 0,
        "auoptions" => !matches!(number, 2 | 3 | 4 | 5 | 7),
        _ => false,
    }
}

/// Whether undo may write `value` back. The journal is an ordinary file, so the helper only restores what the action
/// itself handles: a missing or DWORD policy that doesn't turn updates off, a service that starts automatically, by
/// hand or not at all, or an on/off state. Removed apps are never restored.
pub(crate) fn restorable(action: &SystemAction, value: &RegistryValue) -> bool {
    match (action, value) {
        (SystemAction::Policy { path, name, .. }, RegistryValue::Absent | RegistryValue::Dword(_)) => !weakens_updates(path, name, value),
        (DisableService(_), RegistryValue::Dword(start)) => matches!(start, 2..=4),
        (DisableTask(_) | BlockNetwork { .. }, RegistryValue::Dword(state)) => matches!(state, 0 | 1),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn items_stay_inside_policies_and_never_weaken_protection() {
        assert_eq!(ITEMS.iter().map(|i| i.id).collect::<HashSet<_>>().len(), ITEMS.len());
        for item in ITEMS {
            assert!(!item.actions.is_empty() && !item.title.is_empty(), "{}", item.id);
            assert!(!item.subject.is_empty() && !item.subject.starts_with("Remove"), "{}", item.id);
            assert!(item.download.is_none_or(|link| item.removes_apps() && link.starts_with("https://")), "{}", item.id);
            for action in item.actions {
                match *action {
                    SystemAction::Policy { hive, path, name, value } => {
                        assert!(allowed_policy(hive, path) && !weakens_protection(path, name), r"{path}\{name}");
                        assert!(!weakens_updates(path, name, &RegistryValue::Dword(value)), "{name}");
                    }
                    DisableService(service) => {
                        let protected = ["mpssvc", "BFE", "wuauserv", "WinDefend", "Sense", "wscsvc"];
                        assert!(!protected.iter().any(|p| p.eq_ignore_ascii_case(service)) && !contains(service, "defend"), "{service}");
                    }
                    DisableTask(path) => assert!(path.starts_with('\\') && !contains(path, "Defender") && !contains(path, "Update\\")),
                    BlockNetwork { rule, .. } => assert!(!rule.is_empty()),
                    RemoveApp { app, .. } => assert_ne!(app, App::Store("MSTeams")),
                }
            }
        }
    }

    #[test]
    fn guards_refuse_what_no_entry_may_do() {
        assert!(!allowed_policy(Hive::LocalMachine, r"SYSTEM\CurrentControlSet\Services\WinDefend"));
        assert!(!allowed_policy(Hive::Users, r"SOFTWARE\Policies\Microsoft\Windows"));
        assert!(!allowed_policy(Hive::CurrentUser, r"SOFTWARE\Microsoft\EdgeUpdate"));
        assert!(weakens_protection(r"SOFTWARE\Policies\Microsoft\Windows Defender", "DisableAntiSpyware"));
        assert!(weakens_protection(r"SOFTWARE\Policies\Microsoft\Windows\System", "EnableSmartScreen"));

        let weakens = |name, value| weakens_updates(AUTO_UPDATE, name, &value);
        assert!(weakens("NoAutoUpdate", RegistryValue::Dword(1)));
        assert!(weakens("AUOptions", RegistryValue::Dword(1)));
        assert!(weakens("noautoupdate", RegistryValue::text("0")), "Windows may read text as anything");
        assert!(!weakens("NoAutoUpdate", RegistryValue::Absent));
        for mode in [2, 3, 4, 5, 7] {
            assert!(!weakens("AUOptions", RegistryValue::Dword(mode)), "Windows' own modes stay restorable");
        }
    }

    #[test]
    fn undo_restores_only_what_an_action_handles() {
        let service = DisableService("DiagTrack");
        assert!(restorable(&service, &RegistryValue::Dword(2)) && !restorable(&service, &RegistryValue::Dword(1)));
        assert!(!restorable(&service, &RegistryValue::Absent));
        let update = pc(AUTO_UPDATE, "NoAutoUpdate", 0);
        assert!(restorable(&update, &RegistryValue::Absent) && !restorable(&update, &RegistryValue::Dword(1)));
        assert!(!restorable(&pc(SYSTEM, "x", 0), &RegistryValue::text("1")));
        assert!(!restorable(&store("News", "Microsoft.BingNews"), &RegistryValue::Dword(1)));
    }

    #[test]
    fn says_how_to_get_an_app_back() {
        let hint = |id| system_item(id).unwrap().reinstall_hint();
        assert_eq!(hint("system.apps.edge").unwrap(), "To get Microsoft Edge back, download it from www.microsoft.com.");
        assert_eq!(hint("system.apps.news").unwrap(), "To get News and Weather back, use the Microsoft Store.");
        assert_eq!(hint("system.ai.copilot"), None);
    }
}

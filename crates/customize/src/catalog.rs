//! The per-user settings Soltex can change, as data.
//!
//! Every row is a value of `HKEY_CURRENT_USER` that Windows Settings or File Explorer also writes, so it needs no
//! administrator rights and can be put back. The rows here are the privacy and suggestion switches the De-Windows
//! profile turns off; the everyday options are in `tweaks`.

use std::sync::LazyLock;

use soltex_win::registry::Hive;

use crate::guard;
use crate::tweaks;
use crate::value::RegistryValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    StartAndSearch,
    Taskbar,
    TipsAndSuggestions,
    Privacy,
    FileExplorer,
    Appearance,
    Multitasking,
    DesktopIcons,
    Input,
    Gaming,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Self::StartAndSearch => "Start and search",
            Self::Taskbar => "Taskbar",
            Self::TipsAndSuggestions => "Tips and suggestions",
            Self::Privacy => "Privacy",
            Self::FileExplorer => "File Explorer",
            Self::Appearance => "Appearance",
            Self::Multitasking => "Multitasking",
            Self::DesktopIcons => "Desktop icons",
            Self::Input => "Keyboard, mouse and clipboard",
            Self::Gaming => "Gaming",
        }
    }
}

/// When a change shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TakesEffect {
    Immediately,
    NextStartOpen,
    ExplorerRestart,
    AppRestart,
    SignOut,
}

impl TakesEffect {
    pub fn when(self) -> &'static str {
        match self {
            Self::Immediately => "Right away",
            Self::NextStartOpen => "Next time you open Start",
            Self::ExplorerRestart => "After File Explorer restarts",
            Self::AppRestart => "After the affected apps restart",
            Self::SignOut => "After you sign out and back in",
        }
    }
}

/// One registry value a setting controls.
#[derive(Clone, Debug)]
pub struct Target {
    pub path: &'static str,
    pub name: &'static str,
    /// What the De-Windows profile sets; means nothing for a setting that isn't part of it.
    pub profile: RegistryValue,
    /// What Windows assumes while the value isn't there, when that is known.
    pub implied: Option<RegistryValue>,
    /// Not zero when the setting owns only these bits of a number, such as one flag of the accessibility "Flags" that
    /// Windows stores as decimal text. `profile` and the choices are then those bits, `implied` is the whole number, and
    /// a change keeps the other bits and the value's type. The journal still records the whole value.
    pub mask: i32,
}

/// One option of a setting: a value for each target, in target order.
#[derive(Clone, Debug)]
pub struct Choice {
    pub label: &'static str,
    pub values: Vec<RegistryValue>,
}

/// A policy that may also govern the setting. Windows Home mostly ignores policies and other editions apply them over the
/// setting, so a policy that is set is shown next to the setting and never changed.
#[derive(Clone, Debug)]
pub struct PolicyHint {
    pub hive: Hive,
    pub path: &'static str,
    pub name: &'static str,
    pub feature: &'static str,
}

#[derive(Clone, Debug)]
pub struct Setting {
    /// Saved in journals and exported profiles: never changes.
    pub id: &'static str,
    pub group: Group,
    pub title: &'static str,
    /// What the setting does, in the On sense of its switch. Empty when the title says it all.
    pub hint: &'static str,
    /// What changes when the De-Windows profile sets it.
    pub effect: &'static str,
    /// What is lost when the De-Windows profile sets it.
    pub tradeoff: &'static str,
    pub takes_effect: TakesEffect,
    /// Part of the one-click De-Windows profile.
    pub in_profile: bool,
    pub targets: Vec<Target>,
    pub policies: Vec<PolicyHint>,
    /// The first Windows build that has the setting; 0 for every version.
    pub minimum_build: u32,
    pub source: &'static str,
    /// The options to show. A switch has exactly `[Off, On]`.
    pub choices: Vec<Choice>,
    pub is_switch: bool,
    /// A fixed remark shown with the setting.
    pub note: Option<&'static str>,
}

impl Setting {
    /// Named after a Windows feature, so Off is what the De-Windows profile picks. Exported profiles of format 1 stored
    /// the two options of these rows the other way round.
    pub fn swapped_in_profile_format_2(&self) -> bool {
        self.is_switch && self.source.starts_with("DW-")
    }

    /// What the De-Windows profile does to this setting, such as "Taskbar: Widgets off" or "Taskbar: Search: Icon only".
    pub fn profile_title(&self) -> String {
        let label = self.choices.iter().find(|c| c.values.iter().eq(self.targets.iter().map(|t| &t.profile))).map_or("", |c| c.label);
        let area = self.group.title();
        match (self.is_switch, label) {
            (true, "On") => format!("{area}: {} on", self.title),
            (true, _) => format!("{area}: {} off", self.title),
            (false, _) => format!("{area}: {}: {label}", self.title),
        }
    }

    /// Words besides the title that should find this setting in search.
    pub fn search_words(&self) -> impl Iterator<Item = &'static str> + '_ {
        let effect = self.effect.split(' ').filter(|word| word.len() > 4);
        [self.group.title()].into_iter().chain(self.choices.iter().map(|c| c.label)).chain(effect)
    }
}

/// Every per-user setting, in catalogue order.
pub fn settings() -> &'static [Setting] {
    static ALL: LazyLock<Vec<Setting>> = LazyLock::new(|| {
        let mut all = features();
        all.extend(tweaks::all());
        all
    });
    &ALL
}

pub fn setting(id: &str) -> Option<&'static Setting> {
    settings().iter().find(|s| s.id == id)
}

pub(crate) const ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
pub(crate) const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer";
const SEARCH: &str = r"Software\Microsoft\Windows\CurrentVersion\SearchSettings";
const DELIVERY: &str = r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager";

/// A value the De-Windows profile sets to `profile` (0 or 1). While it isn't there, Windows reads it as the opposite: the
/// feature is on.
fn off(path: &'static str, name: &'static str, profile: i32) -> Target {
    Target { path, name, profile: RegistryValue::Dword(profile), implied: Some(RegistryValue::Dword(1 - profile)), mask: 0 }
}

/// A switch named after the Windows feature: On hands the values back to Windows, Off is the De-Windows value.
struct Feature {
    id: &'static str,
    title: &'static str,
    hint: &'static str,
    effect: &'static str,
    tradeoff: &'static str,
    takes_effect: TakesEffect,
    targets: Vec<Target>,
    policy: Option<PolicyHint>,
    minimum_build: u32,
    source: &'static str,
}

impl Feature {
    fn in_group(self, group: Group) -> Setting {
        let off = self.targets.iter().map(|t| t.profile.clone()).collect();
        let on = vec![RegistryValue::Absent; self.targets.len()];
        Setting {
            id: self.id,
            group,
            title: self.title,
            hint: self.hint,
            effect: self.effect,
            tradeoff: self.tradeoff,
            takes_effect: self.takes_effect,
            in_profile: true,
            targets: self.targets,
            policies: self.policy.into_iter().collect(),
            minimum_build: self.minimum_build,
            source: self.source,
            choices: vec![Choice { label: "Off", values: off }, Choice { label: "On", values: on }],
            is_switch: true,
            note: None,
        }
    }
}

fn policy(hive: Hive, path: &'static str, name: &'static str, feature: &'static str) -> Option<PolicyHint> {
    Some(PolicyHint { hive, path, name, feature })
}

const NOTHING_LOST: &str = "None for most people.";

fn features() -> Vec<Setting> {
    use TakesEffect::{AppRestart, ExplorerRestart, Immediately, NextStartOpen};

    let start = [
        Feature {
            id: "start.recommendations",
            title: "Tips, shortcuts and new apps in Start",
            hint: "Suggested apps, tips and newly installed apps in Start.",
            effect: "Start stops recommending apps and tips.",
            tradeoff: "You won't see newly installed apps highlighted in Start.",
            takes_effect: NextStartOpen,
            targets: vec![off(ADVANCED, "Start_IrisRecommendations", 0)],
            policy: None,
            minimum_build: 22621,
            source: "DW-01",
        },
        Feature {
            id: "start.recentfiles",
            title: "Recent files in Start and jump lists",
            hint: "Files you opened lately, in Start, jump lists and File Explorer.",
            effect: "Start, jump lists and File Explorer stop listing files you opened recently.",
            tradeoff: "Reopening a recent file takes a few more clicks.",
            takes_effect: ExplorerRestart,
            targets: vec![off(ADVANCED, "Start_TrackDocs", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-04",
        },
        Feature {
            id: "start.accountnotifications",
            title: "Account reminders in Start",
            hint: "Microsoft account prompts on your picture in Start.",
            effect: "Start stops showing Microsoft account prompts on your user picture.",
            tradeoff: "You may miss a reminder about your Microsoft account.",
            takes_effect: NextStartOpen,
            targets: vec![off(ADVANCED, "Start_AccountNotifications", 0)],
            policy: policy(
                Hive::CurrentUser,
                r"Software\Policies\Microsoft\Windows\Explorer",
                "DisableAccountNotifications",
                "Account notifications policy",
            ),
            minimum_build: 22621,
            source: "DW-06",
        },
        Feature {
            id: "start.trackapps",
            title: "Rank Start and search by the apps you open",
            hint: "Puts the apps you use most at the top of Start and search.",
            effect: "Windows stops ranking Start and search results by the apps you open.",
            tradeoff: "Your most-used apps are not listed first.",
            takes_effect: ExplorerRestart,
            targets: vec![off(ADVANCED, "Start_TrackProgs", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-23",
        },
        Feature {
            id: "search.highlights",
            title: "Search highlights",
            hint: "Daily trivia, holidays and trending searches in the search box.",
            effect: "The search box stops showing daily trivia, holidays and trending searches.",
            tradeoff: NOTHING_LOST,
            takes_effect: AppRestart,
            targets: vec![off(SEARCH, "IsDynamicSearchBoxEnabled", 0)],
            policy: policy(
                Hive::LocalMachine,
                r"SOFTWARE\Policies\Microsoft\Windows\Windows Search",
                "EnableDynamicContentInWSB",
                "Search highlights policy",
            ),
            minimum_build: 22000,
            source: "DW-10",
        },
        Feature {
            id: "search.cloudpersonal",
            title: "Search my Microsoft account content",
            hint: "Results from OneDrive, Outlook and Bing tied to your Microsoft account.",
            effect: "Windows Search stops including OneDrive, Outlook and Bing results tied to your Microsoft account.",
            tradeoff: "Files that only exist in OneDrive won't appear in Windows Search.",
            takes_effect: AppRestart,
            targets: vec![off(SEARCH, "IsMSACloudSearchEnabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-11",
        },
        Feature {
            id: "search.cloudwork",
            title: "Search my work or school account content",
            hint: "Results from your work or school account.",
            effect: "Windows Search stops including content from a work or school account.",
            tradeoff: "Work files in the cloud won't appear in Windows Search.",
            takes_effect: AppRestart,
            targets: vec![off(SEARCH, "IsAADCloudSearchEnabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-12",
        },
        Feature {
            id: "search.history",
            title: "Search history on this PC",
            hint: "Remembers what you searched for on this PC to suggest it again.",
            effect: "Searches you type are no longer saved to suggest them again.",
            tradeoff: "Previous searches are not suggested.",
            takes_effect: AppRestart,
            targets: vec![off(SEARCH, "IsDeviceSearchHistoryEnabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-13",
        },
    ];

    let tips = [
        Feature {
            id: "tips.lockscreen",
            title: "Fun facts and tips on the lock screen",
            hint: "Tips, facts and promotions over the lock screen picture.",
            effect: "The lock screen stops showing tips, tricks and promotions.",
            tradeoff: NOTHING_LOST,
            takes_effect: Immediately,
            targets: vec![off(DELIVERY, "RotatingLockScreenOverlayEnabled", 0), off(DELIVERY, "SubscribedContent-338387Enabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-36",
        },
        Feature {
            id: "tips.windows",
            title: "Tips and suggestions while using Windows",
            hint: "Pop-up tips about Windows features while you work.",
            effect: "Windows stops popping up tips about features.",
            tradeoff: "You may discover fewer new features.",
            takes_effect: Immediately,
            targets: vec![off(DELIVERY, "SubscribedContent-338389Enabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-41",
        },
        Feature {
            id: "tips.welcome",
            title: "Welcome experience after updates",
            hint: "Full-screen “what's new” pages after some updates.",
            effect: "Windows stops showing full-screen \"what's new\" pages after updates.",
            tradeoff: "You won't get the tour of new features.",
            takes_effect: Immediately,
            targets: vec![off(DELIVERY, "SubscribedContent-310093Enabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-42",
        },
        Feature {
            id: "tips.finishsetup",
            title: "Reminders to finish setting up Windows",
            hint: "Prompts to set up Microsoft 365, OneDrive and other extras.",
            effect: "Windows stops suggesting extra setup steps such as Microsoft 365 or OneDrive.",
            tradeoff: NOTHING_LOST,
            takes_effect: Immediately,
            targets: vec![off(r"Software\Microsoft\Windows\CurrentVersion\UserProfileEngagement", "ScoobeSystemSettingEnabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-43",
        },
        Feature {
            id: "tips.settings",
            title: "Suggested content in Settings",
            hint: "Suggestions and promotions in the Settings app.",
            effect: "The Settings app stops showing suggestions and promotions.",
            tradeoff: NOTHING_LOST,
            takes_effect: AppRestart,
            targets: vec![
                off(DELIVERY, "SubscribedContent-338393Enabled", 0),
                off(DELIVERY, "SubscribedContent-353694Enabled", 0),
                off(DELIVERY, "SubscribedContent-353696Enabled", 0),
            ],
            policy: None,
            minimum_build: 0,
            source: "DW-44",
        },
        Feature {
            id: "tips.suggestednotifications",
            title: "Suggestion notifications",
            hint: "Notifications that suggest trying new features.",
            effect: "Windows stops sending suggestion notifications such as trying new features.",
            tradeoff: NOTHING_LOST,
            takes_effect: Immediately,
            targets: vec![off(
                r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\Windows.SystemToast.Suggested",
                "Enabled",
                0,
            )],
            policy: None,
            minimum_build: 0,
            source: "DW-46",
        },
        Feature {
            id: "tips.accountsettings",
            title: "Account notifications in Settings",
            hint: "Microsoft account prompts on the Settings home page.",
            effect: "Settings stops showing Microsoft account prompts on its home page.",
            tradeoff: "You may miss an account security reminder; check your account online instead.",
            takes_effect: AppRestart,
            targets: vec![off(
                r"Software\Microsoft\Windows\CurrentVersion\SystemSettings\AccountNotifications",
                "EnableAccountNotifications",
                0,
            )],
            policy: None,
            minimum_build: 22631,
            source: "DW-47",
        },
    ];

    let privacy = [
        Feature {
            id: "privacy.tailored",
            title: "Tailored experiences from diagnostic data",
            hint: "Microsoft uses your diagnostic data for personal tips and ads.",
            effect: "Microsoft stops using your diagnostic data for personalized tips and ads.",
            tradeoff: NOTHING_LOST,
            takes_effect: Immediately,
            targets: vec![off(r"Software\Microsoft\Windows\CurrentVersion\Privacy", "TailoredExperiencesWithDiagnosticDataEnabled", 0)],
            policy: policy(
                Hive::CurrentUser,
                r"Software\Policies\Microsoft\Windows\CloudContent",
                "DisableTailoredExperiencesWithDiagnosticData",
                "Tailored experiences policy",
            ),
            minimum_build: 0,
            source: "DW-45",
        },
        Feature {
            id: "privacy.advertisingid",
            title: "Advertising ID",
            hint: "An ID apps can use to show you personalized ads.",
            effect: "Apps can no longer use your advertising ID to personalize ads.",
            tradeoff: "Ads in apps become less relevant, not fewer.",
            takes_effect: AppRestart,
            targets: vec![off(r"Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo", "Enabled", 0)],
            policy: policy(
                Hive::LocalMachine,
                r"SOFTWARE\Policies\Microsoft\Windows\AdvertisingInfo",
                "DisabledByGroupPolicy",
                "Advertising ID policy",
            ),
            minimum_build: 0,
            source: "DW-53",
        },
        Feature {
            id: "privacy.language",
            title: "Share my language list with websites",
            hint: "Websites can read your language list to pick a language for you.",
            effect: "Websites can no longer read your Windows language list.",
            tradeoff: "Some sites may not pick your language automatically.",
            takes_effect: AppRestart,
            targets: vec![off(r"Control Panel\International\User Profile", "HttpAcceptLanguageOptOut", 1)],
            policy: None,
            minimum_build: 0,
            source: "DW-54",
        },
        Feature {
            id: "privacy.inking",
            title: "Send inking and typing data to Microsoft",
            hint: "Sends samples of your handwriting and typing to improve Microsoft's recognition.",
            effect: "Handwriting and typing samples are no longer sent to improve recognition.",
            tradeoff: NOTHING_LOST,
            takes_effect: Immediately,
            targets: vec![off(r"Software\Microsoft\Input\TIPC", "Enabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-56",
        },
        Feature {
            id: "privacy.typinginsights",
            title: "Typing insights",
            hint: "Keeps statistics on your typing, such as how many words suggestions saved you.",
            effect: "Windows stops collecting statistics about your typing.",
            tradeoff: "No typing statistics in Settings.",
            takes_effect: Immediately,
            targets: vec![off(r"Software\Microsoft\Input\Settings", "InsightsEnabled", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-70",
        },
        Feature {
            id: "privacy.suggestedactions",
            title: "Suggested actions when copying",
            hint: "Offers actions, such as calling or adding to your calendar, when you copy a phone number or date.",
            effect: "Copying a phone number or date no longer pops up app suggestions.",
            tradeoff: "You lose one-click actions on copied text.",
            takes_effect: Immediately,
            targets: vec![off(r"Software\Microsoft\Windows\CurrentVersion\SmartActionPlatform\SmartClipboard", "Disabled", 1)],
            policy: None,
            minimum_build: 22621,
            source: "DW-50",
        },
    ];

    let explorer = [
        Feature {
            id: "explorer.syncads",
            title: "OneDrive and Microsoft 365 notices",
            hint: "Messages about OneDrive and Microsoft 365 at the top of File Explorer.",
            effect: "File Explorer stops showing sync-provider promotions.",
            tradeoff: NOTHING_LOST,
            takes_effect: ExplorerRestart,
            targets: vec![off(ADVANCED, "ShowSyncProviderNotifications", 0)],
            policy: None,
            minimum_build: 0,
            source: "DW-49",
        },
        Feature {
            id: "explorer.cloudfiles",
            title: "Office.com files in Home",
            hint: "Files from Office.com and OneDrive, in Home.",
            effect: "File Explorer stops listing cloud files from your Microsoft account.",
            tradeoff: "Cloud-only Office files don't appear in Home.",
            takes_effect: ExplorerRestart,
            targets: vec![off(EXPLORER, "ShowCloudFilesInQuickAccess", 0)],
            policy: None,
            minimum_build: 22621,
            source: "DW-78",
        },
    ];

    let mut all: Vec<Setting> = start.into_iter().map(|f| f.in_group(Group::StartAndSearch)).collect();
    all.extend(tips.into_iter().map(|f| f.in_group(Group::TipsAndSuggestions)));
    all.extend(privacy.into_iter().map(|f| f.in_group(Group::Privacy)));
    all.extend(explorer.into_iter().map(|f| f.in_group(Group::FileExplorer)));
    all
}

impl Target {
    pub(crate) fn is(&self, path: &str, name: &str) -> bool {
        self.path.eq_ignore_ascii_case(path) && self.name.eq_ignore_ascii_case(name)
    }

    pub(crate) fn is_protected(&self) -> bool {
        guard::is_denied(self.path, self.name)
    }
}

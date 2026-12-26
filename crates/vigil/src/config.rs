//! Everything Vigil remembers (`vigil.json`), its limits and its defaults.

use std::fs;
use std::io;

use serde_json::{Map, Value};

use crate::files;
use crate::home::Home;
use crate::hotkey::Hotkey;
use crate::theme::{self, Rgb};
use crate::tones;

/// One setting's place in the file. Whatever the file says, reading gives a value: a file that can't be read means no PIN.
trait Field: Sized + PartialEq {
    fn read(value: &Value) -> Option<Self>;
    fn write(&self) -> Value;
    /// A value from another version. It is left in the file for as long as the owner doesn't pick something else.
    fn foreign(_value: &Value) -> bool {
        false
    }
}

impl Field for bool {
    fn read(value: &Value) -> Option<Self> {
        value.as_bool()
    }
    fn write(&self) -> Value {
        Value::Bool(*self)
    }
}

impl Field for i32 {
    fn read(value: &Value) -> Option<Self> {
        value.as_f64().map(|number| number as i32) // stops at the ends of the range
    }
    fn write(&self) -> Value {
        Value::from(*self)
    }
}

impl Field for f64 {
    fn read(value: &Value) -> Option<Self> {
        value.as_f64()
    }
    fn write(&self) -> Value {
        Value::from(*self)
    }
}

impl Field for String {
    fn read(value: &Value) -> Option<Self> {
        value.as_str().map(str::to_owned)
    }
    fn write(&self) -> Value {
        Value::String(self.clone())
    }
}

impl<T: Field> Field for Option<T> {
    fn read(value: &Value) -> Option<Self> {
        Some(T::read(value))
    }
    fn write(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::write)
    }
}

impl<T: Field> Field for Vec<T> {
    fn read(value: &Value) -> Option<Self> {
        value.as_array().map(|list| list.iter().filter_map(T::read).collect())
    }
    fn write(&self) -> Value {
        Value::Array(self.iter().map(T::write).collect())
    }
}

macro_rules! choices {
    ($(#[$about:meta])* $name:ident { $($(#[$what:meta])* $choice:ident),+ $(,)? }) => {
        $(#[$about])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($(#[$what])* $choice,)+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$choice),+];

            /// The word for it in the settings file.
            pub fn word(self) -> &'static str {
                match self {
                    $(Self::$choice => stringify!($choice),)+
                }
            }

            fn from_word(word: &str) -> Option<Self> {
                let word = word.trim();
                Self::ALL.iter().copied().find(|choice| choice.word().eq_ignore_ascii_case(word))
                    .or_else(|| Self::ALL.get(word.parse::<usize>().ok()?).copied())
            }
        }

        impl Field for $name {
            fn read(value: &Value) -> Option<Self> {
                Self::from_word(value.as_str()?)
            }
            fn write(&self) -> Value {
                Value::String(self.word().to_owned())
            }
            fn foreign(value: &Value) -> bool {
                value.as_str().is_some_and(|word| Self::from_word(word).is_none())
            }
        }
    };
}

choices! {
    /// What unlocks: digits, or anything typeable.
    Credential { Pin, Password }
}

choices! {
    /// What happens when the countdown reaches zero.
    ExpiryAction {
        /// Nothing more: the alarm keeps going until the right PIN.
        KeepAlarm,
        /// The Windows lock screen. Nothing closes.
        LockWindows,
        /// Sign out of Windows. Apps close without saving.
        SignOut,
        /// Turn the PC off. Apps close without saving.
        ShutDown,
    }
}

choices! {
    /// What a monitor does while the PC is locked.
    MonitorMode {
        /// Covered in black.
        Black,
        /// Covered in black, and told to switch off (DDC/CI). Monitors that don't support it stay black.
        PowerOff,
        /// Left as it is: whatever is on it can be seen, but not used.
        Leave,
        /// Covered, with a clock, and the owner's note if there is one.
        Clock,
        /// Covered, with a picture or video.
        Picture,
    }
}

choices! {
    /// What Vigil does about something happening to the PC while it's locked.
    TriggerAction { Nothing, Alert, Alarm }
}

choices! {
    /// Who Discord makes a fuss to.
    AlertPing { Nobody, Here, Everyone }
}

choices! {
    ClockPlace { Corner, Center }
}

choices! {
    ClockHours {
        /// Whatever Windows is set to.
        System,
        Twelve,
        TwentyFour,
    }
}

choices! {
    AlarmScreens {
        /// Every monitor that's covered.
        All,
        /// Only the one with the prompt. The others stay black.
        Main,
        /// The one with the prompt, and the chosen ones.
        Chosen,
    }
}

choices! {
    /// What is said over the alarm.
    AlarmVoice { None, Clip, Spoken }
}

choices! {
    /// What the last seconds sound like.
    CountSound { Beeps, Spoken, Clip, None }
}

/// The groups Settings can put back to their defaults one at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsGroup {
    Security,
    Alarm,
    Monitors,
    Appearance,
    General,
    CustomAlarm,
}

impl SettingsGroup {
    pub const ALL: [Self; 6] = [Self::Security, Self::Alarm, Self::Monitors, Self::Appearance, Self::General, Self::CustomAlarm];
}

/// One monitor the owner has made a choice about. Monitors without one are covered in black.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorSetting {
    /// Windows' device path for the monitor.
    pub id: String,
    pub name: String,
    pub mode: MonitorMode,
}

impl Field for MonitorSetting {
    fn read(value: &Value) -> Option<Self> {
        let map = value.as_object()?;
        let text = |name: &str| map.get(name).and_then(String::read).unwrap_or_default();
        Some(Self { id: text("id"), name: text("name"), mode: map.get("mode").and_then(MonitorMode::read).unwrap_or(MonitorMode::Black) })
    }
    fn write(&self) -> Value {
        serde_json::json!({ "id": self.id, "name": self.name, "mode": self.mode.word() })
    }
}

/// A PIN or password, as a slow, salted hash.
#[derive(Clone, Debug, PartialEq)]
pub struct PinRecord {
    pub(crate) algorithm: String,
    pub(crate) iterations: i32,
    pub(crate) salt: String,
    pub(crate) hash: String,
    /// The hash is sealed with DPAPI for this user, so a copied disk can't be brute-forced without the Windows password.
    pub(crate) sealed: bool,
}

impl Field for PinRecord {
    fn read(value: &Value) -> Option<Self> {
        let map = value.as_object()?;
        let text = |name: &str| map.get(name).and_then(String::read);
        Some(Self {
            algorithm: text("alg").unwrap_or_else(|| "PBKDF2-SHA256".into()),
            iterations: map.get("iter").and_then(i32::read).unwrap_or(0),
            salt: text("salt").unwrap_or_default(),
            hash: text("hash").unwrap_or_default(),
            sealed: map.get("sealed").and_then(bool::read).unwrap_or(false),
        })
    }
    fn write(&self) -> Value {
        serde_json::json!({ "alg": self.algorithm, "iter": self.iterations, "salt": self.salt, "hash": self.hash, "sealed": self.sealed })
    }
}

macro_rules! settings {
    ($($(#[$about:meta])* $field:ident: $type:ty = $default:expr, $name:literal;)+) => {
        /// The values here are what a new owner starts with.
        #[derive(Clone, Debug, PartialEq)]
        pub struct VigilConfig {
            $($(#[$about])* pub $field: $type,)+
            /// What the file says that this version has no setting for. It goes back into the file as it was.
            #[doc(hidden)]
            pub other: Map<String, Value>,
        }

        impl Default for VigilConfig {
            fn default() -> Self {
                Self { $($field: $default,)+ other: Map::new() }
            }
        }

        impl VigilConfig {
            fn from_map(mut map: Map<String, Value>) -> Self {
                let mut config = Self::default();
                $(if let Some(value) = map.get($name) {
                    if let Some(read) = <$type>::read(value) {
                        config.$field = read;
                    }
                    if !<$type>::foreign(value) {
                        map.remove($name);
                    }
                })+
                config.other = map;
                config
            }

            fn to_map(&self) -> Map<String, Value> {
                let mut map = self.other.clone();
                let usual = Self::default();
                $(if !map.contains_key($name) || self.$field != usual.$field {
                    map.insert($name.to_owned(), self.$field.write());
                })+
                map
            }
        }
    };
}

settings! {
    /// The guided setup has been finished.
    onboarded: bool = false, "onboarded";

    // ---- unlocking ----

    /// Whether `pin` holds a PIN or a password.
    credential: Credential = Credential::Pin, "credential";
    pin: Option<PinRecord> = None, "pin";
    /// The keyboard layout the password was chosen with, so the lock reads the same keys as the same characters.
    keyboard: Option<String> = None, "keyboard";
    /// How many characters the PIN has, for `auto_unlock`. 0: unknown.
    secret_length: i32 = 0, "secretLength";
    /// The same of the second PIN.
    second_length: i32 = 0, "secondLength";
    /// A PIN is tried as soon as it's long enough, without Enter.
    auto_unlock: bool = false, "autoUnlock";
    /// Show nothing for what's typed, not even dots.
    hide_typing: bool = false, "hideTyping";
    /// Another PIN or password, the same kind as the first. It unlocks too, and quietly tells the owner.
    second_pin: Option<PinRecord> = None, "secondPin";

    // ---- wrong tries ----

    /// Wrong tries that start the countdown.
    attempts: i32 = 3, "attempts";
    countdown_seconds: i32 = 60, "countdown";
    expiry: ExpiryAction = ExpiryAction::LockWindows, "expiry";
    /// Something gets plugged in to USB while locked.
    on_usb: TriggerAction = TriggerAction::Nothing, "onUsb";
    /// The charger gets pulled out while locked (laptops).
    on_unplugged: TriggerAction = TriggerAction::Nothing, "onUnplugged";

    // ---- alarm ----

    alarm_sound: bool = true, "alarmSound";
    /// Speaker volume during the alarm, 1-100. 0 leaves the volume where it is.
    alarm_volume: i32 = 100, "alarmVolume";
    /// If someone turns the speakers down or mutes them, they go back up. Only with a volume set.
    alarm_holds: bool = true, "alarmHolds";
    /// Starts quiet, and is at its loudest ten seconds later.
    alarm_rises: bool = false, "alarmRises";
    /// Seconds of silence before it sounds, 0-15: time to get the PIN right.
    alarm_delay: i32 = 0, "alarmDelay";
    /// Flash the screens once a second during the alarm, rather than holding one color.
    alarm_flash: bool = true, "alarmFlash";

    // ---- the alarm, customized ----

    /// Which monitors the alarm shows on. The one with the prompt always does.
    alarm_screens: AlarmScreens = AlarmScreens::All, "alarmScreens";
    /// With `AlarmScreens::Chosen`: the others it shows on, by id.
    alarm_monitors: Vec<String> = Vec::new(), "alarmMonitors";
    /// The second color the screens flash to, #RRGGBB. None: a lighter shade of the first.
    flash_color: Option<String> = None, "flashColor";
    /// 1 or 2. Never more: faster flashing can set off seizures.
    flashes_per_second: i32 = 1, "flashesPerSecond";
    /// A picture or video behind it all: the name of a file in Vigil's pictures folder.
    alarm_picture: Option<String> = None, "alarmPicture";
    /// The words. None: "ACCESS DENIED".
    alarm_headline: Option<String> = None, "alarmHeadline";
    /// The line under them. None: what happens at zero.
    alarm_message: Option<String> = None, "alarmMessage";
    /// The headline large, above the countdown, rather than small, under the PIN box.
    alarm_big_headline: bool = false, "alarmBigHeadline";
    /// Show the seconds left.
    alarm_number: bool = true, "alarmNumber";
    /// Say that the owner has been alerted and the camera is recording, when they have and it is.
    alarm_tells: bool = true, "alarmTells";
    /// The headline and the seconds on the other monitors too.
    alarm_words_everywhere: bool = false, "alarmWordsEverywhere";
    /// The alarm itself, one that comes with Vigil.
    alarm_tone: String = tones::DEFAULT.to_owned(), "alarmTone";
    /// The alarm itself, the owner's own: the name of a file in Vigil's sounds folder. None: `alarm_tone`.
    alarm_clip: Option<String> = None, "alarmClip";
    /// How loud the alarm and the voice are next to each other, 10-100.
    alarm_level: i32 = 100, "alarmLevel";
    voice_level: i32 = 100, "voiceLevel";
    /// The alarm starts only once the voice has finished.
    alarm_waits: bool = false, "alarmWaits";
    voice: AlarmVoice = tones::DEFAULT_VOICE, "voice";
    /// Say it again this many seconds after it finishes, 3-120. 0: only once.
    voice_every: i32 = 0, "voiceEvery";
    /// A recording, played over the alarm: the name of a file in Vigil's sounds folder.
    voice_clip: Option<String> = None, "voiceClip";
    /// Something for Windows to say out loud over the alarm. None: the usual warning.
    voice_text: Option<String> = None, "voiceText";
    /// Which of Windows' voices says it. None: Windows' own choice.
    voice_name: Option<String> = None, "voiceName";
    /// How fast, -5 to 5.
    voice_rate: i32 = 0, "voiceRate";
    count_sound: CountSound = tones::DEFAULT_COUNT, "countSound";
    /// A recording of a countdown: the name of a file in Vigil's sounds folder.
    count_clip: Option<String> = None, "countClip";
    /// How many seconds into `count_clip` zero is heard, 1 to 25.
    count_clip_zero: f64 = 10.0, "countClipZero";
    /// Record the camera during the alarm.
    camera_on: bool = false, "cameraOn";
    /// Send the photo, and the video if the countdown runs out, with the alerts.
    send_photo: bool = true, "sendPhoto";
    send_video: bool = true, "sendVideo";
    /// Photos to send, 1-5, a few seconds apart.
    photos: i32 = 1, "photos";

    // ---- alerts ----

    /// What else to hear about, besides the alarm and someone trying to get round it.
    tell_wrong_try: bool = false, "tellWrongTry";
    tell_touched: bool = false, "tellTouched";
    tell_locked: bool = false, "tellLocked";
    tell_unlocked: bool = false, "tellUnlocked";
    /// What to call this PC in alerts. None: its name in Windows.
    alert_name: Option<String> = None, "alertName";
    /// The message when the alarm goes off. None: the usual one.
    alert_text: Option<String> = None, "alertText";
    /// Who Discord makes a fuss to when the alarm goes off.
    alert_ping: AlertPing = AlertPing::Nobody, "alertPing";
    /// Keep recordings on this PC, in `capture_dir`. If not, they go once they've been sent or copied.
    keep_recordings: bool = true, "keepRecordings";
    /// A second place to copy recordings to: another drive, or the folder Google Drive or OneDrive uploads.
    copy_dir: Option<String> = None, "copyDir";
    /// Delete recordings from `capture_dir` after this many days. 0: never.
    keep_days: i32 = 0, "keepDays";

    // ---- monitors ----

    monitors: Vec<MonitorSetting> = Vec::new(), "monitors";
    /// The monitor the PIN prompt shows on. None: Windows' main one.
    prompt_monitor: Option<String> = None, "promptMonitor";

    // ---- appearance ----

    theme: String = theme::THEMES[0].id.to_owned(), "theme";
    /// The owner's own accent, #RRGGBB, instead of the theme's.
    accent: Option<String> = None, "accent";
    alarm_color: Option<String> = None, "alarmColor";
    /// Pure black behind the PIN prompt instead of the theme's dark grey.
    black_background: bool = false, "blackBackground";
    show_clock: bool = true, "showClock";
    show_date: bool = true, "showDate";
    /// A picture behind the prompt: the name of a file in Vigil's pictures folder.
    backdrop: Option<String> = None, "backdrop";
    /// How much that picture is darkened, 0-90.
    backdrop_dim: i32 = 50, "backdropDim";
    /// A few words on the lock screen: "Back at 3".
    note: Option<String> = None, "note";
    clock_place: ClockPlace = ClockPlace::Corner, "clockPlace";
    clock_hours: ClockHours = ClockHours::System, "clockHours";
    clock_seconds: bool = false, "clockSeconds";
    /// Size of the lock screen's words, percent: 100, 125, 150 or 175.
    text_size: i32 = 100, "textSize";
    /// What `MonitorMode::Picture` shows: the name of a file in Vigil's pictures folder.
    idle_picture: Option<String> = None, "idlePicture";

    // ---- general ----

    /// Lock after this many minutes without a key or mouse move, 1-240. 0: never. Needs Vigil in the notification area.
    auto_lock_minutes: i32 = 0, "autoLock";
    /// The keys that lock the PC.
    hotkey: String = "Ctrl+Alt+L".to_owned(), "hotkey";
    /// Keep the PC and its video outputs awake while locked.
    keep_awake: bool = true, "keepAwake";
    /// Let someone connected with RustDesk use the PC while it's locked here.
    remote_control: bool = false, "remote";

    // ---- the rest ----

    /// The alert link, sealed with DPAPI for this user only.
    alert_sealed: Option<String> = None, "alert";
    /// The owner's Discord bot's token, for /lock, sealed the same way. None: Discord can't lock this PC.
    bot_sealed: Option<String> = None, "bot";
    /// That bot's application, for adding it to a server.
    bot_app: Option<String> = None, "botApp";
    /// Seconds without input before the prompt goes dark again.
    idle_seconds: i32 = 10, "idleSeconds";
    /// The camera to record, by name. Empty: the first one found.
    camera_device: String = String::new(), "camera";
    /// Where recordings go. None: Videos\Vigil.
    capture_dir: Option<String> = None, "captureDir";
}

pub const COUNTDOWN: (i32, i32) = (30, 600);
pub const ATTEMPTS: (i32, i32) = (1, 10);
pub const IDLE: (i32, i32) = (5, 300);
pub const MAX_AUTO_LOCK: i32 = 240;
pub const MAX_ALARM_DELAY: i32 = 15;
pub const TEXT_SIZES: [i32; 4] = [100, 125, 150, 175];
/// The most characters in each text.
pub const MAX_HEADLINE: usize = 60;
pub const MAX_MESSAGE: usize = 160;
pub const MAX_VOICE_TEXT: usize = 300;
pub const MAX_NOTE: usize = 120;
pub const MAX_ALERT_NAME: usize = 40;
pub const MAX_ALERT_TEXT: usize = 300;

const FILE_LIMIT: u64 = 4 << 20;

impl VigilConfig {
    pub fn has_pin(&self) -> bool {
        self.pin.as_ref().is_some_and(|pin| !pin.hash.is_empty())
    }

    /// How many digits unlock by themselves, or 0 if it takes Enter. A longer second PIN would be cut off, so that takes Enter
    /// too.
    pub fn unlocks_at(&self) -> usize {
        let second_fits = self.second_pin.is_none() || self.second_length > 0 && self.second_length <= self.secret_length;
        if self.auto_unlock && self.credential == Credential::Pin && self.secret_length >= crate::secret::MIN_PIN as i32 && second_fits {
            self.secret_length as usize
        } else {
            0
        }
    }

    /// The choice made about this monitor.
    pub fn monitor_mode(&self, id: &str) -> MonitorMode {
        self.monitors.iter().find(|monitor| monitor.id.eq_ignore_ascii_case(id)).map_or(MonitorMode::Black, |monitor| monitor.mode)
    }

    /// Settings from the text of a file. Only text that isn't JSON at all is an error.
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        let map = match serde_json::from_str(json.trim_start_matches('\u{feff}'))? {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        let mut config = Self::from_map(map);
        config.normalize();
        Ok(config)
    }

    pub fn to_json(&self) -> String {
        // A map of plain values always becomes text.
        serde_json::to_string_pretty(&self.to_map()).unwrap_or_default()
    }

    /// Puts every value inside its limits, whatever the file said.
    pub fn normalize(&mut self) {
        let between = |value: &mut i32, (low, high): (i32, i32)| *value = (*value).clamp(low, high);
        between(&mut self.countdown_seconds, COUNTDOWN);
        between(&mut self.attempts, ATTEMPTS);
        between(&mut self.idle_seconds, IDLE);
        between(&mut self.alarm_volume, (0, 100));
        between(&mut self.flashes_per_second, (1, 2));
        between(&mut self.voice_rate, (-5, 5));
        between(&mut self.alarm_level, (10, 100));
        between(&mut self.voice_level, (10, 100));
        between(&mut self.keep_days, (0, 3650));
        between(&mut self.alarm_delay, (0, MAX_ALARM_DELAY));
        between(&mut self.photos, (1, 5));
        between(&mut self.backdrop_dim, (0, 90));
        between(&mut self.auto_lock_minutes, (0, MAX_AUTO_LOCK));
        self.voice_every = if self.voice_every <= 0 { 0 } else { self.voice_every.clamp(3, 120) };
        self.text_size = TEXT_SIZES.into_iter().min_by_key(|size| i64::from(*size).abs_diff(i64::from(self.text_size))).unwrap_or(100);
        self.count_clip_zero = if self.count_clip_zero.is_finite() { self.count_clip_zero.clamp(1.0, 25.0) } else { 10.0 };

        self.monitors.retain(|monitor| !monitor.id.trim().is_empty());
        self.alarm_monitors.retain(|id| !id.trim().is_empty());
        self.keep_foreign("theme", &self.theme.clone(), theme::find(&self.theme).is_some());
        if theme::find(&self.theme).is_none() {
            self.theme = theme::THEMES[0].id.to_owned();
        }
        self.keep_foreign("alarmTone", &self.alarm_tone.clone(), tones::find(&self.alarm_tone).is_some());
        self.alarm_tone = tones::find(&self.alarm_tone).unwrap_or(&tones::TONES[0]).id.to_owned();
        for color in [&mut self.accent, &mut self.alarm_color, &mut self.flash_color] {
            if color.as_deref().and_then(Rgb::parse).is_none() {
                *color = None;
            }
        }
        for (text, most) in [
            (&mut self.alarm_headline, MAX_HEADLINE),
            (&mut self.alarm_message, MAX_MESSAGE),
            (&mut self.voice_text, MAX_VOICE_TEXT),
            (&mut self.alert_name, MAX_ALERT_NAME),
            (&mut self.alert_text, MAX_ALERT_TEXT),
            (&mut self.note, MAX_NOTE),
        ] {
            *text = text.as_deref().and_then(|words| one_line(words, most));
        }
        for file in [
            &mut self.backdrop,
            &mut self.idle_picture,
            &mut self.alarm_picture,
            &mut self.alarm_clip,
            &mut self.voice_clip,
            &mut self.count_clip,
        ] {
            if !file.as_deref().is_some_and(files::is_plain_name) {
                *file = None;
            }
        }
        self.hotkey = Hotkey::parse(&self.hotkey).map_or_else(|| "Ctrl+Alt+L".to_owned(), |keys| keys.to_string());
        if self.credential != Credential::Pin {
            self.auto_unlock = false;
        }
        for folder in [&mut self.copy_dir, &mut self.capture_dir] {
            if folder.as_deref().is_some_and(|folder| folder.trim().is_empty()) {
                *folder = None;
            }
        }
        if self.bot_sealed.is_none() {
            self.bot_app = None;
        }
    }

    /// Remembers the name of a theme or sound that only another version has, until the owner picks one.
    fn keep_foreign(&mut self, name: &str, value: &str, known: bool) {
        if !known && !value.is_empty() {
            self.other.insert(name.to_owned(), value.into());
        }
    }

    /// Puts one group back to its defaults. Never touches the PIN or password, the alert link or the bot.
    pub fn reset(&mut self, group: SettingsGroup) {
        macro_rules! back {
            ($($field:ident),+ $(,)?) => {{ let usual = Self::default(); $(self.$field = usual.$field;)+ }};
        }
        match group {
            SettingsGroup::Security => {
                back!(attempts, countdown_seconds, expiry, auto_unlock, hide_typing, on_usb, on_unplugged);
            }
            SettingsGroup::Alarm => {
                back!(alarm_sound, alarm_volume, alarm_holds, alarm_rises, alarm_delay, photos);
                back!(tell_wrong_try, tell_touched, tell_locked, tell_unlocked, alert_name, alert_text, alert_ping);
                back!(camera_on, camera_device, capture_dir, send_photo, send_video, keep_recordings, copy_dir, keep_days);
            }
            SettingsGroup::CustomAlarm => {
                for name in ["alarmTone", "voice", "countSound"] {
                    self.other.remove(name);
                }
                back!(alarm_color, flash_color, alarm_flash, flashes_per_second, alarm_screens, alarm_monitors, alarm_picture);
                back!(alarm_headline, alarm_message, alarm_big_headline, alarm_number, alarm_tells, alarm_words_everywhere);
                back!(alarm_tone, alarm_clip, alarm_level, voice_level, alarm_waits, voice, voice_every, voice_clip, voice_text);
                back!(voice_name, voice_rate, count_sound, count_clip, count_clip_zero);
            }
            SettingsGroup::Monitors => back!(monitors, prompt_monitor, idle_picture, idle_seconds),
            SettingsGroup::Appearance => {
                self.other.remove("theme");
                back!(theme, accent, black_background, show_clock, show_date, backdrop, backdrop_dim, note);
                back!(clock_place, clock_hours, clock_seconds, text_size);
            }
            SettingsGroup::General => back!(keep_awake, remote_control, auto_lock_minutes, hotkey),
        }
        self.normalize();
    }
}

/// One line, no longer than this many UTF-16 units, or `None` if there's nothing in it.
fn one_line(text: &str, most: usize) -> Option<String> {
    let words: Vec<&str> = text.split(|letter: char| letter == ' ' || letter.is_control()).filter(|word| !word.is_empty()).collect();
    let mut left = most;
    let line: String = words
        .join(" ")
        .chars()
        .take_while(|letter| {
            let fits = left >= letter.len_utf16();
            left = left.saturating_sub(letter.len_utf16());
            fits
        })
        .collect();
    let line = line.trim_end_matches(' ');
    (!line.is_empty()).then(|| line.to_owned())
}

impl Home {
    /// The settings as they are on disk. A file that isn't JSON is kept aside as `vigil.json.damaged`, and the defaults used.
    pub fn load(&self) -> VigilConfig {
        let file = self.config_file();
        let bytes = match soltex_win::files::read_limited(&file, FILE_LIMIT) {
            Ok(bytes) => bytes,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    self.log(format!("Config unreadable: {error}"));
                }
                return VigilConfig::default();
            }
        };
        VigilConfig::parse(&String::from_utf8_lossy(&bytes)).unwrap_or_else(|error| {
            // The next save would replace it.
            self.log(format!("Settings file damaged: {error}"));
            let _ = fs::copy(&file, self.folder().join("vigil.json.damaged"));
            VigilConfig::default()
        })
    }

    /// What's saved now, for changing part of it. A file that can't be read counts as no news: saving over it would lose the PIN.
    pub fn latest(&self, had: &VigilConfig) -> VigilConfig {
        let saved = self.load();
        if saved.has_pin() || !had.has_pin() { saved } else { had.clone() }
    }

    /// Saves the settings. The old file is there until the new one is safely on the disk, so a power cut can't lose the PIN.
    pub fn save(&self, config: &mut VigilConfig) -> io::Result<()> {
        config.normalize();
        soltex_win::files::write_atomic(&self.config_file(), config.to_json().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use crate::tones::AlarmPreset;

    const IN_USE: &str = r#"{ "onboarded": true, "attempts": 1, "cameraOn": true,
        "pin": { "alg": "PBKDF2-SHA256", "iter": 600000, "salt": "AAAAAAAAAAAAAAAAAAAAAA==", "hash": "AAAA", "sealed": true },
        "alert": "sealed-link", "idleSeconds": 12 }"#;

    fn parse(json: &str) -> VigilConfig {
        VigilConfig::parse(json).unwrap()
    }

    #[test]
    fn new_owners_get_gentle_defaults() {
        let c = VigilConfig::default();
        assert_eq!((c.attempts, c.countdown_seconds, c.expiry), (3, 60, ExpiryAction::LockWindows));
        assert!(!c.camera_on && !c.remote_control && !c.onboarded);
        assert_eq!(c.alarm_volume, 100); // loud, on purpose; the setup asks
        assert_eq!(AlarmPreset::current(&c), Some(&tones::PRESETS[0]));
    }

    #[test]
    fn the_countdown_is_never_under_30_seconds() {
        for (wanted, kept) in [(0, 30), (29, 30), (-5, 30), (30, 30), (45, 45), (600, 600), (99_999, 600)] {
            assert_eq!(parse(&format!(r#"{{ "countdown": {wanted} }}"#)).countdown_seconds, kept);
        }
    }

    #[test]
    fn attempts_stay_in_range() {
        for (wanted, kept) in [(0, 1), (1, 1), (10, 10), (50, 10)] {
            assert_eq!(parse(&format!(r#"{{ "attempts": {wanted} }}"#)).attempts, kept);
        }
    }

    #[test]
    fn a_choice_this_version_does_not_know_never_costs_the_pin() {
        for expiry in [r#""Explode""#, "7", "null", r#"{"a":1}"#, "[1,2]"] {
            let c = parse(&format!(r#"{{ "expiry": {expiry}, "pin": {{ "iter": 1, "salt": "AAAA", "hash": "AAAA" }}, "attempts": 5 }}"#));
            assert!(c.has_pin());
            assert_eq!((c.attempts, c.expiry), (5, ExpiryAction::LockWindows), "{expiry}");
        }
        assert_eq!(parse(r#"{ "expiry": "signout" }"#).expiry, ExpiryAction::SignOut);
        assert_eq!(parse(r#"{ "expiry": "3" }"#).expiry, ExpiryAction::ShutDown);
    }

    #[test]
    fn neither_does_a_value_of_the_wrong_kind() {
        let c = parse(
            r#"{ "countdown": "soon", "attempts": 99999999999999, "alarmFlash": "yes", "monitors": 5, "note": 3, "countClipZero": "x", "autoLock": 2.7,
                "pin": { "iter": 1, "salt": "AAAA", "hash": "AAAA" } }"#,
        );
        assert!(c.has_pin() && c.alarm_flash && c.monitors.is_empty());
        assert_eq!((c.countdown_seconds, c.attempts, &c.note, c.count_clip_zero, c.auto_lock_minutes), (60, 10, &None, 10.0, 2));
        let saved: Value = serde_json::from_str(&c.to_json()).unwrap();
        assert_eq!((&saved["countdown"], &saved["alarmFlash"], &saved["monitors"]), (&60.into(), &true.into(), &Value::Array(vec![])));
        assert_eq!(parse("[1]"), VigilConfig::default());
        assert!(VigilConfig::parse("{").is_err());
    }

    #[test]
    fn nulls_and_nonsense_are_tidied() {
        let c = parse(
            r#"{ "theme": "nope", "accent": "zzz", "alarmColor": "12", "camera": null,
                "monitors": [ null, { "id": "" }, { "id": "x", "mode": "Leave" } ] }"#,
        );
        assert_eq!((c.theme.as_str(), &c.accent, &c.alarm_color, c.camera_device.as_str()), ("vigil", &None, &None, ""));
        assert_eq!(c.monitors, [MonitorSetting { id: "x".into(), name: String::new(), mode: MonitorMode::Leave }]);
        assert_eq!((c.monitor_mode("X"), c.monitor_mode("y")), (MonitorMode::Leave, MonitorMode::Black));
    }

    #[test]
    fn everything_survives_saving_and_loading() {
        let home = Scratch::new();
        let mut c = VigilConfig {
            onboarded: true,
            credential: Credential::Password,
            attempts: 4,
            countdown_seconds: 95,
            expiry: ExpiryAction::SignOut,
            alarm_sound: false,
            alarm_volume: 70,
            camera_on: true,
            prompt_monitor: Some("mon-1".into()),
            theme: "plum".into(),
            accent: Some("#FF8800".into()),
            alarm_color: Some("#1D4F9E".into()),
            black_background: true,
            show_clock: false,
            show_date: false,
            keep_awake: false,
            remote_control: true,
            idle_seconds: 25,
            keyboard: Some("4090409".into()),
            count_clip_zero: 7.5,
            monitors: vec![MonitorSetting { id: "mon-2".into(), name: "Two".into(), mode: MonitorMode::PowerOff }],
            ..Default::default()
        };
        home.save(&mut c).unwrap();
        assert_eq!(home.load(), c);
        // Words, not numbers, so a new choice can't shift old ones.
        assert!(fs::read_to_string(home.config_file()).unwrap().contains(r#""SignOut""#));
    }

    #[test]
    fn what_another_version_wrote_stays_in_the_file() {
        let mut c = parse(
            r#"{ "newThing": { "a": [1, 2] }, "voice": "Whisper", "alarmTone": "harp", "expiry": "Hibernate", "lights": true, "openRgb": "X:\\Rgb", "attempts": 2 }"#,
        );
        assert_eq!((c.voice, c.expiry, c.alarm_tone.as_str()), (tones::DEFAULT_VOICE, ExpiryAction::LockWindows, tones::DEFAULT));
        c.attempts = 4;
        c = parse(&c.to_json());
        let saved: Value = serde_json::from_str(&c.to_json()).unwrap();
        assert_eq!(saved["newThing"], serde_json::json!({ "a": [1, 2] }));
        for (name, value) in [("voice", "Whisper"), ("alarmTone", "harp"), ("expiry", "Hibernate"), ("openRgb", "X:\\Rgb")] {
            assert_eq!(saved[name], value);
        }
        assert_eq!((&saved["lights"], &saved["attempts"]), (&Value::Bool(true), &Value::from(4)));
        // Until the owner picks something else.
        c.voice = AlarmVoice::None;
        c.expiry = ExpiryAction::ShutDown;
        c.alarm_tone = "bell".into();
        let saved: Value = serde_json::from_str(&c.to_json()).unwrap();
        assert_eq!((&saved["voice"], &saved["expiry"], &saved["alarmTone"]), (&"None".into(), &"ShutDown".into(), &"bell".into()));
    }

    /// The earlier Vigil reads whole numbers only as whole numbers, and gives up on the file if one is anything else.
    #[test]
    fn the_file_has_the_shapes_every_version_reads() {
        let saved: Map<String, Value> = serde_json::from_str(&VigilConfig::default().to_json()).unwrap();
        for (name, value) in &saved {
            match name.as_str() {
                "attempts" | "countdown" | "secretLength" | "secondLength" | "alarmVolume" | "alarmDelay" | "flashesPerSecond"
                | "alarmLevel" | "voiceLevel" | "voiceEvery" | "voiceRate" | "photos" | "keepDays" | "backdropDim" | "textSize"
                | "autoLock" | "idleSeconds" => assert!(value.is_i64(), "{name}"),
                "countClipZero" => assert!(value.is_number()),
                "monitors" | "alarmMonitors" => assert!(value.is_array(), "{name}"),
                "credential" | "expiry" | "onUsb" | "onUnplugged" | "alarmScreens" | "voice" | "countSound" | "alertPing"
                | "clockPlace" | "clockHours" | "alarmTone" | "theme" | "hotkey" | "camera" => assert!(value.is_string(), "{name}"),
                "pin" | "secondPin" | "keyboard" | "flashColor" | "alarmPicture" | "alarmHeadline" | "alarmMessage" | "alarmClip"
                | "voiceClip" | "voiceText" | "voiceName" | "countClip" | "alertName" | "alertText" | "copyDir" | "promptMonitor"
                | "accent" | "alarmColor" | "backdrop" | "note" | "idlePicture" | "alert" | "bot" | "botApp" | "captureDir" => {
                    assert!(value.is_null(), "{name}")
                }
                _ => assert!(value.is_boolean(), "{name}"),
            }
        }
        assert_eq!(saved.len(), 85);
    }

    #[test]
    fn a_damaged_file_is_kept_to_look_at() {
        let home = Scratch::new();
        fs::write(home.config_file(), r#"{ "attempts": "#).unwrap();
        assert!(!home.load().has_pin());
        assert!(fs::read_to_string(home.folder().join("vigil.json.damaged")).unwrap().contains("attempts"));
        assert!(home.log_text().contains("Settings file damaged"));
    }

    #[test]
    fn a_file_that_can_not_be_read_never_replaces_a_pin() {
        let home = Scratch::new();
        let had = parse(IN_USE);
        assert_eq!(home.latest(&had), had);
        fs::write(home.config_file(), "nonsense").unwrap();
        assert_eq!(home.latest(&had), had);
        fs::write(home.config_file(), format!("\u{feff}{}", IN_USE.replace("12", "15"))).unwrap();
        assert_eq!(home.latest(&had).idle_seconds, 15);
        assert_eq!(home.latest(&VigilConfig::default()).idle_seconds, 15);
    }

    #[test]
    fn a_customized_alarm_stays_within_reason() {
        let c = parse(
            r#"{ "flashesPerSecond": 9, "flashColor": "nope", "alarmHeadline": "  Smile!\n\tYou're  on camera ", "alarmMessage": "   ", "voiceRate": 99,
                "countClipZero": 400, "alarmScreens": "Sideways", "alarmMonitors": [null, "", "TV"], "alarmClip": "..\\..\\secret.mp3",
                "voiceClip": "C:\\Windows\\Media\\tada.wav", "countClip": "..", "alarmPicture": "mine.png" }"#,
        );
        assert_eq!((c.flashes_per_second, &c.flash_color, c.voice_rate, c.count_clip_zero), (2, &None, 5, 25.0));
        assert_eq!((c.alarm_headline.as_deref(), &c.alarm_message), (Some("Smile! You're on camera"), &None));
        assert_eq!((c.alarm_screens, c.alarm_monitors.as_slice()), (AlarmScreens::All, &["TV".to_owned()][..]));
        assert_eq!((&c.alarm_clip, &c.voice_clip, &c.count_clip), (&None, &None, &None)); // a name in Vigil's own folder or nothing
        assert_eq!(c.alarm_picture.as_deref(), Some("mine.png"));
        let long = |letter: &str| parse(&format!(r#"{{ "alarmHeadline": "{}" }}"#, letter.repeat(500))).alarm_headline.unwrap();
        assert_eq!(long("x").len(), MAX_HEADLINE);
        assert_eq!(long("😀").chars().count(), MAX_HEADLINE / 2); // counted as Windows does, and never half of one
        assert_eq!(long(&format!("{} ", "y".repeat(59))).len(), 59); // cut at a space, without the space
    }

    #[test]
    fn everything_new_stays_in_range() {
        let c = parse(
            r#"{ "alarmTone": "nope", "alarmLevel": 1, "voiceLevel": 900, "voiceEvery": 1, "alarmDelay": 99, "photos": 40, "keepDays": -3, "copyDir": "  ",
                "backdropDim": 400, "textSize": 137, "autoLock": 9999, "hotkey": "L", "note": "Back\nat 3", "credential": "Password", "autoUnlock": true,
                "idlePicture": "..\\\\x.png" }"#,
        );
        assert_eq!(c.alarm_tone, tones::DEFAULT);
        assert_eq!((c.alarm_level, c.voice_level, c.voice_every, c.alarm_delay, c.photos, c.keep_days), (10, 100, 3, 15, 5, 0));
        assert_eq!((c.backdrop_dim, c.text_size, c.auto_lock_minutes, c.hotkey.as_str()), (90, 125, 240, "Ctrl+Alt+L"));
        assert_eq!((c.note.as_deref(), &c.copy_dir, &c.idle_picture), (Some("Back at 3"), &None, &None));
        assert!(!c.auto_unlock); // a PIN thing
    }

    #[test]
    fn resetting_a_group_leaves_the_rest_and_the_pin_alone() {
        for group in SettingsGroup::ALL {
            let mut c = parse(IN_USE);
            c.theme = "ember".into();
            c.show_clock = false;
            c.monitors.push(MonitorSetting { id: "m".into(), name: String::new(), mode: MonitorMode::Leave });
            c.keep_awake = false;
            c.alarm_headline = Some("Hi".into());
            c.alarm_color = Some("#00FF00".into());
            c.alarm_screens = AlarmScreens::Main;
            c.count_sound = CountSound::None;
            let pin = c.pin.clone();
            c.reset(group);
            assert_eq!((&c.pin, c.alert_sealed.as_deref(), c.credential, c.onboarded), (&pin, Some("sealed-link"), Credential::Pin, true));
            assert_eq!(c.attempts, if group == SettingsGroup::Security { 3 } else { 1 });
            assert_eq!(!c.camera_on, group == SettingsGroup::Alarm);
            assert_eq!(c.monitors.is_empty(), group == SettingsGroup::Monitors);
            assert_eq!(c.theme, if group == SettingsGroup::Appearance { "vigil" } else { "ember" });
            assert_eq!(c.keep_awake, group == SettingsGroup::General);
            let sounds_as_new = c.count_sound == VigilConfig::default().count_sound;
            let alarm_as_new =
                c.alarm_headline.is_none() && c.alarm_color.is_none() && c.alarm_screens == AlarmScreens::All && sounds_as_new;
            assert_eq!(alarm_as_new, group == SettingsGroup::CustomAlarm);
        }
    }
}

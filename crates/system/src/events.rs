//! What Microsoft Defender wrote in its event log lately. The paths of files and programs in it are never read.

use std::ffi::c_void;
use std::time::SystemTime;

use soltex_win::wide;
use windows::Win32::System::EventLog::{
    EVT_HANDLE, EVT_VARIANT, EvtClose, EvtCreateRenderContext, EvtNext, EvtQuery, EvtQueryChannelPath, EvtQueryReverseDirection, EvtRender,
    EvtRenderContextValues, EvtRenderEventValues, EvtVarTypeFileTime, EvtVarTypeString, EvtVarTypeUInt16,
};
use windows::core::{PCWSTR, w};

use crate::outcome::{Error, Severity};
use crate::stamp;

/// The newest this many are shown, repeats counted as one.
const SHOWN: usize = 24;
/// Never look at more than this many, however busy the week was.
const EXAMINED: usize = 2_000;

const FAILED: &str = "Windows did not share recent events right now. Windows Security › Protection history shows them.";
const RECORDED: &str = "Recorded by the Microsoft Defender Operational event log.";

/// One thing Microsoft Defender did or noticed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefenderEvent {
    pub at: SystemTime,
    pub severity: Severity,
    pub title: &'static str,
    pub detail: String,
    /// How many times in a row it happened; `at` is the latest.
    pub count: usize,
}

struct Kind {
    id: u16,
    severity: Severity,
    title: &'static str,
    detail: Detail,
}

enum Detail {
    Says(&'static str),
    /// The first name of each group that has a value. Defender names the same thing differently from event to event.
    Fields(&'static [&'static [&'static str]]),
}

const fn kind(id: u16, severity: Severity, title: &'static str, detail: Detail) -> Kind {
    Kind { id, severity, title, detail }
}

const THREAT: &[&str] = &["Threat Name"];
const LEVEL: &[&str] = &["Severity Name"];
const ACTION: &[&str] = &["Action Name", "Cleaning Action"];
const PROBLEM: &[&str] = &["Error Description", "Error Code"];

const SCAN: Detail = Detail::Fields(&[&["Scan Type"], &["Scan Parameters"]]);
const FOUND: Detail = Detail::Fields(&[THREAT, LEVEL, &["Category Name"], &["Source Name", "Detection Source"]]);
const CLEANED: Detail = Detail::Fields(&[THREAT, ACTION, LEVEL]);
const NOT_CLEANED: Detail = Detail::Fields(&[THREAT, ACTION, PROBLEM]);
const BROKE: Detail = Detail::Fields(&[&["Feature Name", "Feature"], &["Failure Type", "Reason"], PROBLEM]);
const TURNED_OFF: Detail = Detail::Says("Windows reports that a protection component is disabled.");

const KINDS: [Kind; 19] = {
    use Severity::{Caution, Critical, Information};
    [
        kind(1000, Information, "Scan started", SCAN),
        kind(1001, Information, "Scan completed", SCAN),
        kind(1002, Caution, "Scan cancelled", SCAN),
        kind(1006, Critical, "Threat detected", FOUND),
        kind(1007, Information, "Threat action completed", CLEANED),
        kind(1008, Caution, "Threat action incomplete", NOT_CLEANED),
        kind(1015, Critical, "Suspicious behavior detected", FOUND),
        kind(1116, Critical, "Threat detected", FOUND),
        kind(1117, Information, "Threat action completed", CLEANED),
        kind(1118, Caution, "Threat action incomplete", NOT_CLEANED),
        kind(1119, Critical, "Threat action critically failed", NOT_CLEANED),
        kind(3002, Caution, "Real-time protection failed", BROKE),
        kind(
            3007,
            Information,
            "Real-time protection recovered",
            Detail::Says("Windows reports that the real-time protection component restarted."),
        ),
        kind(5000, Information, "Real-time protection enabled", Detail::Says("Windows reports that real-time protection is enabled.")),
        kind(5001, Caution, "Real-time protection disabled", TURNED_OFF),
        kind(
            5007,
            Caution,
            "Protection configuration changed",
            Detail::Says("Review the change in Windows Security if it was not expected."),
        ),
        kind(5008, Critical, "Antimalware engine failed", BROKE),
        kind(5012, Critical, "Antivirus scanning disabled", TURNED_OFF),
        kind(
            5013,
            Caution,
            "Tamper protection blocked a change",
            Detail::Says("Windows rejected a Defender setting change while tamper protection was active."),
        ),
    ]
};

/// Every field read, apart from the number and the time. None of them holds a path or a user name.
const FIELDS: [&str; 15] = [
    "Threat Name",
    "Severity Name",
    "Category Name",
    "Source Name",
    "Detection Source",
    "Action Name",
    "Cleaning Action",
    "Error Description",
    "Error Code",
    "Scan Type",
    "Scan Parameters",
    "Feature Name",
    "Feature",
    "Failure Type",
    "Reason",
];

fn describe(id: u16, at: SystemTime, field: impl Fn(&str) -> String) -> Option<DefenderEvent> {
    let kind = KINDS.iter().find(|kind| kind.id == id)?;
    let detail = match kind.detail {
        Detail::Says(text) => text.to_owned(),
        Detail::Fields(groups) => {
            let value = |names: &&[&str]| names.iter().map(|name| tidy(&field(name), 120)).find(|value| !value.is_empty());
            let text = groups.iter().filter_map(value).collect::<Vec<_>>().join(" · ");
            if text.is_empty() { RECORDED.to_owned() } else { tidy(&text, 360) }
        }
    };
    Some(DefenderEvent { at, severity: kind.severity, title: kind.title, detail, count: 1 })
}

fn tidy(text: &str, limit: usize) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    text.trim().chars().take(limit).collect()
}

/// Windows changes its own Defender settings many times a day; one line a run is enough.
fn add(events: &mut Vec<DefenderEvent>, event: DefenderEvent) -> bool {
    if let Some(last) = events.last_mut()
        && (last.title, &last.detail) == (event.title, &event.detail)
    {
        last.count += 1;
        return true;
    }
    if events.len() == SHOWN {
        return false;
    }
    events.push(event);
    true
}

struct Handle(EVT_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = EvtClose(self.0);
        }
    }
}

/// The last seven days, newest first. Slow: call from a worker thread.
pub(crate) fn recent() -> Result<Vec<DefenderEvent>, Error> {
    read().map_err(|_| Error::problem(FAILED))
}

fn read() -> windows::core::Result<Vec<DefenderEvent>> {
    const WEEK: u32 = 7 * 24 * 60 * 60 * 1000;
    let ids = KINDS.iter().map(|kind| format!("EventID={}", kind.id)).collect::<Vec<_>>().join(" or ");
    let query = wide(format!("*[System[({ids}) and TimeCreated[timediff(@SystemTime) <= {WEEK}]]]"));
    let channel = w!("Microsoft-Windows-Windows Defender/Operational");
    let set = Handle(unsafe { EvtQuery(None, channel, PCWSTR(query.as_ptr()), EvtQueryChannelPath.0 | EvtQueryReverseDirection.0) }?);

    let paths: Vec<_> = ["Event/System/EventID".to_owned(), "Event/System/TimeCreated/@SystemTime".to_owned()]
        .into_iter()
        .chain(FIELDS.iter().map(|field| format!("Event/EventData/Data[@Name='{field}']")))
        .map(wide)
        .collect();
    let paths: Vec<_> = paths.iter().map(|path| PCWSTR(path.as_ptr())).collect();
    let context = Handle(unsafe { EvtCreateRenderContext(Some(&paths), EvtRenderContextValues.0) }?);

    let mut events = Vec::new();
    let mut buffer = Vec::new();
    let mut examined = 0;
    loop {
        let (mut batch, mut count) = ([0isize; 32], 0);
        // It ends with an error that says there is nothing more; whatever was read up to then counts.
        if unsafe { EvtNext(set.0, &mut batch, 2_000, 0, &mut count) }.is_err() {
            return Ok(events);
        }
        let batch: Vec<_> = batch[..count as usize].iter().map(|event| Handle(EVT_HANDLE(*event))).collect();
        for event in &batch {
            examined += 1;
            let Some(event) = render(&context, event, &mut buffer) else { continue };
            if !add(&mut events, event) || examined >= EXAMINED {
                return Ok(events);
            }
        }
    }
}

/// `buffer` is reused; eight-byte steps keep the values in it aligned.
fn render(context: &Handle, event: &Handle, buffer: &mut Vec<u64>) -> Option<DefenderEvent> {
    let (mut used, mut count) = (0, 0);
    for _ in 0..2 {
        let size = (buffer.len() * 8) as u32;
        let target = Some(buffer.as_mut_ptr().cast::<c_void>());
        let rendered = unsafe { EvtRender(Some(context.0), event.0, EvtRenderEventValues.0, size, target, &mut used, &mut count) };
        if rendered.is_ok() {
            // SAFETY: Windows filled the buffer with this many values, whose texts lie in the same buffer.
            let values = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<EVT_VARIANT>(), count as usize) };
            return from_values(values);
        }
        *buffer = vec![0; (used as usize).div_ceil(8).max(512)];
    }
    None
}

fn from_values(values: &[EVT_VARIANT]) -> Option<DefenderEvent> {
    let ([id, at], fields) = values.split_first_chunk::<2>()?;
    if id.Type != EvtVarTypeUInt16.0 as u32 || at.Type != EvtVarTypeFileTime.0 as u32 {
        return None;
    }
    // SAFETY: the type of each value says which member is set.
    let (id, at) = unsafe { (id.Anonymous.UInt16Val, stamp::from_steps(at.Anonymous.FileTimeVal)) };
    describe(id, at, |name| {
        let value = FIELDS.iter().position(|field| *field == name).and_then(|index| fields.get(index));
        match value {
            Some(value) if value.Type == EvtVarTypeString.0 as u32 => unsafe { value.Anonymous.StringVal.to_string() }.unwrap_or_default(),
            _ => String::new(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: u16, fields: &[(&str, &str)]) -> DefenderEvent {
        describe(id, SystemTime::UNIX_EPOCH, |name| {
            assert!(FIELDS.contains(&name), "{name} is never read");
            fields.iter().find(|(field, _)| *field == name).map_or(String::new(), |(_, value)| (*value).to_owned())
        })
        .unwrap()
    }

    #[test]
    fn a_detection_says_what_and_how_bad() {
        let found = event(
            1116,
            &[
                ("Threat Name", "Virus:DOS/EICAR_Test_File"),
                ("Severity Name", "Severe"),
                ("Category Name", "Virus"),
                ("Source Name", "Real-Time Protection"),
                ("Path", r"file:_C:\private\eicar.txt"),
                ("Process Name", r"C:\private\browser.exe"),
            ],
        );
        assert_eq!((found.severity, found.title), (Severity::Critical, "Threat detected"));
        assert_eq!(found.detail, "Virus:DOS/EICAR_Test_File · Severe · Virus · Real-Time Protection");
    }

    #[test]
    fn every_name_defender_uses_for_a_field_is_known() {
        let details = [
            (1015, vec![("Threat Name", "Trojan"), ("Detection Source", "System")], "Trojan · System"),
            (1007, vec![("Threat Name", "Trojan"), ("Cleaning Action", "Quarantine")], "Trojan · Quarantine"),
            (
                1118,
                vec![("Threat Name", "Trojan"), ("Error Code", "0x80508023"), ("Error Description", "Not found. ")],
                "Trojan · Not found.",
            ),
            (
                3002,
                vec![("Feature Name", "On Access"), ("Reason", "It stopped."), ("Error Code", "0x8007")],
                "On Access · It stopped. · 0x8007",
            ),
            (1002, vec![("Scan Type", "Antimalware"), ("Scan Parameters", "Quick Scan")], "Antimalware · Quick Scan"),
        ];
        for (id, fields, detail) in details {
            assert_eq!(event(id, &fields).detail, detail);
        }
    }

    #[test]
    fn a_change_of_settings_never_shows_the_change() {
        let changed = event(5007, &[("New Value", r"HKLM\private = 1"), ("Old Value", "secret")]);
        assert_eq!(changed.severity, Severity::Caution);
        assert_eq!(changed.detail, "Review the change in Windows Security if it was not expected.");
    }

    #[test]
    fn details_are_tidy_and_short() {
        assert_eq!(event(1116, &[]).detail, RECORDED);
        let long = "x".repeat(500);
        let found =
            event(1116, &[("Threat Name", &long), ("Severity Name", "High\r\nest"), ("Category Name", &long), ("Source Name", &long)]);
        assert_eq!(found.detail.chars().count(), 360);
        assert!(found.detail.contains("High  est") && !found.detail.contains(['\r', '\n']));
        assert!(describe(42, SystemTime::UNIX_EPOCH, |_| String::new()).is_none());
    }

    #[test]
    fn repeats_become_one_line() {
        let mut events = Vec::new();
        for id in [5007, 5007, 5007, 1001, 5007] {
            assert!(add(&mut events, event(id, &[])));
        }
        assert_eq!(
            events.iter().map(|e| (e.title, e.count)).collect::<Vec<_>>(),
            [("Protection configuration changed", 3), ("Scan completed", 1), ("Protection configuration changed", 1)]
        );
        let mut many = Vec::new();
        let added = (0..100).take_while(|i| add(&mut many, event(if i % 2 == 0 { 1000 } else { 1001 }, &[]))).count();
        assert_eq!((added, many.len()), (SHOWN, SHOWN));
    }

    /// Read by hand: `cargo test -p soltex-system -- --ignored --nocapture real_`
    #[test]
    #[ignore = "reads this PC's event log"]
    fn real_events() {
        let started = std::time::Instant::now();
        let events = recent().unwrap();
        println!("{} lines in {:?}", events.len(), started.elapsed());
        for event in &events {
            println!("{} x{} {:?} {} — {}", stamp::format(event.at), event.count, event.severity, event.title, event.detail);
        }
        assert!(events.len() <= SHOWN && events.is_sorted_by_key(|event| std::cmp::Reverse(event.at)));
    }
}

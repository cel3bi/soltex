//! Windows' own counters, and the readings made from two looks at them.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Instant, SystemTime};

use soltex_win::{paths, wide};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{FILETIME, STATUS_INFO_LENGTH_MISMATCH};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_ROW2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetSystemTimes};
use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;
use windows::core::PCWSTR;

/// The list holds this many of the busiest apps.
const PROCESSES: usize = 8;
const NAME_LENGTH: usize = 80;

/// The latest numbers. Every one that Windows didn't give is `None`; the others still count.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Readings {
    /// `None` until the first reading.
    pub taken: Option<SystemTime>,
    /// Percent.
    pub cpu: Option<f64>,
    pub memory: Option<Memory>,
    /// The drive Windows is on.
    pub storage: Option<Storage>,
    /// `None` without a connection.
    pub network: Option<Network>,
    /// The busiest first. `None` unless somebody watches [`Detail::Processes`](crate::Detail), and until they are counted.
    pub processes: Option<Vec<Process>>,
    pub history: crate::History,
}

/// In bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub used: u64,
    pub total: u64,
}

/// In bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Storage {
    /// `C:`
    pub drive: String,
    pub free: u64,
    pub total: u64,
}

/// Bytes a second, over every adapter in use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Network {
    pub download: u64,
    pub upload: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub id: u32,
    pub name: String,
    /// Percent of the whole processor.
    pub cpu: f64,
    /// Bytes in use (working set).
    pub memory: u64,
}

impl Memory {
    pub fn percent(&self) -> f64 {
        percent(self.used, self.total)
    }
}

impl Storage {
    pub fn percent_used(&self) -> f64 {
        percent(self.total.saturating_sub(self.free), self.total)
    }
}

fn percent(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { (part as f64 / whole as f64 * 100.0).clamp(0.0, 100.0) }
}

/// Counters since the PC started, in 100-nanosecond steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessorTimes {
    pub idle: u64,
    /// Idle time included.
    pub total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Adapter {
    pub id: u64,
    pub received: u64,
    pub sent: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessTimes {
    pub id: u32,
    /// Tells two processes apart that had the same id one after the other.
    pub started: u64,
    /// Processor time in 100-nanosecond steps.
    pub used: u64,
    pub memory: u64,
    pub name: String,
}

pub(crate) trait Source: Send {
    fn processor(&mut self) -> Option<ProcessorTimes>;
    fn processors(&mut self) -> u32;
    fn memory(&mut self) -> Option<Memory>;
    fn storage(&mut self) -> Option<Storage>;
    /// The adapters in use; empty without a connection.
    fn adapters(&mut self) -> Vec<Adapter>;
    fn processes(&mut self) -> Option<Vec<ProcessTimes>>;
}

/// Remembers the last look at the counters.
#[derive(Default)]
pub(crate) struct Meter {
    totals: Option<Totals>,
    processes: Option<Busy>,
}

struct Totals {
    at: Instant,
    processor: Option<ProcessorTimes>,
    adapters: Vec<Adapter>,
}

struct Busy {
    at: Instant,
    /// Start and processor time by process id.
    times: HashMap<u32, (u64, u64)>,
}

impl Meter {
    /// Forgets the last look, so a pause isn't averaged into the next reading.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Everything but the processes and the history. `None` for the first look, which has nothing to compare with.
    pub(crate) fn totals(&mut self, source: &mut dyn Source, now: Instant) -> Option<Readings> {
        let next = Totals { at: now, processor: source.processor(), adapters: source.adapters() };
        let last = self.totals.replace(next)?;
        let next = self.totals.as_ref()?;
        let seconds = now.duration_since(last.at).as_secs_f64();
        Some(Readings {
            taken: Some(SystemTime::now()),
            cpu: last.processor.zip(next.processor).and_then(|(last, next)| busy_percent(last, next)),
            memory: source.memory(),
            storage: source.storage(),
            network: speed(&last.adapters, &next.adapters, seconds),
            processes: None,
            history: crate::History::default(),
        })
    }

    /// `None` for the first look, and when Windows didn't answer.
    pub(crate) fn processes(&mut self, source: &mut dyn Source, now: Instant) -> Option<Vec<Process>> {
        let Some(found) = source.processes() else {
            self.processes = None;
            return None;
        };
        let times = found.iter().map(|p| (p.id, (p.started, p.used))).collect();
        let last = self.processes.replace(Busy { at: now, times })?;
        let seconds = now.duration_since(last.at).as_secs_f64();
        let share = 100.0 / f64::from(source.processors().max(1));
        let mut processes: Vec<_> = found
            .into_iter()
            .map(|process| {
                // One that started since the last look has used all its time since then.
                let before = last.times.get(&process.id).filter(|(started, _)| *started == process.started).map_or(0, |(_, used)| *used);
                let used = process.used.saturating_sub(before) as f64 / 1e7;
                let cpu = if seconds > 0.0 { (used / seconds * share).clamp(0.0, 100.0) } else { 0.0 };
                Process { id: process.id, name: process.name, cpu, memory: process.memory }
            })
            .collect();
        processes.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.memory.cmp(&a.memory)).then(a.id.cmp(&b.id)));
        processes.truncate(PROCESSES);
        Some(processes)
    }

    pub(crate) fn forget_processes(&mut self) {
        self.processes = None;
    }
}

fn busy_percent(last: ProcessorTimes, next: ProcessorTimes) -> Option<f64> {
    let total = next.total.checked_sub(last.total).filter(|total| *total > 0)?;
    let idle = next.idle.checked_sub(last.idle)?;
    Some(percent(total.saturating_sub(idle), total))
}

fn speed(last: &[Adapter], next: &[Adapter], seconds: f64) -> Option<Network> {
    if next.is_empty() || seconds <= 0.0 {
        return None;
    }
    // An adapter that was just connected or started counting again adds nothing until the next look.
    let moved = next.iter().filter_map(|now| last.iter().find(|before| before.id == now.id).map(|before| (before, now)));
    let (received, sent) = moved.fold((0, 0), |(received, sent), (before, now)| {
        (received + now.received.saturating_sub(before.received), sent + now.sent.saturating_sub(before.sent))
    });
    let rate = |bytes: u64| (bytes as f64 / seconds).round() as u64;
    Some(Network { download: rate(received), upload: rate(sent) })
}

/// A name safe to show: no control characters, no `.exe`, not endless.
fn plain_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim();
    let end = name.len().saturating_sub(4);
    let name = if end > 0 && name.is_char_boundary(end) && name[end..].eq_ignore_ascii_case(".exe") { &name[..end] } else { name };
    if name.is_empty() { "Unavailable".to_owned() } else { name.chars().take(NAME_LENGTH).collect() }
}

/// This PC.
pub(crate) struct Pc {
    root: PathBuf,
    /// Room for the process table, kept while the list is open. Eight-byte steps keep it aligned.
    table: Vec<u64>,
}

impl Pc {
    pub(crate) fn new() -> Self {
        let windows = paths::windows();
        Self { root: windows.ancestors().last().unwrap_or(&windows).to_path_buf(), table: Vec::new() }
    }
}

impl Source for Pc {
    fn processor(&mut self) -> Option<ProcessorTimes> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        let steps = |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
        // Windows counts idle time as kernel time.
        Some(ProcessorTimes { idle: steps(idle), total: steps(kernel).checked_add(steps(user))? })
    }

    fn processors(&mut self) -> u32 {
        processors()
    }

    fn memory(&mut self) -> Option<Memory> {
        memory()
    }

    fn storage(&mut self) -> Option<Storage> {
        let path = wide(&self.root);
        let (mut free, mut total) = (0, 0);
        unsafe { GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut free), Some(&mut total), None) }.ok()?;
        (total > 0).then(|| Storage {
            drive: self.root.display().to_string().trim_end_matches('\\').to_owned(),
            free: free.min(total),
            total,
        })
    }

    fn adapters(&mut self) -> Vec<Adapter> {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
            return Vec::new();
        }
        // SAFETY: Windows gave a table with this many rows; it is copied out before it is freed.
        let adapters = unsafe { in_use(std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)) };
        unsafe { FreeMibTable(table.cast()) };
        adapters
    }

    fn processes(&mut self) -> Option<Vec<ProcessTimes>> {
        const TRIES: usize = 6;
        for _ in 0..TRIES {
            let size = self.table.len() * 8;
            let mut needed = 0;
            let status = unsafe {
                NtQuerySystemInformation(SystemProcessInformation, self.table.as_mut_ptr().cast::<c_void>(), size as u32, &mut needed)
            };
            if status.is_ok() {
                return Some(process_table(&self.table));
            }
            if status != STATUS_INFO_LENGTH_MISMATCH {
                break;
            }
            // More may start before the next try.
            self.table = vec![0; (needed as usize).max(size).div_ceil(8) + 8 * 1024];
        }
        None
    }
}

pub(crate) fn processors() -> u32 {
    unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1)
}

pub(crate) fn memory() -> Option<Memory> {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    let total = status.ullTotalPhys;
    (total > 0).then(|| Memory { used: total.saturating_sub(status.ullAvailPhys), total })
}

/// The adapters that carry this PC's traffic. A VPN or a virtual switch counts the same bytes again as the adapter it runs
/// over, so only real adapters count, and the others only when there is no real one.
fn in_use(rows: &[MIB_IF_ROW2]) -> Vec<Adapter> {
    const HARDWARE: u8 = 1;
    const FILTER: u8 = 2;
    let up = || rows.iter().filter(|row| row.OperStatus == IfOperStatusUp && row.Type != IF_TYPE_SOFTWARE_LOOPBACK);
    let flags = |row: &MIB_IF_ROW2| row.InterfaceAndOperStatusFlags._bitfield;
    let adapter = |row: &MIB_IF_ROW2| Adapter {
        // SAFETY: both views of the union are the same eight bytes.
        id: unsafe { row.InterfaceLuid.Value },
        received: row.InOctets,
        sent: row.OutOctets,
    };
    let real: Vec<_> = up().filter(|row| flags(row) & (HARDWARE | FILTER) == HARDWARE).map(adapter).collect();
    if real.is_empty() { up().filter(|row| flags(row) & FILTER == 0).map(adapter).collect() } else { real }
}

fn process_table(table: &[u64]) -> Vec<ProcessTimes> {
    let (start, size) = (table.as_ptr().cast::<u8>(), table.len() * 8);
    let mut found = Vec::with_capacity(400);
    let mut offset = 0;
    while offset + size_of::<SYSTEM_PROCESS_INFORMATION>() <= size {
        // SAFETY: the entry lies inside the table, which Windows filled; its name points into the same table.
        let entry = unsafe { start.add(offset).cast::<SYSTEM_PROCESS_INFORMATION>().read_unaligned() };
        let id = entry.UniqueProcessId.0 as usize as u32;
        // Process 0 stands for the idle time.
        if id != 0 {
            // Start, user and kernel time sit 24, 32 and 40 bytes into the part the SDK keeps quiet about.
            let time = |at: usize| entry.Reserved1[at..at + 8].try_into().map_or(0, u64::from_le_bytes);
            let name = entry.ImageName;
            let name = if name.Buffer.is_null() {
                String::new()
            } else {
                String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name.Buffer.0, usize::from(name.Length) / 2) })
            };
            found.push(ProcessTimes {
                id,
                started: time(24),
                used: time(32).saturating_add(time(40)),
                memory: entry.WorkingSetSize as u64,
                name: plain_name(&name),
            });
        }
        if entry.NextEntryOffset == 0 {
            break;
        }
        offset += entry.NextEntryOffset as usize;
    }
    found
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use super::*;

    /// Counters that move by the same amount at every look.
    #[derive(Default)]
    pub(crate) struct Steady {
        pub(crate) looks: u64,
        pub(crate) process_looks: u64,
    }

    impl Source for Steady {
        fn processor(&mut self) -> Option<ProcessorTimes> {
            self.looks += 1;
            Some(ProcessorTimes { idle: self.looks * 75, total: self.looks * 100 })
        }
        fn processors(&mut self) -> u32 {
            4
        }
        fn memory(&mut self) -> Option<Memory> {
            Some(Memory { used: 3 << 30, total: 4 << 30 })
        }
        fn storage(&mut self) -> Option<Storage> {
            Some(Storage { drive: "C:".into(), free: 25, total: 100 })
        }
        fn adapters(&mut self) -> Vec<Adapter> {
            vec![Adapter { id: 1, received: self.looks * 1_000, sent: self.looks * 500 }]
        }
        fn processes(&mut self) -> Option<Vec<ProcessTimes>> {
            self.process_looks += 1;
            Some(vec![process(7, 1, self.process_looks * 10_000_000, "app")])
        }
    }

    fn process(id: u32, started: u64, used: u64, name: &str) -> ProcessTimes {
        ProcessTimes { id, started, used, memory: u64::from(id) * 1_000, name: name.into() }
    }

    /// Gives these process lists one after the other.
    struct Lists(Vec<Option<Vec<ProcessTimes>>>);

    impl Source for Lists {
        fn processor(&mut self) -> Option<ProcessorTimes> {
            None
        }
        fn processors(&mut self) -> u32 {
            4
        }
        fn memory(&mut self) -> Option<Memory> {
            None
        }
        fn storage(&mut self) -> Option<Storage> {
            None
        }
        fn adapters(&mut self) -> Vec<Adapter> {
            Vec::new()
        }
        fn processes(&mut self) -> Option<Vec<ProcessTimes>> {
            self.0.remove(0)
        }
    }

    #[test]
    fn processor_use_is_what_was_not_idle() {
        let times = |idle, total| ProcessorTimes { idle, total };
        assert_eq!(busy_percent(times(100, 800), times(140, 1_000)), Some(80.0));
        // Counters that went back or stood still say nothing.
        assert_eq!(busy_percent(times(100, 800), times(99, 1_000)), None);
        assert_eq!(busy_percent(times(100, 800), times(100, 800)), None);
        assert_eq!(busy_percent(times(100, 800), times(100, 700)), None);
        assert_eq!(busy_percent(times(0, 0), times(500, 400)), Some(0.0));
    }

    #[test]
    fn network_speed_is_per_second_and_skips_new_adapters() {
        let adapter = |id, received, sent| Adapter { id, received, sent };
        let last = [adapter(1, 1_000, 100), adapter(2, 9_000, 0)];
        let next = [adapter(1, 2_000, 200), adapter(2, 8_000, 50), adapter(3, 50_000_000, 0)];
        assert_eq!(speed(&last, &next, 0.5), Some(Network { download: 2_000, upload: 300 }));
        assert_eq!(speed(&last, &next, 0.0), None);
        assert_eq!(speed(&last, &[], 1.0), None);
        assert_eq!(speed(&[], &next, 1.0), Some(Network::default()));
    }

    #[test]
    fn a_vpn_is_not_counted_on_top_of_the_adapter_it_uses() {
        let row = |id, flags, kind, up| {
            let mut row = MIB_IF_ROW2 { Type: kind, InOctets: id, ..Default::default() };
            row.InterfaceLuid.Value = id;
            row.InterfaceAndOperStatusFlags._bitfield = flags;
            row.OperStatus.0 = if up { 1 } else { 2 };
            row
        };
        let ids = |rows: &[MIB_IF_ROW2]| in_use(rows).iter().map(|a| a.id).collect::<Vec<_>>();
        let (cable, filter, vpn) = (row(1, 0b101, 6, true), row(2, 0b111, 6, true), row(3, 0, 53, true));
        let (loopback, unplugged) = (row(4, 0, 24, true), row(5, 0b101, 6, false));
        assert_eq!(ids(&[cable, filter, vpn, loopback, unplugged]), [1]);
        assert_eq!(ids(&[vpn, loopback, unplugged, row(6, 0b10, 6, true)]), [3]);
        assert!(ids(&[loopback, unplugged]).is_empty());
    }

    #[test]
    fn processes_are_measured_against_the_whole_processor() {
        let start = Instant::now();
        let mut lists = Lists(vec![
            Some(vec![process(1, 1, 20_000_000, "old"), process(2, 5, 90_000_000, "gone"), process(3, 1, 7, "idle")]),
            // Process 2 is a new one with a used id.
            Some(vec![process(1, 1, 30_000_000, "old"), process(2, 6, 20_000_000, "new"), process(3, 1, 7, "idle")]),
            None,
            Some(vec![process(1, 1, 90_000_000, "old")]),
        ]);
        let mut meter = Meter::default();
        assert_eq!(meter.processes(&mut lists, start), None);
        let found = meter.processes(&mut lists, start + Duration::from_secs(1)).unwrap();
        let names: Vec<_> = found.iter().map(|p| (p.name.as_str(), p.cpu)).collect();
        assert_eq!(names, [("new", 50.0), ("old", 25.0), ("idle", 0.0)]);
        // After a failure it starts over instead of comparing with an old look.
        assert_eq!(meter.processes(&mut lists, start + Duration::from_secs(2)), None);
        assert_eq!(meter.processes(&mut lists, start + Duration::from_secs(3)), None);
    }

    #[test]
    fn only_the_busiest_processes_are_listed() {
        let list = |used: u64| Some((1..=20).map(|id| process(id, 1, used * u64::from(id), "app")).collect());
        let mut lists = Lists(vec![list(0), list(100_000)]);
        let (mut meter, start) = (Meter::default(), Instant::now());
        meter.processes(&mut lists, start);
        let found = meter.processes(&mut lists, start + Duration::from_secs(1)).unwrap();
        assert_eq!(found.iter().map(|p| p.id).collect::<Vec<_>>(), [20, 19, 18, 17, 16, 15, 14, 13]);
    }

    #[test]
    fn the_first_look_has_no_readings() {
        let (mut meter, mut source, start) = (Meter::default(), Steady::default(), Instant::now());
        assert_eq!(meter.totals(&mut source, start), None);
        let readings = meter.totals(&mut source, start + Duration::from_secs(2)).unwrap();
        assert_eq!(readings.cpu, Some(25.0));
        assert_eq!(readings.memory.unwrap().percent(), 75.0);
        assert_eq!(readings.storage.unwrap().percent_used(), 75.0);
        assert_eq!(readings.network, Some(Network { download: 500, upload: 250 }));
        meter.reset();
        assert_eq!(meter.totals(&mut source, start + Duration::from_secs(4)), None);
    }

    #[test]
    fn names_are_safe_to_show() {
        assert_eq!(plain_name(" calc\r\n.exe "), "calc");
        assert_eq!(plain_name("My.App.EXE"), "My.App");
        assert_eq!(plain_name("Memory Compression"), "Memory Compression");
        assert_eq!(plain_name("部屋é"), "部屋é");
        assert_eq!(plain_name("\r\n"), "Unavailable");
        assert_eq!(plain_name(".exe"), ".exe");
        assert_eq!(plain_name(&"A".repeat(NAME_LENGTH + 20)).len(), NAME_LENGTH);
    }

    #[test]
    fn this_pc_gives_sensible_numbers() {
        let (mut pc, mut meter) = (Pc::new(), Meter::default());
        let start = Instant::now();
        assert!(meter.totals(&mut pc, start).is_none() && meter.processes(&mut pc, start).is_none());
        std::thread::sleep(Duration::from_millis(100));
        let readings = meter.totals(&mut pc, Instant::now()).unwrap();
        assert!(readings.cpu.is_none_or(|cpu| (0.0..=100.0).contains(&cpu)));
        let memory = readings.memory.unwrap();
        assert!(memory.used > 0 && memory.used < memory.total);
        let storage = readings.storage.unwrap();
        assert!(storage.free <= storage.total && storage.drive.len() == 2 && storage.drive.ends_with(':'));
        let processes = meter.processes(&mut pc, Instant::now()).unwrap();
        assert_eq!(processes.len(), PROCESSES);
        for process in processes {
            assert!(process.id > 0 && (0.0..=100.0).contains(&process.cpu));
            assert!(!process.name.is_empty() && !process.name.contains(['\\', '/']));
        }
        let everything = pc.processes().unwrap();
        let own = everything.iter().find(|p| p.id == std::process::id()).unwrap();
        assert!(own.memory > 0 && own.started > 0 && own.name.starts_with("soltex"), "{}", own.name);
    }
}

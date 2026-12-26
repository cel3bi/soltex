//! Fake coolers, byte for byte like the real ones, and the rest a test needs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::board::{BoardConfig, BoardController, BoardHardware, BoardHeader, BoardReading, BoardSample, lock};
use crate::clock::Clock;
use crate::conflicts::{ConflictKind, CoolingConflict, CoolingConflicts};
use crate::curve::{FAN_MINIMUM, FULL, PUMP_MINIMUM};
use crate::graphics::{GraphicsCardReading, GraphicsCardSensor};
use crate::hid::{HidBus, HidChannel, HidDeviceInfo};
use crate::kraken::{StoredCurve, stored_duty_at};
use crate::overlapped::Event;
use crate::pipe::{BoardLink, HelperState};

/// Moved by hand.
pub struct ManualClock(AtomicU64);

impl Default for ManualClock {
    fn default() -> Self {
        Self(AtomicU64::new(1_000_000))
    }
}

impl ManualClock {
    pub fn advance(&self, seconds: u64) {
        self.0.fetch_add(seconds * 1000, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// How a device answers.
pub trait Model: Send + 'static {
    /// Takes an output report; returns what is wrong with it, if anything, and any reports it causes.
    fn take(&mut self, report: &[u8], streams: &mut bool) -> Result<Option<Vec<u8>>, String>;
    fn status(&self) -> Vec<u8>;
}

pub struct State<M> {
    pub model: M,
    pub writes: Vec<Vec<u8>>,
    pub violations: Vec<String>,
    /// It reports without being asked, like a device set up to.
    pub streams: bool,
    /// Every read and write fails.
    pub unplugged: bool,
    pending: VecDeque<Vec<u8>>,
}

impl<M> State<M> {
    pub fn writes_of(&self, kind: u8) -> Vec<&Vec<u8>> {
        self.writes.iter().filter(|w| w[0] == kind).collect()
    }
    /// Every write that changes the device (anything but a status request).
    pub fn changes(&self) -> usize {
        self.writes.iter().filter(|w| !w.starts_with(&[0x74, 0x01])).count()
    }
}

pub struct FakeDevice<M> {
    pub info: HidDeviceInfo,
    state: Mutex<State<M>>,
    /// Reads begun, over all channels.
    reads: AtomicU32,
    open: AtomicU32,
}

impl<M: Model> FakeDevice<M> {
    fn new(product_id: u16, release: u16, model: M) -> Arc<Self> {
        let info = HidDeviceInfo {
            path: format!("fake {product_id:x}"),
            vendor_id: 0x1E71,
            product_id,
            release,
            input_report_length: 64,
            output_report_length: 64,
            ..HidDeviceInfo::default()
        };
        let state = State { model, writes: vec![], violations: vec![], streams: true, unplugged: false, pending: VecDeque::new() };
        Arc::new(Self { info, state: Mutex::new(state), reads: AtomicU32::new(0), open: AtomicU32::new(0) })
    }

    pub fn state(&self) -> MutexGuard<'_, State<M>> {
        lock(&self.state)
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst) > 0
    }

    /// Waits until a report made after this call was taken in by whoever reads the device.
    pub fn settle(&self) {
        let before = self.reads.load(Ordering::SeqCst);
        let start = Instant::now();
        // The read going on may carry the old state; the start of the one after the next shows the next was taken in.
        while self.is_open() && self.reads.load(Ordering::SeqCst) < before.wrapping_add(2) {
            let state = self.state();
            if state.unplugged || !state.streams || start.elapsed() > Duration::from_secs(10) {
                break;
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

struct FakeChannel<M> {
    device: Arc<FakeDevice<M>>,
    closed: AtomicBool,
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "The device is gone.")
}

impl<M: Model> HidChannel for FakeChannel<M> {
    fn write(&self, report: &[u8]) -> io::Result<()> {
        let mut state = self.device.state();
        if state.unplugged || self.closed.load(Ordering::SeqCst) {
            return Err(gone());
        }
        state.writes.push(report.to_vec());
        let State { model, streams, pending, violations, .. } = &mut *state;
        match model.take(report, streams) {
            Ok(answer) => pending.extend(answer),
            Err(problem) => violations.push(problem),
        }
        Ok(())
    }

    fn read(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        self.device.reads.fetch_add(1, Ordering::SeqCst);
        let start = Instant::now();
        while start.elapsed() < timeout && !self.closed.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
            let mut state = self.device.state();
            if state.unplugged {
                return Err(gone());
            }
            if let Some(report) = state.pending.pop_front() {
                return Ok(Some(report));
            }
            if state.streams {
                return Ok(Some(state.model.status()));
            }
        }
        Ok(None)
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            self.device.open.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

trait Plugged: Send + Sync {
    fn found(&self) -> Option<&HidDeviceInfo>;
    fn open(self: Arc<Self>) -> io::Result<Arc<dyn HidChannel>>;
}

impl<M: Model> Plugged for FakeDevice<M> {
    fn found(&self) -> Option<&HidDeviceInfo> {
        (!self.state().unplugged).then_some(&self.info)
    }
    fn open(self: Arc<Self>) -> io::Result<Arc<dyn HidChannel>> {
        if self.state().unplugged {
            return Err(gone());
        }
        self.open.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(FakeChannel { device: self, closed: AtomicBool::new(false) }))
    }
}

#[derive(Default)]
pub struct FakeBus(Vec<Arc<dyn Plugged>>);

impl FakeBus {
    pub fn of(kraken: &Arc<FakeKraken>, fans: &Arc<FakeFans>) -> Self {
        Self(vec![kraken.clone(), fans.clone()])
    }
}

impl HidBus for FakeBus {
    fn find(&self, vendor_id: u16) -> Vec<HidDeviceInfo> {
        self.0.iter().filter_map(|d| d.found()).filter(|info| info.vendor_id == vendor_id).cloned().collect()
    }
    fn open(&self, device: &HidDeviceInfo) -> io::Result<Arc<dyn HidChannel>> {
        self.0.iter().find(|d| d.found() == Some(device)).ok_or_else(gone)?.clone().open()
    }
}

pub type FakeKraken = FakeDevice<KrakenModel>;

pub struct KrakenModel {
    pub coolant: f64,
    pub sensor_broken: bool,
    pub pump_stopped: bool,
    /// What the cooler stores; it ships with the pump at 70% and the fans at 50%.
    pub pump: StoredCurve,
    pub fans: StoredCurve,
    /// It lost power since anything started it: it answers nothing until it gets the start messages.
    pub cold: bool,
}

pub fn fake_kraken() -> Arc<FakeKraken> {
    let model = KrakenModel { coolant: 30.8, sensor_broken: false, pump_stopped: false, pump: [70; 40], fans: [50; 40], cold: false };
    FakeDevice::new(0x300E, 0x0200, model)
}

impl Model for KrakenModel {
    fn take(&mut self, report: &[u8], streams: &mut bool) -> Result<Option<Vec<u8>>, String> {
        if report.starts_with(&[0x70, 0x01]) {
            (self.cold, *streams) = (false, true);
        }
        if self.cold {
            return Ok(None);
        }
        match *report {
            [0x74, 0x01, ..] => {
                let mut status = self.status();
                status[1] = 0x01;
                Ok(Some(status))
            }
            [0x72, channel, 0x01, kind, ref duties @ ..] => {
                let duties = StoredCurve::try_from(duties).map_err(|_| "A curve has another length.")?;
                let (slot, minimum) = match (channel, kind) {
                    (1, 0) => (&mut self.pump, PUMP_MINIMUM),
                    (2, 1) => (&mut self.fans, FAN_MINIMUM),
                    _ => return Err("Unknown curve channel.".into()),
                };
                if duties.iter().any(|d| !(minimum..=FULL).contains(&i32::from(*d))) {
                    return Err(format!("Unsafe duty in a curve: {duties:?}"));
                }
                *slot = duties;
                Ok(None)
            }
            [0x72, ..] => Err("Malformed curve report.".into()),
            _ => Ok(None),
        }
    }

    fn status(&self) -> Vec<u8> {
        let mut report = vec![0; 64];
        report[..2].copy_from_slice(&[0x75, 0x02]);
        let tenths = (self.coolant * 10.0).round() as i32;
        let coolant = if self.sensor_broken { [0xFF; 2] } else { [(tenths / 10) as u8, (tenths % 10) as u8] };
        report[15..17].copy_from_slice(&coolant);
        let (pump, fans) = (stored_duty_at(&self.pump, self.coolant), stored_duty_at(&self.fans, self.coolant));
        let pump_rpm = if self.pump_stopped { 0 } else { pump * 39 };
        report[17..19].copy_from_slice(&(pump_rpm as u16).to_le_bytes());
        report[19] = pump as u8;
        report[23..25].copy_from_slice(&(fans as u16 * 25).to_le_bytes());
        report[25] = fans as u8;
        report
    }
}

pub type FakeFans = FakeDevice<FansModel>;

pub struct FansModel {
    pub duty: [u8; 3],
    /// 0 no fan, 1 DC, 2 PWM.
    pub kinds: [u8; 3],
    /// What a fan search finds, when it is something new.
    pub after_search: Option<[u8; 3]>,
    pub stopped: [bool; 3],
}

pub fn fake_fans() -> Arc<FakeFans> {
    FakeDevice::new(0x201F, 0x0107, FansModel { duty: [25; 3], kinds: [2, 2, 0], after_search: None, stopped: [false; 3] })
}

impl Model for FansModel {
    fn take(&mut self, report: &[u8], streams: &mut bool) -> Result<Option<Vec<u8>>, String> {
        match *report {
            [0x60, 0x02, ..] => *streams = true,
            [0x60, 0x03, ..] => {
                self.duty = [40; 3];
                self.kinds = self.after_search.unwrap_or(self.kinds);
            }
            [0x62, 0x01, 0x07, a, b, c, ..] => {
                if [a, b, c].iter().any(|d| !(25..=100).contains(d)) {
                    return Err(format!("Unsafe fan duty in {a}, {b}, {c}."));
                }
                self.duty = [a, b, c];
            }
            _ => return Err("Malformed report.".into()),
        }
        Ok(None)
    }

    fn status(&self) -> Vec<u8> {
        let mut report = vec![0; 64];
        report[..2].copy_from_slice(&[0x67, 0x02]);
        for i in 0..3 {
            report[16 + i] = self.kinds[i];
            let rpm = if self.kinds[i] == 0 || self.stopped[i] { 0 } else { u16::from(self.duty[i]) * 23 };
            report[24 + 2 * i..26 + 2 * i].copy_from_slice(&rpm.to_le_bytes());
            report[40 + i] = self.duty[i];
        }
        report
    }
}

/// The graphics card's temperature, or none.
#[derive(Clone)]
pub struct FakeGraphics(pub Arc<Mutex<Option<f64>>>);

impl GraphicsCardSensor for FakeGraphics {
    fn read(&mut self) -> Option<GraphicsCardReading> {
        let temperature = (*lock(&self.0))?;
        Some(GraphicsCardReading { name: "Test card".into(), temperature, fan_percent: Some(0), fan_rpm: Some(0) })
    }
}

#[derive(Default)]
pub struct FakeConflicts {
    pub items: Mutex<Vec<CoolingConflict>>,
    pub searches: AtomicU32,
}

pub fn task_conflict() -> CoolingConflict {
    let name = "Fans - Quiet curves".to_owned();
    CoolingConflict { kind: ConflictKind::ScheduledTask, id: format!(r"\{name}"), name, detail: "runs liquidctl".into() }
}

impl CoolingConflicts for FakeConflicts {
    fn find(&self, _: &Event) -> Vec<CoolingConflict> {
        self.searches.fetch_add(1, Ordering::SeqCst);
        lock(&self.items).clone()
    }
    fn turn_off(&self, conflict: &CoolingConflict) -> Result<(), String> {
        lock(&self.items).retain(|c| c.id != conflict.id);
        Ok(())
    }
}

/// A motherboard with fan headers.
#[derive(Clone)]
pub struct FakeBoard(Arc<Mutex<FakeHeaders>>);

pub struct FakeHeaders {
    pub cpu: Option<f64>,
    /// Id, name, rpm, pump, controllable.
    pub headers: Vec<(&'static str, &'static str, i32, bool, bool)>,
    /// The headers driven, with their duty.
    pub duty: BTreeMap<String, i32>,
    /// The headers given back.
    pub auto: BTreeSet<String>,
    pub violations: Vec<String>,
    pub writes: u32,
    /// Reads fail with this.
    pub silent: Option<&'static str>,
    /// Writes to this header fail, in both directions.
    pub stuck: Option<&'static str>,
}

impl FakeBoard {
    /// The board, and a second hold on it for the test.
    pub fn new() -> (Self, Arc<Mutex<FakeHeaders>>) {
        let headers = vec![
            ("cpu", "CPU Fan", 900, false, true),
            ("pump", "AIO Pump", 2000, true, true),
            ("chassis", "Chassis Fan #1", 700, false, true),
            ("empty", "Chassis Fan #2", 0, false, true),
            ("ec", "Water Flow", 300, false, false),
        ];
        let state = Arc::new(Mutex::new(FakeHeaders {
            cpu: Some(45.0),
            headers,
            duty: BTreeMap::new(),
            auto: BTreeSet::new(),
            violations: vec![],
            writes: 0,
            silent: None,
            stuck: None,
        }));
        (Self(state.clone()), state)
    }
}

impl BoardHardware for FakeBoard {
    fn read(&mut self) -> Result<BoardSample, String> {
        let board = lock(&self.0);
        if let Some(problem) = board.silent {
            return Err(problem.into());
        }
        let header = |&(id, name, rpm, is_pump, controllable): &(&str, &str, i32, bool, bool)| BoardHeader {
            id: id.into(),
            name: name.into(),
            rpm,
            duty: Some(board.duty.get(id).copied().unwrap_or(40)),
            controllable,
            is_pump,
            managed: false,
        };
        let headers = board.headers.iter().map(header).collect();
        Ok(BoardSample { board: "Test board".into(), chip: Some("NCT6798D".into()), cpu_temperature: board.cpu, headers })
    }

    fn set_duty(&mut self, id: &str, duty: i32) -> Result<(), String> {
        let mut board = lock(&self.0);
        let &(_, name, _, pump, controllable) = board.headers.iter().find(|h| h.0 == id).expect("a known header");
        if !controllable {
            board.violations.push(format!("{name} is read-only and was written."));
        }
        if !(if pump { PUMP_MINIMUM } else { FAN_MINIMUM }..=FULL).contains(&duty) {
            board.violations.push(format!("Unsafe duty {duty}% on {name}."));
        }
        if board.stuck == Some(id) {
            return Err("The chip is busy.".into());
        }
        board.duty.insert(id.into(), duty);
        board.auto.remove(id);
        board.writes += 1;
        Ok(())
    }

    fn set_auto(&mut self, id: &str) -> Result<(), String> {
        let mut board = lock(&self.0);
        if board.stuck == Some(id) {
            return Err("The chip is busy.".into());
        }
        board.duty.remove(id);
        board.auto.insert(id.into());
        Ok(())
    }
}

/// The helper as Soltex sees it, without a pipe: a controller that steps on every read.
#[derive(Clone)]
pub struct FakeLink {
    pub controller: Arc<BoardController>,
    pub state: Arc<Mutex<HelperState>>,
    pub configures: Arc<AtomicU32>,
}

impl FakeLink {
    pub fn new(controller: BoardController, state: HelperState) -> Self {
        Self { controller: Arc::new(controller), state: Arc::new(Mutex::new(state)), configures: Arc::default() }
    }
}

impl BoardLink for FakeLink {
    fn state(&self) -> HelperState {
        *lock(&self.state)
    }
    fn read(&mut self, _: &Event) -> Option<BoardReading> {
        (self.state() == HelperState::Running).then(|| {
            self.controller.step();
            self.controller.reading()
        })
    }
    fn configure(&mut self, config: &BoardConfig, _: &Event) -> bool {
        let running = self.state() == HelperState::Running;
        if running {
            self.controller.configure(config.clone());
            self.configures.fetch_add(1, Ordering::SeqCst);
        }
        running
    }
}

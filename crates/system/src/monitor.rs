//! Measures this PC every two seconds while somebody watches, and sleeps otherwise.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::readings::{Meter, Pc, Readings, Source};

/// How many readings the small graphs show.
pub const HISTORY: usize = 60;
const INTERVAL: Duration = Duration::from_secs(2);
/// Between the first two looks at the counters: long enough to mean something, short enough not to be noticed.
const FIRST: Duration = Duration::from_millis(300);

/// What a watcher wants measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    /// Processor, memory, storage and network.
    Totals,
    /// The busiest apps as well, which takes Windows a few milliseconds more.
    Processes,
}

/// The last [`HISTORY`] readings, oldest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    /// Percent.
    pub cpu: Vec<f32>,
    /// Percent.
    pub memory: Vec<f32>,
    /// Bytes a second.
    pub download: Vec<f32>,
    /// Bytes a second.
    pub upload: Vec<f32>,
}

/// The one service every reading on screen comes from.
pub struct Monitor {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

/// Keeps the readings coming until it is dropped.
#[must_use = "the readings stop when this is dropped"]
pub struct Watch {
    shared: Arc<Shared>,
    detail: Detail,
}

struct Shared {
    wanted: Mutex<Wanted>,
    wake: Condvar,
    readings: Mutex<Arc<Readings>>,
    changed: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Wanted {
    watchers: usize,
    /// How many of them want the processes.
    processes: usize,
    quit: bool,
}

#[derive(Clone, Copy)]
struct Pace {
    interval: Duration,
    first: Duration,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Monitor {
    /// Measures nothing yet. `changed` is called on the monitor's own thread after every new reading.
    pub fn new(changed: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with(|| Box::new(Pc::new()), Pace { interval: INTERVAL, first: FIRST }, move || changed())
    }

    fn with(source: impl FnOnce() -> Box<dyn Source> + Send + 'static, pace: Pace, changed: impl Fn() + Send + Sync + 'static) -> Self {
        let shared =
            Arc::new(Shared { wanted: Mutex::default(), wake: Condvar::new(), readings: Mutex::default(), changed: Box::new(changed) });
        let own = shared.clone();
        let thread = std::thread::Builder::new().name("readings".into()).spawn(move || own.run(source().as_mut(), pace)).ok();
        Self { shared, thread }
    }

    /// The first new reading comes about a third of a second later, then one every two seconds.
    pub fn watch(&self, detail: Detail) -> Watch {
        self.shared.want(|wanted| {
            wanted.watchers += 1;
            wanted.processes += usize::from(detail == Detail::Processes);
        });
        Watch { shared: self.shared.clone(), detail }
    }

    /// The latest reading; an old one if nobody was watching.
    pub fn snapshot(&self) -> Arc<Readings> {
        lock(&self.shared.readings).clone()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.shared.want(|wanted| wanted.quit = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.shared.want(|wanted| {
            wanted.watchers -= 1;
            wanted.processes -= usize::from(self.detail == Detail::Processes);
        });
    }
}

impl Shared {
    fn want(&self, change: impl FnOnce(&mut Wanted)) {
        change(&mut lock(&self.wanted));
        self.wake.notify_all();
    }

    fn run(&self, source: &mut dyn Source, pace: Pace) {
        let mut meter = Meter::default();
        let mut graph = Graph::default();
        // Totals and processes are looked at together, and each needs a first look to compare with.
        let (mut totals, mut processes) = (false, false);
        let mut next = Instant::now();
        loop {
            let wants_processes = {
                let mut wanted = lock(&self.wanted);
                loop {
                    if wanted.quit {
                        return;
                    }
                    if wanted.watchers == 0 {
                        meter.reset();
                        (totals, processes) = (false, false);
                        wanted = self.wake.wait(wanted).unwrap_or_else(PoisonError::into_inner);
                        continue;
                    }
                    let now = Instant::now();
                    if !totals || (wanted.processes > 0 && !processes) || now >= next {
                        break wanted.processes > 0;
                    }
                    wanted = self.wake.wait_timeout(wanted, next - now).unwrap_or_else(PoisonError::into_inner).0;
                }
            };

            let now = Instant::now();
            let first = !totals || (wants_processes && !processes);
            let readings = meter.totals(source, now);
            let busiest = if wants_processes { meter.processes(source, now) } else { None };
            if !wants_processes {
                meter.forget_processes();
            }
            (totals, processes) = (true, wants_processes);
            next = now + if first { pace.first } else { pace.interval };
            if let Some(mut readings) = readings {
                readings.processes = busiest;
                readings.history = graph.add(&readings, now, pace.interval);
                *lock(&self.readings) = Arc::new(readings);
                (self.changed)();
            }
        }
    }
}

#[derive(Default)]
struct Graph {
    last: Option<Instant>,
    cpu: VecDeque<f32>,
    memory: VecDeque<f32>,
    download: VecDeque<f32>,
    upload: VecDeque<f32>,
}

impl Graph {
    fn add(&mut self, readings: &Readings, now: Instant, interval: Duration) -> History {
        let gap = self.last.map(|last| now.duration_since(last));
        // After a pause longer than the graph covers, the old line says nothing about now.
        if gap.is_some_and(|gap| gap > interval * HISTORY as u32) {
            *self = Self::default();
        }
        // The extra look when the app list opens would squeeze the graph.
        if gap.is_none_or(|gap| gap >= interval / 2) {
            self.last = Some(now);
            let network = readings.network.unwrap_or_default();
            push(&mut self.cpu, readings.cpu);
            push(&mut self.memory, readings.memory.map(|memory| memory.percent()));
            push(&mut self.download, Some(network.download as f64));
            push(&mut self.upload, Some(network.upload as f64));
        }
        let line = |values: &VecDeque<f32>| values.iter().copied().collect();
        History { cpu: line(&self.cpu), memory: line(&self.memory), download: line(&self.download), upload: line(&self.upload) }
    }
}

fn push(line: &mut VecDeque<f32>, value: Option<f64>) {
    let Some(value) = value else { return };
    if line.len() == HISTORY {
        line.pop_front();
    }
    line.push_back(value as f32);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use super::*;
    use crate::readings::tests::Steady;

    const PACE: Pace = Pace { interval: Duration::from_millis(20), first: Duration::from_millis(5) };
    const LONG: Duration = Duration::from_secs(20);

    fn monitor(pace: Pace) -> (Monitor, Receiver<()>) {
        let (send, receive) = channel();
        let send = Mutex::new(send);
        let changed = move || {
            let _ = lock(&send).send(());
        };
        (Monitor::with(|| Box::new(Steady::default()), pace, changed), receive)
    }

    #[test]
    fn nothing_is_measured_until_somebody_watches() {
        let (monitor, readings) = monitor(PACE);
        assert!(readings.recv_timeout(Duration::from_millis(80)).is_err());
        assert_eq!(monitor.snapshot().taken, None);

        let watch = monitor.watch(Detail::Totals);
        for _ in 0..3 {
            readings.recv_timeout(LONG).unwrap();
        }
        let snapshot = monitor.snapshot();
        assert_eq!((snapshot.cpu, &snapshot.processes), (Some(25.0), &None));
        assert!(!snapshot.history.cpu.is_empty());

        drop(watch);
        // One reading may have been under way.
        while readings.recv_timeout(Duration::from_millis(80)).is_ok() {}
        assert!(readings.recv_timeout(Duration::from_millis(80)).is_err());
        assert_eq!(monitor.snapshot().cpu, Some(25.0));
    }

    #[test]
    fn the_app_list_comes_and_goes_with_its_watcher() {
        let (monitor, readings) = monitor(PACE);
        let _widget = monitor.watch(Detail::Totals);
        readings.recv_timeout(LONG).unwrap();
        let list = monitor.watch(Detail::Processes);
        while monitor.snapshot().processes.is_none() {
            readings.recv_timeout(LONG).unwrap();
        }
        assert_eq!(monitor.snapshot().processes.as_ref().unwrap()[0].name, "app");
        drop(list);
        while monitor.snapshot().processes.is_some() {
            readings.recv_timeout(LONG).unwrap();
        }
    }

    #[test]
    fn a_new_watcher_does_not_wait_for_the_next_turn() {
        let (monitor, readings) = monitor(Pace { interval: Duration::from_secs(3_600), first: Duration::from_millis(5) });
        let _page = monitor.watch(Detail::Totals);
        readings.recv_timeout(LONG).unwrap();
        // The next turn is an hour away; the list needs two looks before it.
        let _list = monitor.watch(Detail::Processes);
        while monitor.snapshot().processes.is_none() {
            readings.recv_timeout(LONG).unwrap();
        }
    }

    #[test]
    fn stops_while_watched() {
        let (monitor, readings) = monitor(PACE);
        let watch = monitor.watch(Detail::Processes);
        readings.recv_timeout(LONG).unwrap();
        drop(monitor);
        // The watcher keeps nothing running, and may go later.
        while readings.try_recv().is_ok() {}
        assert!(readings.recv_timeout(Duration::from_millis(80)).is_err());
        drop(watch);
    }

    /// Read by hand: `cargo test -p soltex-system -- --ignored --nocapture real_`
    #[test]
    #[ignore = "measures this PC for ten seconds"]
    fn real_readings() {
        let (send, receive) = channel();
        let send = Mutex::new(send);
        let monitor = Monitor::new(Arc::new(move || {
            let _ = lock(&send).send(Instant::now());
        }));
        let started = Instant::now();
        let _list = monitor.watch(Detail::Processes);
        for _ in 0..5 {
            let at = receive.recv_timeout(LONG).unwrap();
            let readings = monitor.snapshot();
            println!("{:?}: processor {:.1?}%, network {:?}", at - started, readings.cpu, readings.network);
            println!("  memory {:?}, storage {:?}", readings.memory, readings.storage);
            for process in readings.processes.iter().flatten() {
                println!("  {:>5.1}% {:>10} {}", process.cpu, crate::bytes_text(process.memory), process.name);
            }
        }
        let (mut pc, mut meter) = (Pc::new(), Meter::default());
        for detail in ["first", "second", "third"] {
            let start = Instant::now();
            meter.totals(&mut pc, start);
            let totals = start.elapsed();
            meter.processes(&mut pc, start);
            println!("{detail} look: totals {totals:?}, processes {:?}", start.elapsed() - totals);
        }
    }

    #[test]
    fn graphs_are_short_and_forget_after_a_long_pause() {
        let (mut graph, start) = (Graph::default(), Instant::now());
        let reading = |cpu| Readings { cpu, ..Default::default() };
        for i in 0..70u32 {
            graph.add(&reading(Some(f64::from(i))), start + INTERVAL * i, INTERVAL);
        }
        // Too soon after the last one, so it isn't drawn.
        let history = graph.add(&reading(Some(99.0)), start + INTERVAL * 69 + FIRST, INTERVAL);
        assert_eq!((history.cpu.len(), history.cpu[0], history.cpu[HISTORY - 1]), (HISTORY, 10.0, 69.0));
        // No connection draws a flat line, an unknown processor reading none.
        assert_eq!((history.download.len(), history.memory.len()), (HISTORY, 0));
        let history = graph.add(&reading(Some(5.0)), start + INTERVAL * 200, INTERVAL);
        assert_eq!(history.cpu, [5.0]);
    }
}

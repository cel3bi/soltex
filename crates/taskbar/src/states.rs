//! Which taskbar state applies where. Nothing here asks Windows anything: it all works on a [`DesktopSnapshot`].

use crate::model::{TaskbarLookKind, TaskbarState, TaskbarStateLook, TaskbarStates};

/// The order in which states win when several apply; only enabled states count, and Desktop always applies.
pub const PRECEDENCE: [TaskbarState; 7] = [
    TaskbarState::TaskViewOpen,
    TaskbarState::StartOpen,
    TaskbarState::SearchOpen,
    TaskbarState::BatterySaver,
    TaskbarState::MaximizedWindow,
    TaskbarState::VisibleWindow,
    TaskbarState::Desktop,
];

/// A taskbar window (the main one or a secondary one) and the display it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskbarWindow {
    pub window: isize,
    pub monitor: isize,
}

/// What is known about one top-level window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowFacts {
    pub window: isize,
    /// The nearest display.
    pub monitor: isize,
    pub class: String,
    pub visible: bool,
    pub minimized: bool,
    pub maximized: bool,
    /// On another virtual desktop, or a suspended app.
    pub cloaked: bool,
    pub tool: bool,
    /// False for an empty window or one that touches no display.
    pub on_screen: bool,
    /// One of this app's own windows that is not in the taskbar (desktop groups, widgets, the wallpaper, overlays).
    pub own: bool,
}

/// The foreground window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForegroundFacts {
    pub window: isize,
    pub monitor: isize,
    /// Full path of its program.
    pub process: String,
    pub class: String,
    /// Only read for Explorer's switcher windows.
    pub title: String,
    /// False while it is hidden or cloaked: Start and Search cloak themselves when they close and may stay the
    /// foreground window for a while.
    pub shown: bool,
    /// Switcher windows only: Alt is held, as it is for Alt+Tab.
    pub alt_down: bool,
    /// Windows shows its window titles in English.
    pub english_titles: bool,
}

/// Everything the states depend on at one moment. Facts that no enabled state needs are left empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopSnapshot {
    pub taskbars: Vec<TaskbarWindow>,
    pub windows: Vec<WindowFacts>,
    pub foreground: Option<ForegroundFacts>,
    pub battery_saver: bool,
}

/// Which window events a watcher needs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventKinds {
    pub foreground: bool,
    pub windows: bool,
}

impl EventKinds {
    pub const NONE: Self = Self { foreground: false, windows: false };

    pub fn any(self) -> bool {
        self.foreground || self.windows
    }
}

/// The state that wins among `active`.
pub fn winner(active: &[TaskbarState], looks: &TaskbarStates) -> TaskbarState {
    PRECEDENCE.into_iter().find(|state| active.contains(state) && looks.enabled(*state)).unwrap_or(TaskbarState::Desktop)
}

/// Whether the window makes its display count as having a window open.
pub fn counts(window: &WindowFacts) -> bool {
    // The desktop and the taskbars themselves.
    const SHELL: [&str; 4] = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];
    window.visible
        && !window.minimized
        && !window.cloaked
        && !window.tool
        && window.on_screen
        && !window.own
        && !SHELL.contains(&window.class.as_str())
}

/// Explorer's window classes that may be Task View (the title is needed to be sure).
pub fn is_switcher_class(class: &str) -> bool {
    class.starts_with("XamlExplorerHostIslandWindow") || class == "MultitaskingViewFrame"
}

/// The state the foreground window stands for.
///
/// Start and Search are recognised by their process. Task View is an Explorer window of a class it shares with Alt+Tab
/// and Snap Assist: on an English display the title "Task View" tells them apart. Windows translates titles, so on
/// other display languages any window of that class counts unless it has Alt+Tab's English title or Alt is held; Snap
/// Assist may then count as Task View too.
pub fn opened(foreground: &ForegroundFacts) -> Option<TaskbarState> {
    if !foreground.shown {
        return None;
    }
    let process = foreground.process.rsplit(['\\', '/']).next().unwrap_or_default();
    let is = |name: &str| process.eq_ignore_ascii_case(name);
    if is("StartMenuExperienceHost.exe") {
        return Some(TaskbarState::StartOpen);
    }
    // SearchApp.exe before Windows 11.
    if is("SearchHost.exe") || is("SearchApp.exe") {
        return Some(TaskbarState::SearchOpen);
    }
    let task_view = foreground.title.eq_ignore_ascii_case("Task View")
        || (!foreground.english_titles && !foreground.alt_down && !foreground.title.eq_ignore_ascii_case("Task Switching"));
    (is("explorer.exe") && is_switcher_class(&foreground.class) && task_view).then_some(TaskbarState::TaskViewOpen)
}

/// The winning state for each taskbar. Each taskbar has the states of its own display; Task View (Windows shows it on
/// every display) and battery saver apply to all of them.
pub fn evaluate(snapshot: &DesktopSnapshot, looks: &TaskbarStates) -> Vec<(isize, TaskbarState)> {
    let open = snapshot.foreground.as_ref().and_then(|foreground| Some((opened(foreground)?, foreground.monitor)));
    snapshot
        .taskbars
        .iter()
        .map(|taskbar| {
            let mut active = vec![TaskbarState::Desktop];
            if snapshot.battery_saver {
                active.push(TaskbarState::BatterySaver);
            }
            active
                .extend(open.filter(|(state, on)| *state == TaskbarState::TaskViewOpen || *on == taskbar.monitor).map(|(state, _)| state));
            for window in snapshot.windows.iter().filter(|window| window.monitor == taskbar.monitor && counts(window)) {
                active.push(TaskbarState::VisibleWindow);
                if window.maximized {
                    active.push(TaskbarState::MaximizedWindow);
                    break;
                }
            }
            (taskbar.window, winner(&active, looks))
        })
        .collect()
}

/// The window events the enabled states need: none for Desktop and battery saver alone, the foreground window for Start,
/// Search and Task View, every top-level window for Window visible and Window maximized.
pub fn events_for(looks: &TaskbarStates) -> EventKinds {
    let any = |states: &[TaskbarState]| states.iter().any(|state| looks.enabled(*state));
    let windows = any(&[TaskbarState::VisibleWindow, TaskbarState::MaximizedWindow]);
    EventKinds { windows, foreground: windows || any(&[TaskbarState::StartOpen, TaskbarState::SearchOpen, TaskbarState::TaskViewOpen]) }
}

/// What the helper should draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Drawn {
    pub kind: TaskbarLookKind,
    /// 0xAARRGGBB
    pub color: u32,
    pub line: bool,
}

impl Drawn {
    /// The taskbar as Windows draws it.
    pub const WINDOWS: Self = Self { kind: TaskbarLookKind::Default, color: 0, line: true };

    pub fn is_windows_default(&self) -> bool {
        self.kind == TaskbarLookKind::Default && self.line
    }
}

/// What the helper draws for a state's look. Windows' own background ignores the colour; with the accent colour the
/// look's opacity is kept and the colour comes from `accent` (0xRRGGBB).
pub fn resolve(look: TaskbarStateLook, accent: u32) -> Drawn {
    let color = match look.kind {
        TaskbarLookKind::Default => 0,
        _ if look.use_accent => (look.color & 0xFF00_0000) | (accent & 0xFF_FFFF),
        _ => look.color,
    };
    Drawn { kind: look.kind, color, line: look.line }
}

/// What each taskbar shows now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Looks {
    /// For a taskbar the helper cannot match to its window: the look every taskbar shows when they agree, otherwise the
    /// Desktop look.
    pub global: Drawn,
    pub per_taskbar: Vec<(isize, Drawn)>,
    /// The look of the strongest state on any taskbar. Every taskbar shows it when the helper cannot tell them apart.
    pub strongest: Drawn,
}

impl Looks {
    pub fn new(snapshot: &DesktopSnapshot, looks: &TaskbarStates, accent: u32) -> Self {
        let look = |state| resolve(looks.get(state), accent);
        let states = evaluate(snapshot, looks);
        let per_taskbar: Vec<_> = states.iter().map(|(window, state)| (*window, look(*state))).collect();
        let shared = per_taskbar.first().map(|(_, first)| *first).filter(|first| per_taskbar.iter().all(|(_, other)| other == first));
        let active: Vec<_> = states.iter().map(|(_, state)| *state).collect();
        Self { global: shared.unwrap_or_else(|| look(TaskbarState::Desktop)), per_taskbar, strongest: look(winner(&active, looks)) }
    }

    /// The per-taskbar entries worth writing: none when every taskbar shows the global look, so no stale entries stay
    /// behind.
    pub fn entries(&self) -> &[(isize, Drawn)] {
        if self.per_taskbar.iter().all(|(_, look)| *look == self.global) { &[] } else { &self.per_taskbar }
    }

    /// The global look to write. When the taskbars differ but the helper cannot tell them apart, the strongest look
    /// takes over, so a taskbar it cannot match does not silently show the Desktop look.
    pub fn global_to_write(&self, tells_apart: bool) -> Drawn {
        if self.entries().is_empty() || tells_apart { self.global } else { self.strongest }
    }

    /// True when a taskbar shows anything but Windows' own look, so the helper has to find something to change.
    pub fn shows_anything(&self, global: Drawn) -> bool {
        if self.per_taskbar.is_empty() {
            !global.is_windows_default()
        } else {
            self.per_taskbar.iter().any(|(_, look)| !look.is_windows_default())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TaskbarSettings;

    const LEFT: isize = 0x10;
    const RIGHT: isize = 0x20;
    const MAIN: isize = 0x100;
    const SECOND: isize = 0x200;
    const START: &str = r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe";
    const EXPLORER: &str = r"C:\Windows\explorer.exe";
    const SWITCHER: &str = "XamlExplorerHostIslandWindow";

    fn enabled(states: &[TaskbarState]) -> TaskbarStates {
        states.iter().fold(TaskbarSettings::default(), |s, state| s.with_state(*state, |l| TaskbarStateLook { enabled: true, ..l })).states
    }

    fn window(monitor: isize, maximized: bool) -> WindowFacts {
        WindowFacts { window: 1, monitor, class: "Notepad".into(), visible: true, maximized, on_screen: true, ..Default::default() }
    }

    fn front(monitor: isize, process: &str, class: &str, title: &str) -> ForegroundFacts {
        ForegroundFacts {
            window: 20,
            monitor,
            process: process.into(),
            class: class.into(),
            title: title.into(),
            shown: true,
            alt_down: false,
            english_titles: true,
        }
    }

    fn desktop(windows: Vec<WindowFacts>, foreground: Option<ForegroundFacts>, battery_saver: bool) -> DesktopSnapshot {
        let taskbars = vec![TaskbarWindow { window: MAIN, monitor: LEFT }, TaskbarWindow { window: SECOND, monitor: RIGHT }];
        DesktopSnapshot { taskbars, windows, foreground, battery_saver }
    }

    fn expect(snapshot: &DesktopSnapshot, looks: &TaskbarStates, left: TaskbarState, right: TaskbarState) {
        assert_eq!(evaluate(snapshot, looks), [(MAIN, left), (SECOND, right)]);
    }

    #[test]
    fn only_enabled_states_count() {
        use TaskbarState::*;
        let all = enabled(&TaskbarState::ALL);
        for index in 0..PRECEDENCE.len() {
            assert_eq!(winner(&PRECEDENCE[index..], &all), PRECEDENCE[index]);
        }
        assert_eq!(winner(&[Desktop, VisibleWindow, MaximizedWindow], &all), MaximizedWindow);
        assert_eq!(winner(&[SearchOpen, BatterySaver, MaximizedWindow], &all), SearchOpen);
        assert_eq!(winner(&[BatterySaver, MaximizedWindow], &all), BatterySaver);
        assert_eq!(winner(&[Desktop, VisibleWindow, MaximizedWindow, StartOpen], &enabled(&[VisibleWindow])), VisibleWindow);
        assert_eq!(winner(&[MaximizedWindow, StartOpen], &enabled(&[])), Desktop);
    }

    #[test]
    fn states_follow_each_display() {
        use TaskbarState::*;
        let all = enabled(&TaskbarState::ALL);
        expect(&desktop(vec![], None, false), &all, Desktop, Desktop);
        expect(&desktop(vec![window(RIGHT, true), window(LEFT, false)], None, false), &all, VisibleWindow, MaximizedWindow);

        let base = window(LEFT, true);
        let class = |class: &str| WindowFacts { class: class.into(), ..base.clone() };
        let ignored = vec![
            WindowFacts { minimized: true, ..base.clone() },
            WindowFacts { cloaked: true, ..base.clone() },
            WindowFacts { tool: true, ..base.clone() },
            WindowFacts { on_screen: false, ..base.clone() },
            WindowFacts { visible: false, ..base.clone() },
            WindowFacts { own: true, ..base.clone() },
            class("Progman"),
            class("WorkerW"),
            class("Shell_TrayWnd"),
            class("Shell_SecondaryTrayWnd"),
        ];
        for window in &ignored {
            assert!(!counts(window), "{window:?}");
        }
        expect(&desktop(ignored, None, false), &all, Desktop, Desktop);

        let start = front(RIGHT, START, "Windows.UI.Core.CoreWindow", "");
        let both = vec![window(RIGHT, true), window(LEFT, true)];
        expect(&desktop(both, Some(start.clone()), false), &all, MaximizedWindow, StartOpen);
        let right = || vec![window(RIGHT, true)];
        expect(&desktop(right(), Some(start.clone()), true), &all, BatterySaver, StartOpen);
        expect(&desktop(right(), Some(start.clone()), true), &enabled(&[MaximizedWindow]), Desktop, MaximizedWindow);
        // Closed (cloaked), but still the foreground window.
        expect(&desktop(right(), Some(ForegroundFacts { shown: false, ..start }), false), &all, Desktop, MaximizedWindow);
        // Task View shows on every display, wherever its window is.
        expect(&desktop(right(), Some(front(LEFT, EXPLORER, SWITCHER, "Task View")), true), &all, TaskViewOpen, TaskViewOpen);
    }

    #[test]
    fn the_foreground_window_tells_what_is_open() {
        use TaskbarState::*;
        let core = "Windows.UI.Core.CoreWindow";
        for (process, class, title, state) in [
            (START, core, "", Some(StartOpen)),
            (r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe", core, "", Some(SearchOpen)),
            (r"C:\Windows\SystemApps\Microsoft.Windows.Search_cw5n1h2txyewy\SearchApp.exe", core, "", Some(SearchOpen)),
            (EXPLORER, SWITCHER, "Task View", Some(TaskViewOpen)),
            (EXPLORER, "XamlExplorerHostIslandWindow_WASDK", "Task View", Some(TaskViewOpen)),
            (EXPLORER, "MultitaskingViewFrame", "Task View", Some(TaskViewOpen)),
            (EXPLORER, SWITCHER, "Task Switching", None),
            (r"C:\Tools\other.exe", SWITCHER, "Task View", None),
            (EXPLORER, "CabinetWClass", "Task View", None),
            ("", "Notepad", "", None),
        ] {
            let facts = front(LEFT, process, class, title);
            assert_eq!(opened(&facts), state, "{process} {class} {title}");
            assert_eq!(opened(&ForegroundFacts { shown: false, ..facts }), None);
        }

        // Other display languages translate the title.
        let translated = ForegroundFacts { english_titles: false, ..front(LEFT, EXPLORER, SWITCHER, "Vista de tareas") };
        assert_eq!(opened(&translated), Some(TaskViewOpen));
        for not in [
            ForegroundFacts { alt_down: true, ..translated.clone() },
            ForegroundFacts { title: "Task Switching".into(), ..translated.clone() },
            ForegroundFacts { shown: false, ..translated.clone() },
            ForegroundFacts { english_titles: true, ..translated.clone() },
            ForegroundFacts { process: r"C:\Tools\other.exe".into(), ..translated.clone() },
        ] {
            assert_eq!(opened(&not), None, "{not:?}");
        }
    }

    #[test]
    fn each_taskbar_gets_its_own_look() {
        use TaskbarState::*;
        let set = |enabled, kind, color, use_accent| move |_| TaskbarStateLook { enabled, kind, color, line: true, use_accent };
        let looks = TaskbarSettings::default()
            .with_state(Desktop, set(true, TaskbarLookKind::Clear, 0, false))
            .with_state(MaximizedWindow, set(true, TaskbarLookKind::Opaque, 0xFF20_2020, false))
            .with_state(StartOpen, set(true, TaskbarLookKind::Acrylic, 0x9900_0000, true))
            .states;
        let clear = Drawn { kind: TaskbarLookKind::Clear, color: 0, line: true };
        let opaque = Drawn { kind: TaskbarLookKind::Opaque, color: 0xFF20_2020, line: true };
        let accent = Drawn { kind: TaskbarLookKind::Acrylic, color: 0x9900_67C0, line: true };
        let start = || Some(front(RIGHT, START, "", ""));

        let right = Looks::new(&desktop(vec![window(RIGHT, true)], None, false), &looks, 0x67C0);
        assert_eq!(right, Looks { global: clear, per_taskbar: vec![(MAIN, clear), (SECOND, opaque)], strongest: opaque });
        assert_eq!(right.entries().len(), 2);
        assert_eq!(right.global_to_write(true), clear);
        assert_eq!(right.global_to_write(false), opaque);
        assert!(right.shows_anything(right.global));

        // The accent colour keeps the look's opacity.
        assert_eq!(Looks::new(&desktop(vec![], start(), false), &looks, 0x67C0).per_taskbar[1].1, accent);
        assert_eq!(Looks::new(&desktop(vec![window(RIGHT, true)], start(), false), &looks, 0x67C0).strongest, accent);

        let same = Looks::new(&desktop(vec![window(RIGHT, true), window(LEFT, true)], None, false), &looks, 0);
        assert_eq!(same.global, opaque);
        assert!(same.entries().is_empty());
        assert_eq!(same.global_to_write(false), opaque);

        let off = Looks::new(&desktop(vec![], None, false), &TaskbarStates::default(), 0);
        assert_eq!(off.global, Drawn::WINDOWS);
        assert!(off.entries().is_empty() && !off.shows_anything(off.global));
        // Windows' own look ignores the colour.
        assert_eq!(
            resolve(set(true, TaskbarLookKind::Default, 0x1234_5678, true)(TaskbarStateLook::default_for(Desktop)), 0x67C0),
            Drawn::WINDOWS
        );
        // No taskbar at all (Explorer is not running).
        let none = Looks::new(&DesktopSnapshot::default(), &looks, 0);
        assert_eq!((none.global, none.strongest, none.entries().len()), (clear, clear, 0));
    }

    #[test]
    fn events_only_while_a_state_needs_them() {
        use TaskbarState::*;
        let foreground = EventKinds { foreground: true, windows: false };
        let both = EventKinds { foreground: true, windows: true };
        assert_eq!(events_for(&enabled(&[])), EventKinds::NONE);
        assert_eq!(events_for(&enabled(&[BatterySaver])), EventKinds::NONE);
        assert_eq!(events_for(&enabled(&[StartOpen])), foreground);
        assert_eq!(events_for(&enabled(&[TaskViewOpen, SearchOpen])), foreground);
        assert_eq!(events_for(&enabled(&[VisibleWindow])), both);
        assert_eq!(events_for(&enabled(&[MaximizedWindow, StartOpen])), both);
    }
}

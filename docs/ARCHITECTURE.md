# How Soltex works

Soltex is one Windows program written in Rust. It runs as the signed-in user, without administrator rights, and lives in the notification area. The few things that can't be done from there have a small program of their own.

```text
Soltex.exe                      the app: tray icon, window, settings, background services
  ├─ Soltex.exe --audio-host    sound processing, only while a channel or the microphone is on
  ├─ Soltex.exe --system <file> administrator changes, one Windows prompt each time, then it ends
  ├─ Vigil lock and its guard   only while the PC is locked with Vigil
  ├─ SoltexTaskbar.dll          the taskbar look, inside File Explorer
  └─ SoltexCoolingHelper.exe    motherboard fans, a Windows service you install from the Cooling page
```

## The code

| Crate | What it does |
| --- | --- |
| `app` | The program: window, pages, tray, search, settings, command line |
| `ui` | Colours, fonts, icons and controls. See [DESIGN_SYSTEM.md](DESIGN_SYSTEM.md) |
| `customize` | Every change to Windows settings, the history and undo |
| `taskbar`, `taskbar-helper` | Taskbar looks and details, and the DLL that draws them in Explorer |
| `audio` | Devices, app volumes, outputs per app, SteelSeries Sonar |
| `engine` | Equalizer, noise removal, compressor, limiter, and the process that runs them |
| `cooling`, `cooling-helper` | Coolers over USB, and the service for the motherboard's fan headers |
| `desktop` | Groups, widgets and video wallpaper |
| `tools` | Shortcuts, window zones, key remapping, text extractor, batch rename, dark mode schedule, setup files |
| `system` | Readings, Windows protection, file checks, Windows Update, remote help |
| `vigil` | The lock |
| `win` | Small Windows helpers the others share |

Only `app` and `ui` know egui. The other crates have no window toolkit, and `app` talks to each of them the same way: start the service with its settings and a callback, hand it new settings when they change, read its latest snapshot when a page is drawn, drop it on quit.

## The window

The window is drawn with [egui](https://github.com/emilk/egui) on the graphics card and exists only while it is open. Closing it frees it and leaves the tray icon and the services running. A page is redrawn when something happens, not all the time, and nothing is measured for a page nobody looks at.

Slow work never runs on the window's thread. `Job` runs it elsewhere and wakes the window when it is done.

One copy runs per person. A second start hands its request to the first through a pipe that only the same account can open. [BUILDING.md](BUILDING.md#command-line) lists the options.

## Changing Windows settings

**Your own settings** are values under `HKEY_CURRENT_USER`, each listed in a catalogue in `customize`. Before a value is written, the old one goes into the journal and onto the disk; afterwards the value is read back. Undo puts the old value back only while the setting still holds what Soltex wrote, so a later change of yours is never lost. If the PC loses power in between, the next start sorts it out.

**Administrator changes** (Full De-Windows) have a catalogue of their own. The app writes a file that names items from it, and Windows asks for permission to start `Soltex.exe --system`. That process accepts only names from the catalogue, keeps its own journal where only administrators can write, and ends.

`guard.rs` lists what neither will ever touch: Defender, the firewall, Windows Update, UAC, Secure Boot and driver signing.

A watcher looks twice a day whether Windows has changed something back, and offers to restore it.

## Taskbar

Windows 11 draws its taskbar with XAML inside Explorer, so that is where it has to be changed. The app copies `SoltexTaskbar.dll` into the data folder under a name made from its content, and brings it into Explorer with a message hook that lasts a moment. The DLL then attaches through Windows' XAML diagnostics interface, changes the background and the elements the settings name, and keeps every original value so it can put it back.

The app decides which look each display gets: desktop, window open, maximized, Start, Search, Task View or battery saver. When the app ends, even by a crash, the helper returns every taskbar to the desktop look. The DLL itself stays loaded until Explorer restarts.

## Audio

Volumes, devices and outputs per app are Windows' own settings, changed through Core Audio. If SteelSeries Sonar is in charge, Soltex changes Sonar instead.

Sound processing runs in a second process, so a fault there can't take the app down, and the other way round. Each device has its own thread and clock. Capture threads process the sound once and put it into a queue for each output; output threads convert it to their own rate, correct for the two clocks drifting apart, and mix. Nothing on those threads allocates memory, touches a file or waits for another device.

Noise removal is a Rust version of [RNNoise](https://github.com/xiph/rnnoise) with its original weights.

## Cooling

USB coolers are reached through Windows' own HID driver. The Kraken keeps its curves itself and follows them with Soltex closed. The fan controller takes only fixed speeds, so Soltex follows its curves live and leaves a safe speed behind when it quits.

Motherboard headers need a driver and administrator rights. The helper service uses [PawnIO](https://pawnio.eu), which you install separately, and runs its curve by itself. It gives every header back to the BIOS when it stops, and removes itself if Soltex is gone.

Some limits can't be changed: the pump never runs below 30%, fans never below 25%, and everything runs at full speed from 50 °C coolant or when a sensor stops answering. While another program that sets the coolers is running, Soltex only reads.

## Vigil

The lock covers every display with its own windows and takes the keyboard and mouse. Windows stays unlocked underneath, so everything keeps running.

A second process, the guard, watches the first. If the lock crashes, hangs or is ended, the guard switches the displays back on and locks Windows itself. Anything unexpected ends the same way: Ctrl+Alt+Del, Win+L, an administrator prompt, a window that takes the focus. Signing in to Windows always ends the lock, so a forgotten PIN never locks you out.

## Files

| Where | What |
| --- | --- |
| `%LOCALAPPDATA%\Soltex\Settings` | Preferences |
| `%LOCALAPPDATA%\Soltex\Customize` | The history of settings changes |
| `%LOCALAPPDATA%\Soltex\Audio` | Channels, sounds and outputs per app |
| `%LOCALAPPDATA%\Soltex\Security`, `Imports` | Quarantine, activity log, the folder whose files are checked |
| `%LOCALAPPDATA%\Soltex\Taskbar`, `logs` | The taskbar helper and its log, crash reports |
| `%LOCALAPPDATA%\Vigil` | The lock's settings, recordings and log |
| `%ProgramData%\Soltex` | The administrator history and the fan helper's settings, writable only by administrators |
| `HKCU\Software\Soltex\Taskbar` | What the taskbar helper should show |

File names and formats are the same as in versions 1.x, so an update keeps everything. Uninstalling leaves these folders, because they hold what is needed to undo changes.

## Rules for new code

- Every change to Windows goes through a catalogue and a journal. No exceptions for small ones.
- A service does nothing while its feature is off.
- Tests use made-up devices, folders and registries. They never change the PC they run on.
- Unsafe code stays in small functions next to the Windows call it is for.

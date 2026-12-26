<p align="center">
  <img src="docs/images/logo.png" width="96" alt="Soltex logo">
</p>

<h1 align="center">Soltex</h1>

<p align="center">
  A quieter, cleaner Windows 11, in one small app. Every change can be undone.
</p>

<p align="center">
  <a href="https://github.com/cel3bi/soltex/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/cel3bi/soltex/ci.yml?branch=main&label=tests" alt="Tests"></a>
  <a href="https://github.com/cel3bi/soltex/releases/latest"><img src="https://img.shields.io/github/v/release/cel3bi/soltex?label=release" alt="Latest release"></a>
  <a href="https://github.com/cel3bi/soltex/releases"><img src="https://img.shields.io/github/downloads/cel3bi/soltex/total?label=downloads" alt="Downloads"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue" alt="GPL-3.0 licence"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4" alt="Windows 10 and 11">
</p>

<p align="center">
  <a href="https://github.com/cel3bi/soltex/releases/latest"><b>Download</b></a> ·
  <a href="#features">Features</a> ·
  <a href="#building-from-source">Build</a>
</p>

<p align="center">
  <img src="docs/images/taskbar.png" width="760" alt="The Taskbar page in Soltex">
</p>

Soltex turns off the ads, tips and tracking in Windows, restyles the taskbar, makes your microphone sound better, keeps your fans quiet and locks the PC when you walk away. It is written in Rust, runs from the notification area, and keeps a history of every Windows setting it changes so you can put things back.

## Installation

1. Download **`Soltex-<version>-win-x64-setup.exe`** from the [latest release](https://github.com/cel3bi/soltex/releases/latest).
2. Run it. It installs for your account only, so no administrator rights are needed.
3. Open **Soltex** from the Start menu. Nothing in Windows changes until you turn it on.

Prefer not to install? Unzip `Soltex-<version>-win-x64.zip` anywhere and run `Soltex.exe`.

Soltex is not code-signed yet, so Windows SmartScreen may warn you the first time. Choose **More info**, then **Run anyway**. Each release lists the SHA-256 of its files.

## Features

**Windows, without the noise**
- One click turns off ads, suggestions, tips, web results in search and diagnostic extras. **Full De-Windows** (asks for administrator) also covers telemetry services, Copilot, Recall and built-in apps, with every item listed before anything changes.
- Start, File Explorer, Appearance, Multitasking and Privacy settings in plain words, with automatic dark mode by time of day.
- Defender, the firewall, UAC and Windows Update are never turned off.

**Taskbar**, inspired by [TranslucentTB](https://github.com/TranslucentTB/TranslucentTB) and [Windhawk](https://github.com/ramensoftware/windhawk) mods
- Clear, blur, acrylic or opaque, with its own color and opacity for each state: desktop, window open or maximized, Start, Search, Task View, battery saver. Each display follows its own windows.
- Hide the running-app line, choose what the clock shows, change icon size and corners, scroll over the taskbar for volume.

**Audio**
- Pick your headphones and your microphone from one list each, with volume and a live level. Works with SteelSeries Sonar when it is in use.
- AI noise removal ([RNNoise](https://github.com/xiph/rnnoise)) keeps your voice and drops keyboards, clicks and fans.
- A curve equalizer you drag, plus noise gate, compressor and limiter. You hear every change as you make it.
- A mixer for Game, Chat, Media and Aux, and volume and output per app.

**Vigil**
- Lock the PC when you step away while everything keeps running: screens go black, and any key brings up the PIN box.
- A wrong PIN can start a countdown with a loud alarm, a camera recording and an alert to your phone.
- A second process watches the lock. If anything goes wrong, the normal Windows lock takes over, so you can always sign in.
- Optional: sign in to Windows with the same PIN, kept in the PC's TPM chip.

**Cooling**, inspired by [liquidctl](https://github.com/liquidctl/liquidctl) and [Fan Control](https://github.com/Rem0o/FanControl.Releases)
- Quiet, Balanced and Performance presets, or draw your own curves for the pump, radiator and case fans.
- NZXT Kraken 2023, RGB & Fan Controller and Smart Device V2 without NZXT software, and motherboard fan headers through a small helper service.
- Limits that can't be turned off keep the pump and fans moving, and everything runs at full speed when the coolant is hot or a sensor stops answering.

**Desktop**, inspired by Fences and Rainmeter
- Groups that show a folder or your own shortcuts, clock and system widgets, and a video as your wallpaper.

**Tools**, inspired by [PowerToys](https://github.com/microsoft/PowerToys)
- Text extractor, window zones, batch rename with undo, key remapping, always on top, color picker, keep awake and startup apps.

**And also**
- **History** lists every change, each with an Undo button. If a Windows update turns something back on, Soltex tells you and offers to put it back.
- Press Ctrl+K to find any setting. Export your whole setup and import it on another PC.
- Works with the keyboard, screen readers, high contrast, and text up to 200%.

<p align="center">
  <img src="docs/images/audio.png" width="49%" alt="The Audio page">
  <img src="docs/images/vigil.png" width="49%" alt="The Vigil page">
</p>

## Requirements

Windows 11, or Windows 10 version 2004 and later, on a 64-bit PC. The taskbar look needs Windows 11.

## Uninstalling

Open **Settings › Apps › Installed apps** in Windows, find Soltex and choose **Uninstall**. Use **Undo all** in History first if you want Windows as it was. Your settings and the change history stay in `%LOCALAPPDATA%\Soltex` and `%ProgramData%\Soltex`; delete those folders to remove everything.

## Building from source

You need [Rust](https://rustup.rs) and the Visual Studio C++ build tools.

```powershell
git clone https://github.com/cel3bi/soltex
cd soltex
cargo run --release -p soltex-app
```

[docs/BUILDING.md](docs/BUILDING.md) covers the tests and the installer, and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) how it fits together.

## Contributing

Bug reports and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first. To report a security problem, see [SECURITY.md](SECURITY.md).

## Privacy

No telemetry, no account, no ads. Soltex sends nothing about you anywhere. The only things that leave your PC are the ones you set up: a Vigil alert goes to the link you paste in, and nowhere else.

## Acknowledgements

- [egui](https://github.com/emilk/egui) draws the app, and [windows-rs](https://github.com/microsoft/windows-rs) talks to Windows. Every library is listed in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
- [RNNoise](https://github.com/xiph/rnnoise) by Xiph for noise removal.
- The protocol notes of [liquidctl](https://github.com/liquidctl/liquidctl) and the Linux hwmon documentation, which describe how NZXT coolers talk over USB.
- TranslucentTB, Windhawk, PowerToys, Fences, Start11, [Rainmeter](https://github.com/rainmeter/rainmeter) and Winaero Tweaker inspired many of the features. Soltex contains none of their code.

## License

Soltex is free software under the [GNU General Public License, version 3](LICENSE) or later. Versions before 2.0 were released under the MIT License.

Soltex is not affiliated with Microsoft, SteelSeries, NZXT or any project named above.

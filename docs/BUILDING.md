# Building Soltex

## What you need

- Windows 10 version 2004 or later, 64-bit
- [Rust](https://rustup.rs) 1.92 or newer with the `x86_64-pc-windows-msvc` toolchain
- The **Desktop development with C++** part of the Visual Studio Build Tools (Rust uses its linker)
- [Inno Setup 6](https://jrsoftware.org/isinfo.php), only for the installer
- Python 3, only for `tools/`

There is no C or C++ code to compile and nothing to download by hand: Cargo fetches the libraries, and `Cargo.lock` pins them.

## Build and run

```powershell
cargo run --release -p soltex-app
```

This starts Soltex with your real settings. To try things without touching them, give it a folder of its own:

```powershell
cargo run --release -p soltex-app -- --profile-dir C:\Temp\soltex-try
```

A copy with its own folder leaves the taskbar, the fans and the start-up entry to the installed one, and both can run at the same time.

## Command line

| Option | What it does |
| --- | --- |
| `--tray` | Starts in the notification area, without a window |
| `--audio` | Opens the Audio page |
| `--lock` | Locks the PC with Vigil |
| `--quit` | Asks the running copy to quit. Exit code 0: it quit; 1: none was running; 2: it stays open; 3: it did not answer |
| `--profile-dir <folder>` | Keeps settings and history in this folder. It must be a full path |

A second start hands its request to the copy that is already running.

## Test

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

The tests change no Windows setting, device or running program, play no sound and show no window. They work on a PC you are using and on one without a sound card or coolers.

Set `SOLTEX_SHOTS` to a folder to keep pictures of every page and control the tests draw:

```powershell
$env:SOLTEX_SHOTS = "$PWD\target\shots"; cargo test -p soltex-ui -p soltex-app
```

The pictures in the README come from three more tests, which show made-up devices and monitors:

```powershell
$env:SOLTEX_SHOTS = "$PWD\docs\images"; cargo test -p soltex-app picture -- --ignored --test-threads=1
```

## Installer and zip

```powershell
installer\get-inno-setup.ps1   # once, if Inno Setup isn't installed
installer\build.ps1
```

`dist\` then holds `Soltex-<version>-win-x64-setup.exe` and `Soltex-<version>-win-x64.zip`.

`installer\test-installer.ps1` installs, upgrades and uninstalls the setup file for real. It refuses to run on a PC that isn't a GitHub Actions runner unless you pass `-AllowOnThisPc`.

After adding or updating a library, run `python tools\make_notices.py`. It rewrites `THIRD-PARTY-NOTICES.txt` and stops if a licence can't be combined with GPL-3.0.

## Releasing

1. Set `version` in the root `Cargo.toml` and add a section with the same number to `CHANGELOG.md`.
2. Push to `main` and wait for the tests.
3. Tag that commit `v<version>` and push the tag. The `release` workflow tests, builds, checks the installer on a clean runner and publishes the release with the section from the changelog and the SHA-256 of each file.

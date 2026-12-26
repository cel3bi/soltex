# Contributing

Thanks for your interest in Soltex. It is released under the [GNU General Public License, version 3](LICENSE) or later, and by contributing you agree that your contributions are released under it too.

## Issues

- Search existing issues first.
- For a bug, include your Windows version and build, the Soltex version, what you did, what you expected and what happened. A screenshot helps for problems with the window; crash reports are in `%LOCALAPPDATA%\Soltex\logs\crash`.
- Report security problems privately as described in [SECURITY.md](SECURITY.md), not in an issue.

## Pull requests

- Keep each pull request to one change, and open an issue first for anything large.
- Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets` and `cargo test --workspace` before opening it.
- Say what changed and how you tested it. Mention anything you could not test, such as a Windows version or hardware you don't have.

## Code

- Match the code around it. Comments are short and say why, not what.
- Every change Soltex makes to Windows can be undone: record the old value before writing, and undo only what still holds the value Soltex wrote. Windows settings go in the catalogue in `crates/customize`.
- New features are off until the person turns them on, and do nothing in the background until then.
- No telemetry and no network traffic the person didn't ask for.
- Tests never change real Windows settings, devices or running programs. Put those behind a trait and test with a fake.
- Colors, sizes and controls come from `crates/ui`. See [docs/DESIGN_SYSTEM.md](docs/DESIGN_SYSTEM.md).
- Treat files, paths and anything read from disk or the network as untrusted. See [docs/SECURITY_MODEL.md](docs/SECURITY_MODEL.md).

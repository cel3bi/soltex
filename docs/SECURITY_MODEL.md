# Security model

What Soltex protects, where it could be attacked, and what it does about it. To report a problem, see [SECURITY.md](../SECURITY.md).

Soltex is not an antivirus. It shows what Windows says about its own protection and adds checks around the places where Soltex itself reads files, changes Windows or starts programs.

## What must never happen

- Turning off, weakening or misreporting Defender or another antivirus, the firewall, UAC, Windows Update, Secure Boot or driver signing.
- The administrator helper doing anything that isn't in its catalogue.
- A file name, path or setting being run as a command.
- Undo overwriting something Soltex didn't write.
- Vigil leaving the owner locked out, or the PC open when the lock fails.
- Data about you leaving the PC, other than an alert you set up yourself.

## Where the lines are

| Between | How it is protected |
| --- | --- |
| The app and the administrator helper | Windows asks every time. The request only names catalogue items. The helper opens the request folder level by level without following links. Its journal is in `%ProgramData%`, where only administrators can write. |
| The app and the audio process | A pipe only the same user can open, and a random secret for each start, passed through standard input. Messages have a fixed list of operations and a size limit. The process ends with the app. |
| The app and Explorer | The taskbar helper runs with the user's own rights in the user's own Explorer. It reads only `HKCU\Software\Soltex\Taskbar`, opens no connections, and stops itself after repeated faults. |
| The app and the fan service | A local pipe with network access denied. Whatever is sent, the service applies its own limits: a pump or fan can't be stopped, and a missing sensor means full speed. |
| Fan hardware | The service talks to the hardware through PawnIO's signed modules, each of which allows only the access it was written for. |
| Files you check | Read once with a size limit, hashed, and shown to Windows' antimalware interface. Links are refused. A clean result means "nothing found", not "trusted". |
| Quarantine and the activity log | Signed with a key that only your Windows account can read. A restored file must still match its hash and never replaces another file. File paths are logged only as keyed hashes. |
| Remote help | Soltex starts a RustDesk that is already installed, after checking its signature and that it hasn't changed. It passes only the ID you type, never a password, and asks first. |
| The Vigil lock | A guard process locks Windows if the lock ends or hangs. The PIN is stored as a slow hash, sealed for your Windows account. |

## Limits

- **Programs running as you can do what you can do.** They can edit Soltex's files, its settings and its journal, or end it. Soltex notices some of this but doesn't claim to stop it.
- **Vigil is a walk-away lock**, for people who pass by, not for an attacker with time and tools. It relies on the Windows lock as its backup, so your Windows account needs a password. Someone who can start the PC from another disk can read an unencrypted drive, with or without Vigil.
- **The taskbar look uses interfaces Microsoft doesn't document.** A Windows update can stop it from working. It then shows Windows' own look.
- **Releases aren't code-signed yet.** Compare the SHA-256 listed with each release if you got the file somewhere else.

## Building and releasing

- `Cargo.lock` pins every library with its hash, and the build refuses to change it. `tools/make_notices.py` fails on a licence that doesn't fit GPL-3.0.
- Every GitHub Action is pinned to a commit. Only the publishing step can write to the repository.
- Releases are built on GitHub from the tagged commit. The installer is installed, upgraded and removed on a clean machine before it is published.
- Soltex doesn't update itself.

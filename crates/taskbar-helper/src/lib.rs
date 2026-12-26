//! The taskbar helper: the part of the taskbar look that runs inside File Explorer.
//!
//! Windows 11 draws its taskbar with XAML. The app brings this DLL onto the taskbar's thread with a message hook for a
//! moment; there it asks the process's own XAML to attach it through the XAML diagnostics API ([`attach`]). Windows then
//! gives it access to the XAML objects and reports every element that joins or leaves the tree ([`com`], [`book`]).
//!
//! It does two things, and can undo both exactly:
//!  1. The look: another brush for the background and the line of every taskbar.
//!  2. Style rules: `under-type|type|name|Owner.Property|value`. Every matching element gets the value.
//!
//! Before a property of an element changes, its own value is kept ([`change`]); it goes back when the look or the rule
//! goes away.
//!
//! **Threads.** XAML objects belong to the thread that made them, so everything with them runs there, from a
//! message-only window made on that thread ([`pass`]). A thread of this DLL ([`worker`]) waits for the app's signal,
//! reads the settings and posts to those windows.
//!
//! **Settings** are values of `HKCU\<key>`, read when the app signals the event `<event>.<process id>`, and so is the
//! report in `Status` ([`settings`] describes both).
//!
//! **Care.** This runs in the user's Explorer. Every way in catches panics, and after a few of them the DLL does
//! nothing any more ([`guard`]). No XAML call and no release of a XAML object happens while the shared state is locked,
//! because XAML may call back at once. Lists are bounded. Once attached the DLL stays loaded until the process ends:
//! XAML holds on to it.
#![allow(non_snake_case)] // the DLL's name

mod abi;
mod attach;
mod book;
mod change;
mod com;
mod config;
mod guard;
mod log;
mod pass;
mod settings;
mod worker;

pub use attach::SoltexTaskbarHook;
pub use com::{DllCanUnloadNow, DllGetClassObject};

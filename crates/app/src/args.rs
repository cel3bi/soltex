//! The command line.

use std::path::PathBuf;

/// Locks the PC with Vigil, and does nothing else.
pub const LOCK: &str = "--lock";
/// Starts this program as the audio engine. Its other arguments are the engine's own.
pub const AUDIO_HOST: &str = "--audio-host";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// A separate data folder, for testing and portable use.
    pub profile: Option<PathBuf>,
    /// Start in the notification area.
    pub tray: bool,
    /// Open the Audio page.
    pub audio: bool,
    /// Open Vigil's page: there is no PIN to lock with yet. No option says this.
    pub vigil: bool,
    /// Ask the running copy to quit, wait for it, and report how that went as the exit code.
    pub quit: bool,
}

impl Options {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--tray" => options.tray = true,
                "--audio" | "--mixer" => options.audio = true,
                "--quit" => options.quit = true,
                "--profile-dir" => {
                    let path = args.next().map(PathBuf::from).filter(|path| path.is_absolute());
                    options.profile = Some(path.ok_or("Provide an absolute path after --profile-dir.")?);
                }
                _ => return Err(format!("Unknown option: {arg}")),
            }
        }
        Ok(options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &[&str]) -> Result<Options, String> {
        Options::parse(line.iter().map(|part| (*part).to_owned()))
    }

    #[test]
    fn reads_every_switch() {
        assert_eq!(parse(&[]).unwrap(), Options::default());
        assert!(parse(&["--tray"]).unwrap().tray);
        assert!(parse(&["--mixer"]).unwrap().audio);
        assert!(parse(&["--quit"]).unwrap().quit);
        assert_eq!(parse(&["--profile-dir", r"C:\x"]).unwrap().profile, Some(PathBuf::from(r"C:\x")));
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        for line in [&["--profile-dir"][..], &["--profile-dir", "x"], &["--what"], &["file.txt"]] {
            assert!(parse(line).is_err(), "{line:?}");
        }
    }
}

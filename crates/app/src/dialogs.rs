//! Windows' own dialogs for choosing files and folders. They run on a worker thread, so Soltex goes on drawing behind them.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use soltex_win::wide;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FILEOPENDIALOGOPTIONS, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PICKFOLDERS,
    FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog, IShellItem, SIGDN_FILESYSPATH,
};
use windows::core::{Interface, PCWSTR, Result};

use crate::app::App;
use crate::job::Job;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choose {
    File,
    Files,
    Folder,
    /// Where to save, starting with this name.
    Save(&'static str),
}

/// A question for the person: which file?
#[derive(Clone, Copy, Debug)]
pub struct Ask {
    pub title: &'static str,
    pub choose: Choose,
    /// What each kind of file is called, and its patterns: `("Pictures", "*.png;*.jpg")`.
    pub kinds: &'static [(&'static str, &'static str)],
}

impl App {
    /// Asks, and gives `answer` what was chosen: nothing when the person closed the dialog.
    pub fn ask_for_files(&self, answer: &mut Job<Vec<PathBuf>>, ask: Ask) {
        let owner = self.window.load(Ordering::Relaxed);
        #[cfg(test)]
        let run = {
            let picked = std::mem::take(&mut crate::hub::lock(&self.made_up).picked);
            move |_: isize, _: Ask| picked
        };
        answer.start(self, move || run(owner, ask));
    }
}

/// Blocks until the person answered.
#[cfg_attr(test, allow(dead_code))]
fn run(owner: isize, ask: Ask) -> Vec<PathBuf> {
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_err() {
            return Vec::new();
        }
        // Closing the dialog is an error to Windows; here it is just no answer.
        let answer = show(HWND(owner as *mut _), ask).unwrap_or_default();
        CoUninitialize();
        answer
    }
}

#[cfg_attr(test, allow(dead_code))]
unsafe fn show(owner: HWND, ask: Ask) -> Result<Vec<PathBuf>> {
    unsafe {
        let (dialog, several): (IFileDialog, Option<IFileOpenDialog>) = if let Choose::Save(name) = ask.choose {
            let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetFileName(PCWSTR(wide(name).as_ptr()))?;
            (dialog.cast()?, None)
        } else {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            (dialog.cast()?, (ask.choose == Choose::Files).then_some(dialog))
        };
        let more: FILEOPENDIALOGOPTIONS = match ask.choose {
            Choose::File => FOS_FILEMUSTEXIST,
            Choose::Files => FOS_FILEMUSTEXIST | FOS_ALLOWMULTISELECT,
            Choose::Folder => FOS_PICKFOLDERS,
            Choose::Save(_) => FOS_OVERWRITEPROMPT,
        };
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | more)?;
        dialog.SetTitle(PCWSTR(wide(ask.title).as_ptr()))?;
        let kinds: Vec<(Vec<u16>, Vec<u16>)> = ask.kinds.iter().map(|(name, patterns)| (wide(name), wide(patterns))).collect();
        let kinds: Vec<COMDLG_FILTERSPEC> = kinds
            .iter()
            .map(|(name, patterns)| COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(patterns.as_ptr()) })
            .collect();
        if !kinds.is_empty() {
            dialog.SetFileTypes(&kinds)?;
        }
        if let Choose::Save(name) = ask.choose
            && let Some((_, ending)) = name.rsplit_once('.')
        {
            dialog.SetDefaultExtension(PCWSTR(wide(ending).as_ptr()))?;
        }
        dialog.Show(if owner.is_invalid() { None } else { Some(owner) })?;
        let Some(several) = several else { return Ok(vec![path(&dialog.GetResult()?)?]) };
        let items = several.GetResults()?;
        (0..items.GetCount()?).map(|index| path(&items.GetItemAt(index)?)).collect()
    }
}

#[cfg_attr(test, allow(dead_code))]
unsafe fn path(item: &IShellItem) -> Result<PathBuf> {
    unsafe {
        let text = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = text.to_string().map(PathBuf::from).unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        Ok(path)
    }
}

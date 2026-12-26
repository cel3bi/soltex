//! The folders next to Start's power button. Windows keeps the list as GUIDs in one binary value.

use std::io;

use soltex_win::registry::{self, Hive, Value};

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Start";
const VALUE: &str = "VisiblePlaces";

/// A folder's id as Windows stores it: 16 bytes, the first three fields little-endian.
type Id = [u8; 16];

const fn id(value: u128) -> Id {
    let b = value.to_be_bytes();
    [b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]
}

/// A folder Start can show, in the order Start shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartFolder {
    Settings,
    FileExplorer,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    Network,
    User,
}

impl StartFolder {
    pub const ALL: [Self; 9] = [
        Self::Settings,
        Self::FileExplorer,
        Self::Documents,
        Self::Downloads,
        Self::Music,
        Self::Pictures,
        Self::Videos,
        Self::Network,
        Self::User,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Settings => "Settings",
            Self::FileExplorer => "File Explorer",
            Self::Documents => "Documents",
            Self::Downloads => "Downloads",
            Self::Music => "Music",
            Self::Pictures => "Pictures",
            Self::Videos => "Videos",
            Self::Network => "Network",
            // As the desktop icons on the Appearance page call it.
            Self::User => "Your user folder",
        }
    }

    /// From Windows' own table in StartDocked.dll.
    const fn id(self) -> Id {
        id(match self {
            Self::Settings => 0x52730886_51AA_4243_9F7B_2776584659D4,
            Self::FileExplorer => 0x148A24BC_D60C_4289_A080_6ED9BBA24882,
            Self::Documents => 0x2D34D5CE_FA5A_4543_82F2_22E6EAF7773C,
            Self::Downloads => 0xE367B32F_89DE_4355_BFCE_61F37B18A937,
            Self::Music => 0xB00B0620_7F51_4C32_AA1E_34CC547F7315,
            Self::Pictures => 0x383F07A0_E80A_4C80_B05A_86DB845DBC4D,
            Self::Videos => 0x42B3A5C5_7D86_42F4_80A4_93FACA7A88B5,
            Self::Network => 0xFE758144_080D_42AE_8BDA_34ED97B66394,
            Self::User => 0x74BDB04A_F94A_4F68_8BD6_4398071DA8BC,
        })
    }
}

/// The folders Start shows now.
pub fn start_folders() -> io::Result<Vec<StartFolder>> {
    let ids = read(KEY)?;
    Ok(StartFolder::ALL.into_iter().filter(|folder| ids.contains(&folder.id())).collect())
}

/// Shows or hides one folder. An error is a sentence for the person.
pub fn show_start_folder(folder: StartFolder, shown: bool) -> Result<(), String> {
    set(KEY, folder, shown).map_err(|error| format!("Start folders could not be changed: {}", crate::plain(&error)))
}

fn read(key: &str) -> io::Result<Vec<Id>> {
    let Some(Value::Binary(bytes)) = registry::read(Hive::CurrentUser, key, VALUE)? else { return Ok(Vec::new()) };
    Ok(bytes.as_chunks().0.to_vec())
}

/// Keeps Windows' order, and folders this app has no name for after the others.
fn set(key: &str, folder: StartFolder, shown: bool) -> io::Result<()> {
    let before = read(key)?;
    let known = StartFolder::ALL.into_iter().filter(|f| if *f == folder { shown } else { before.contains(&f.id()) }).map(StartFolder::id);
    let others = before.iter().copied().filter(|id| StartFolder::ALL.iter().all(|f| f.id() != *id));
    let bytes: Vec<u8> = known.chain(others).flatten().collect();
    registry::write(Hive::CurrentUser, key, VALUE, &Value::Binary(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::RegistrySandbox;

    #[test]
    fn folders_follow_windows_order() {
        let sandbox = RegistrySandbox::new();
        let key = sandbox.0.as_str();
        assert!(read(key).unwrap().is_empty());
        set(key, StartFolder::Downloads, true).unwrap();
        set(key, StartFolder::Settings, true).unwrap();
        assert_eq!(read(key).unwrap(), [StartFolder::Settings.id(), StartFolder::Downloads.id()]);
        set(key, StartFolder::Settings, true).unwrap();
        set(key, StartFolder::Settings, false).unwrap();
        assert_eq!(read(key).unwrap(), [StartFolder::Downloads.id()]);
    }

    #[test]
    fn folders_nobody_knows_stay() {
        let sandbox = RegistrySandbox::new();
        let key = sandbox.0.as_str();
        let mut bytes = vec![9_u8; 16];
        bytes.extend(StartFolder::Music.id());
        bytes.push(1); // half an id at the end
        registry::write(Hive::CurrentUser, key, VALUE, &Value::Binary(bytes)).unwrap();
        set(key, StartFolder::Settings, true).unwrap();
        assert_eq!(read(key).unwrap(), [StartFolder::Settings.id(), StartFolder::Music.id(), [9; 16]]);
    }

    #[test]
    fn ids_are_stored_the_way_windows_does() {
        assert_eq!(StartFolder::Settings.id()[..10], [0x86, 0x08, 0x73, 0x52, 0xAA, 0x51, 0x43, 0x42, 0x9F, 0x7B]);
        assert!(StartFolder::ALL.iter().any(|f| f.name() == "Your user folder"));
        assert!(start_folders().is_ok());
    }
}

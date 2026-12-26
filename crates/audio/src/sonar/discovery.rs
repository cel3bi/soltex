//! Finds the installed Sonar's local service: only ports the installed program itself listens on, on this PC only.
//! Nothing is scanned.

use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use windows::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

use super::client::{SonarApi, SonarPc};
use super::http::Http;
use crate::error::{Error, Result};
use crate::process::ProcessHandle;
use crate::routing::same_path;

const PROGRAM: &str = "SteelSeriesSonar.exe";
const LISTENING: u32 = 2;
const IPV4: u32 = 2;
const LARGEST_TABLE: u32 = 16 * 1024 * 1024;

/// The Sonar installed on this PC.
pub(super) struct InstalledSonar {
    program: Option<PathBuf>,
}

impl InstalledSonar {
    pub fn new() -> Self {
        Self { program: installed_program() }
    }
}

fn installed_program() -> Option<PathBuf> {
    soltex_win::paths::program_files().map(|folder| folder.join(r"SteelSeries\GG\apps\sonar").join(PROGRAM))
}

/// Whether SteelSeries Sonar is installed. Looks for one file.
pub fn is_installed() -> bool {
    installed_program().is_some_and(|program| program.is_file())
}

impl SonarPc for InstalledSonar {
    fn is_installed(&self) -> bool {
        self.program.as_ref().is_some_and(|program| program.is_file())
    }

    fn candidates(&mut self, stop: &Arc<AtomicBool>) -> Result<Vec<Box<dyn SonarApi>>> {
        let Some(program) = &self.program else { return Ok(Vec::new()) };
        let processes = processes_of(program);
        if processes.is_empty() {
            return Ok(Vec::new());
        }
        let ports = listening_ports(&processes)?;
        Ok(ports.into_iter().map(|port| Box::new(Http::new(port, stop.clone())) as Box<dyn SonarApi>).collect())
    }
}

impl SonarApi for Http {
    fn get(&mut self, path: &str) -> Result<String> {
        let answer = self.request("GET", path)?;
        if answer.status != 200 {
            return Err(Error::new(format!("Sonar state is unavailable (HTTP {}).", answer.status)));
        }
        Ok(answer.text)
    }

    fn put(&mut self, path: &str) -> Result<()> {
        let answer = self.request("PUT", path)?;
        if !(200..300).contains(&answer.status) {
            return Err(Error::new(format!("Sonar rejected the command (HTTP {}). Refresh the mixer and retry.", answer.status)));
        }
        Ok(())
    }
}

/// Running processes started from exactly this file. One that ended or can't be looked at doesn't count.
fn processes_of(program: &Path) -> Vec<u32> {
    struct List(HANDLE);
    impl Drop for List {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
    let program = program.to_string_lossy();
    let Ok(list) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }).map(List) else { return Vec::new() };
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut found = Vec::new();
    let mut next = unsafe { Process32FirstW(list.0, &mut entry) };
    while next.is_ok() {
        if soltex_win::from_wide(&entry.szExeFile).eq_ignore_ascii_case(PROGRAM) {
            let path = ProcessHandle::open(entry.th32ProcessID).and_then(|process| process.path());
            if path.is_some_and(|path| same_path(&path, &program)) {
                found.push(entry.th32ProcessID);
            }
        }
        next = unsafe { Process32NextW(list.0, &mut entry) };
    }
    found
}

fn listening_ports(processes: &[u32]) -> Result<Vec<u16>> {
    let mut size = 0;
    let status = unsafe { GetExtendedTcpTable(None, &mut size, false, IPV4, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    if status != ERROR_INSUFFICIENT_BUFFER.0 || size == 0 || size > LARGEST_TABLE {
        return Err(Error::new(format!("Windows could not inventory Sonar listeners (error {status}).")));
    }
    // Room for listeners that appear between the two calls; whole words, because the table is made of them.
    size += 4096;
    let mut table = vec![0_u32; (size as usize).div_ceil(4)];
    let status = unsafe { GetExtendedTcpTable(Some(table.as_mut_ptr().cast()), &mut size, false, IPV4, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    if status != NO_ERROR.0 {
        return Err(Error::new(format!("Windows listener inventory changed (error {status}); retry discovery.")));
    }
    let words = table.len().min(size as usize / 4);
    ports_in(&table[..words], processes)
}

/// Ports in a listener table that belong to these processes and are open to this PC only.
fn ports_in(table: &[u32], processes: &[u32]) -> Result<Vec<u16>> {
    const ROW: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    let invalid = || Error::new("Windows returned an invalid listener table.");
    let (count, rows) = table.split_first().ok_or_else(invalid)?;
    let rows = (*count as usize).checked_mul(ROW).and_then(|words| rows.get(..words)).ok_or_else(invalid)?;
    let mut ports = Vec::new();
    for row in rows.chunks(ROW) {
        let [state, address, port, _, _, process] = *row else { return Err(invalid()) };
        // Both are in network order, whatever this PC's own order is.
        let address = address.to_ne_bytes();
        let port = port.to_ne_bytes();
        let port = u16::from_be_bytes([port[0], port[1]]);
        if state == LISTENING && address == [127, 0, 0, 1] && port != 0 && processes.contains(&process) && !ports.contains(&port) {
            ports.push(port);
        }
    }
    Ok(ports)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCALHOST: u32 = u32::from_ne_bytes([127, 0, 0, 1]);

    fn row(state: u32, address: u32, port: u16, process: u32) -> [u32; 6] {
        let port = port.to_be_bytes();
        [state, address, u32::from_ne_bytes([port[0], port[1], 0, 0]), 0, 0, process]
    }

    #[test]
    fn only_the_programs_own_ports_on_this_pc_count() {
        let rows = [
            row(LISTENING, LOCALHOST, 50_123, 7),
            row(LISTENING, LOCALHOST, 50_123, 7),
            row(LISTENING, LOCALHOST, 80, 8),
            row(LISTENING, 0, 443, 7),
            row(LISTENING, u32::from_ne_bytes([192, 168, 0, 2]), 444, 7),
            row(5, LOCALHOST, 445, 7),
            row(LISTENING, LOCALHOST, 0, 7),
            row(LISTENING, LOCALHOST, 6327, 9),
        ];
        let mut table = vec![rows.len() as u32];
        table.extend(rows.iter().flatten());
        assert_eq!(ports_in(&table, &[7, 9]).unwrap(), [50_123, 6327]);
        assert!(ports_in(&table[..table.len() - 1], &[7]).is_err(), "a table that says it is longer than it is");
        assert!(ports_in(&[u32::MAX], &[7]).is_err());
        assert!(ports_in(&[], &[7]).is_err());
        assert_eq!(ports_in(&[0], &[7]).unwrap(), Vec::<u16>::new());
    }

    #[test]
    fn windows_table_and_process_list_can_be_read() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ports = listening_ports(&[std::process::id()]).unwrap();
        assert!(ports.contains(&listener.local_addr().unwrap().port()));
        assert_eq!(processes_of(Path::new(r"C:\Not Sonar\SteelSeriesSonar.exe")), Vec::<u32>::new());
    }
}

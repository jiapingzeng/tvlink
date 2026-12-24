//! Notices when this PC is used from another device.

use std::{collections::BTreeSet, ffi::c_void};

use windows::{
    Win32::{
        Foundation::{CloseHandle, NO_ERROR},
        NetworkManagement::IpHelper::{
            GetExtendedUdpTable, MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID, MIB_UDPROW_OWNER_PID,
            MIB_UDPTABLE_OWNER_PID, UDP_TABLE_OWNER_PID,
        },
        Networking::WinSock::{AF_INET, AF_INET6},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
            },
            RemoteDesktop::{WTS_SESSION_INFOW, WTSActive, WTSEnumerateSessionsW, WTSFreeMemory},
        },
    },
    core::PWSTR,
};

/// How many looks in a row have to find nobody. A stream may stop for a moment
/// to change its resolution.
const GONE: u8 = 4;

/// Whether someone uses this PC through Sunshine or remote desktop.
pub fn in_use() -> bool {
    remote_desktop() || streaming()
}

/// Turns repeated looks into starts and ends.
#[derive(Default)]
pub struct Watch {
    active: bool,
    missed: u8,
}

impl Watch {
    /// `Some` when it changed.
    pub fn look(&mut self, in_use: bool) -> Option<bool> {
        self.missed = if in_use { 0 } else { self.missed.saturating_add(1) };
        let active = in_use || (self.active && self.missed < GONE);
        (std::mem::replace(&mut self.active, active) != active).then_some(active)
    }
}

/// Sunshine opens the ports for control, picture and sound only while it streams.
fn streaming() -> bool {
    let servers = processes("sunshine.exe");
    !servers.is_empty() && three_in_a_row(&udp_ports(&servers))
}

/// Their numbers follow each other, wherever the user moved them. A single port
/// can be open for other reasons, such as looking for the router.
fn three_in_a_row(ports: &BTreeSet<u16>) -> bool {
    ports.iter().any(|p| (1..=2).all(|n| p.checked_add(n).is_some_and(|p| ports.contains(&p))))
}

fn processes(name: &str) -> BTreeSet<u32> {
    let mut found = BTreeSet::new();
    // SAFETY: the entry says how large it is, and the snapshot is closed once.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more.is_ok() {
            let end = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case(name) {
                found.insert(entry.th32ProcessID);
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
    }
    found
}

fn udp_ports(owners: &BTreeSet<u32>) -> BTreeSet<u16> {
    let mut ports = BTreeSet::new();
    let mut add = |owner: u32, port: u32| {
        if owners.contains(&owner) {
            ports.insert(u16::from_be(port as u16));
        }
    };
    if let Some(table) = udp_table(AF_INET.0.into()) {
        // SAFETY: Windows filled the buffer with this structure and says how many rows follow.
        unsafe {
            let head = table.as_ptr().cast::<MIB_UDPTABLE_OWNER_PID>();
            let rows = (&raw const (*head).table).cast::<MIB_UDPROW_OWNER_PID>();
            for i in 0..(*head).dwNumEntries as usize {
                let row = rows.add(i).read();
                add(row.dwOwningPid, row.dwLocalPort);
            }
        }
    }
    if let Some(table) = udp_table(AF_INET6.0.into()) {
        // SAFETY: as above.
        unsafe {
            let head = table.as_ptr().cast::<MIB_UDP6TABLE_OWNER_PID>();
            let rows = (&raw const (*head).table).cast::<MIB_UDP6ROW_OWNER_PID>();
            for i in 0..(*head).dwNumEntries as usize {
                let row = rows.add(i).read();
                add(row.dwOwningPid, row.dwLocalPort);
            }
        }
    }
    ports
}

/// The table as Windows writes it, in a buffer aligned for it.
fn udp_table(family: u32) -> Option<Vec<u64>> {
    let mut size = 0_u32;
    let mut buffer: Vec<u64> = Vec::new();
    // It can grow between asking for its size and reading it.
    for _ in 0..5 {
        let target = (!buffer.is_empty()).then(|| buffer.as_mut_ptr().cast::<c_void>());
        // SAFETY: `size` is the buffer's size in bytes, or 0 without one.
        let result = unsafe { GetExtendedUdpTable(target, &mut size, false, family, UDP_TABLE_OWNER_PID, 0) };
        if result == NO_ERROR.0 && target.is_some() {
            return Some(buffer);
        }
        size += 1024;
        buffer = vec![0; (size as usize).div_ceil(8)];
        size = (buffer.len() * 8) as u32;
    }
    None
}

/// Whether a session in use is shown somewhere other than on this PC.
fn remote_desktop() -> bool {
    let (mut sessions, mut count) = (std::ptr::null_mut::<WTS_SESSION_INFOW>(), 0);
    // SAFETY: Windows returns `count` entries, which are read before they are freed.
    unsafe {
        if WTSEnumerateSessionsW(None, 0, 1, &mut sessions, &mut count).is_err() || sessions.is_null() {
            return false;
        }
        let list = std::slice::from_raw_parts(sessions, count as usize);
        let name = |name: PWSTR| if name.is_null() { String::new() } else { name.to_string().unwrap_or_default() };
        let remote = list.iter().any(|s| s.State == WTSActive && is_remote(&name(s.pWinStationName)));
        WTSFreeMemory(sessions.cast());
        remote
    }
}

fn is_remote(station: &str) -> bool {
    !station.is_empty() && !station.eq_ignore_ascii_case("console")
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;

    use super::*;

    #[test]
    fn a_short_break_is_not_an_end() {
        let mut watch = Watch::default();
        assert_eq!(watch.look(false), None);
        assert_eq!(watch.look(true), Some(true));
        for in_use in [true, false, false, false, true, false, false, false] {
            assert_eq!(watch.look(in_use), None);
        }
        assert_eq!(watch.look(false), Some(false));
        assert_eq!(watch.look(false), None);
    }

    #[test]
    fn a_stream_has_three_ports_in_a_row() {
        let ports = |list: &[u16]| three_in_a_row(&list.iter().copied().collect());
        assert!(ports(&[47998, 47999, 48000]) && ports(&[5353, 50009, 50010, 50011]));
        assert!(!ports(&[]) && !ports(&[47998]) && !ports(&[1900, 47998, 47999]) && !ports(&[65534, 65535]));
    }

    #[test]
    fn finds_the_ports_of_a_program() {
        let four = UdpSocket::bind("127.0.0.1:0").unwrap();
        let six = UdpSocket::bind("[::1]:0").unwrap();
        let ports = [&four, &six].map(|s| s.local_addr().unwrap().port());
        let name = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        let me = processes(&name.to_uppercase());
        assert!(me.contains(&std::process::id()));
        let found = udp_ports(&me);
        assert!(ports.iter().all(|p| found.contains(p)), "{ports:?} {found:?}");
        drop((four, six));
        assert!(!ports.iter().any(|p| udp_ports(&me).contains(p)));
        assert!(udp_ports(&BTreeSet::new()).is_empty());
    }

    #[test]
    fn tells_remote_sessions_apart() {
        assert!(is_remote("RDP-Tcp#3"));
        assert!(!is_remote("Console") && !is_remote(""));
    }

    /// Prints what this PC says, for checking by hand.
    #[test]
    #[ignore = "depends on how this PC is used"]
    fn shows_the_present_state() {
        println!("remote desktop {}, streaming {}", remote_desktop(), streaming());
    }
}

//! Desktop clock and sync node key backed by the MiRef data directory.
use ref_core::{Device, ProcessState};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Desktop implementation of [`Device`] using `SystemTime` and `sync/node.key`.
pub struct DesktopDevice {
    default_root: PathBuf,
    key_path: PathBuf,
    cached_node_id: OnceLock<String>,
    cached_machine: OnceLock<String>,
    /// A fixed UTC clock for the screen harness, so dated rows read like the approved demos.
    frozen: Option<u64>,
}

impl DesktopDevice {
    /// Create a device rooted at the MiRef data directory.
    pub fn new(root: &Path) -> Self {
        Self {
            default_root: root.to_path_buf(),
            key_path: root.join("sync").join("node.key"),
            cached_node_id: OnceLock::new(),
            cached_machine: OnceLock::new(),
            frozen: None,
        }
    }

    /// Stop the clock at `now_ms` UTC.
    pub fn frozen_at(mut self, now_ms: u64) -> Self {
        self.frozen = Some(now_ms);
        self
    }
}

fn detect_machine_name() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid writable memory of length `buf.len()`.
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let name = String::from_utf8_lossy(&buf[..end]).trim().to_owned();
            if !name.is_empty() {
                return name.strip_suffix(".local").unwrap_or(&name).to_owned();
            }
        }
    }
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "This device".into()
}

/// Whether process `pid` on this machine is running, with its start stamp (see [`ProcessState`]).
///
/// A process of another user is reported running (its start stamp may be unknown): only a pid
/// that is certainly gone, or certainly reused, frees a board lock early.
#[cfg(unix)]
pub fn process_state(pid: u32) -> ProcessState {
    let Ok(raw) = libc::pid_t::try_from(pid) else { return ProcessState::Unknown };
    if raw <= 0 {
        return ProcessState::Unknown;
    }
    // SAFETY: signal 0 only checks that the process exists and may be signalled.
    if unsafe { libc::kill(raw, 0) } != 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => ProcessState::Gone,
            Some(libc::EPERM) => ProcessState::Running { started: 0 },
            _ => ProcessState::Unknown,
        };
    }
    ProcessState::Running { started: process_start(raw).unwrap_or(0) }
}

/// Start time of `pid` in microseconds since the Unix epoch.
#[cfg(target_os = "macos")]
fn process_start(pid: libc::pid_t) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is writable memory of exactly `size` bytes for PROC_PIDTBSDINFO.
    let read = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) };
    if read != size {
        return None;
    }
    // SAFETY: proc_pidinfo filled the whole struct.
    let info = unsafe { info.assume_init() };
    Some(info.pbi_start_tvsec.saturating_mul(1_000_000).saturating_add(info.pbi_start_tvusec))
}

/// Start time of `pid` in clock ticks since boot (`/proc/<pid>/stat` field 22).
#[cfg(all(unix, not(target_os = "macos")))]
fn process_start(pid: libc::pid_t) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may hold spaces and parentheses; fields after its closing ')' start at 3.
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

/// Whether process `pid` on this machine is running, with its creation time as start stamp.
#[cfg(windows)]
pub fn process_state(pid: u32) -> ProcessState {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return ProcessState::Unknown;
    }
    // SAFETY: plain Win32 calls on a handle this function opens and closes.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return if GetLastError() == ERROR_INVALID_PARAMETER {
                ProcessState::Gone
            } else {
                ProcessState::Running { started: 0 }
            };
        }
        let mut code = 0u32;
        let exited = GetExitCodeProcess(handle, &mut code) != 0 && code != STILL_ACTIVE as u32;
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
        let started = if GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user) != 0 {
            (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
        } else {
            0
        };
        CloseHandle(handle);
        if exited { ProcessState::Gone } else { ProcessState::Running { started } }
    }
}

#[cfg(not(any(unix, windows)))]
pub fn process_state(_pid: u32) -> ProcessState {
    ProcessState::Unknown
}

impl Device for DesktopDevice {
    fn now_ms(&self) -> u64 {
        if let Some(now) = self.frozen { return now; }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }

    fn utc_offset_ms(&self) -> i64 {
        if self.frozen.is_some() { return 0; }
        let now = self.now_ms() as i64 / 1000;
        crate::platform::local_utc_offset_ms(now)
    }

    fn node_id(&self) -> String {
        if let Some(id) = self.cached_node_id.get() {
            return id.clone();
        }
        match ref_sync::node_id_from_key_file(&self.key_path) {
            Ok(id) => {
                let _ = self.cached_node_id.set(id.clone());
                id
            }
            Err(err) => {
                eprintln!("miref: could not load sync node key: {err:#}");
                String::new()
            }
        }
    }

    fn sign(&self, bytes: &[u8]) -> String {
        match ref_sync::sign_with_key_file(&self.key_path, bytes) {
            Ok(sig) => sig,
            Err(err) => {
                eprintln!("miref: could not sign with sync node key: {err:#}");
                String::new()
            }
        }
    }

    fn dh(&self, their_public: &[u8; 32]) -> Option<[u8; 32]> {
        // The key file is the raw 32 byte secret (`ref_sync` creates it on first start).
        let secret = <[u8; 32]>::try_from(std::fs::read(&self.key_path).ok()?.as_slice()).ok()?;
        ref_keep::keys::node_dh(&secret, their_public)
    }

    fn machine_name(&self) -> String {
        self.cached_machine.get_or_init(detect_machine_name).clone()
    }

    fn process_id(&self) -> u32 {
        std::process::id()
    }

    fn process_state(&self, pid: u32) -> ProcessState {
        process_state(pid)
    }

    fn default_library_dir(&self) -> String {
        self.default_root.to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(unix, windows))]
    #[test]
    fn probes_this_process_as_running_and_an_exited_child_as_gone() {
        let me = process_state(std::process::id());
        assert!(matches!(me, ProcessState::Running { started } if started != 0), "{me:?}");
        assert_eq!(me, process_state(std::process::id()), "the start stamp is stable");
        let cmd = if cfg!(windows) { ("cmd", ["/C", "exit"]) } else { ("sh", ["-c", "exit"]) };
        let mut child = std::process::Command::new(cmd.0).args(cmd.1).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        drop(child);
        assert_eq!(process_state(pid), ProcessState::Gone);
    }
}

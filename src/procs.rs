//! Process inspection snapshot for detecting running processes that use a cache directory.
//!
//! On Windows, snapshots active processes via `CreateToolhelp32Snapshot` +
//! `QueryFullProcessImageNameW`. This avoids shelling out to `lsof` (which does not exist
//! on Windows) and gives fast, zero-spawn safety checks before deleting any project cache.

use std::path::Path;

/// A running process captured in a snapshot.
#[derive(Debug, Clone)]
pub struct ProcEntry {
    pub pid: u32,
    pub name: String,
    pub exe_path: String,
}

/// Immutable snapshot of running processes taken once per plan/execute phase.
#[derive(Debug, Clone)]
pub struct ProcSnapshot {
    pub entries: Vec<ProcEntry>,
    pub self_pid: u32,
}

impl ProcSnapshot {
    /// Captures all currently running processes.
    /// If enumeration fails, callers must fail closed (treat caches as busy).
    pub fn capture() -> Result<Self, String> {
        let self_pid = std::process::id();
        let entries = capture_platform(self_pid)?;
        Ok(Self { entries, self_pid })
    }

    /// Returns a matching process if any running executable lives under `target`.
    pub fn find_user(&self, target: &Path) -> Option<&ProcEntry> {
        let needle = normalize_for_match(target);
        if needle.is_empty() {
            return None;
        }
        let needle_sep = format!("{needle}\\");

        self.entries.iter().find(|p| {
            if p.pid == self.self_pid || p.exe_path.is_empty() {
                return false;
            }
            let exe = normalize_for_match(Path::new(&p.exe_path));
            exe == needle || exe.starts_with(&needle_sep)
        })
    }
}

fn normalize_for_match(path: &Path) -> String {
    let s = crate::winfs::display_path(path);
    let normalized = s.replace('/', "\\");
    let trimmed = normalized.trim_end_matches('\\');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

#[cfg(windows)]
fn capture_platform(self_pid: u32) -> Result<Vec<ProcEntry>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(format!(
            "CreateToolhelp32Snapshot failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let mut entries = Vec::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let pid = entry.th32ProcessID;
        if pid != 0 && pid != self_pid {
            let name_len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..name_len]);

            let mut exe_path = String::new();
            let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if !proc_handle.is_null() {
                let mut buf = vec![0u16; 1024];
                let mut len = buf.len() as u32;
                let got = unsafe {
                    QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &mut len)
                };
                if got != 0 && len > 0 {
                    exe_path = String::from_utf16_lossy(&buf[..len as usize]);
                }
                unsafe { CloseHandle(proc_handle) };
            }

            entries.push(ProcEntry {
                pid,
                name,
                exe_path,
            });
        }
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }

    unsafe { CloseHandle(snapshot) };
    Ok(entries)
}

#[cfg(not(windows))]
fn capture_platform(_self_pid: u32) -> Result<Vec<ProcEntry>, String> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_user_matches_descendant_executable() {
        let snap = ProcSnapshot {
            self_pid: 1,
            entries: vec![ProcEntry {
                pid: 42,
                name: "python.exe".into(),
                exe_path: r"C:\Users\ericj\source\app\.venv\Scripts\python.exe".into(),
            }],
        };
        assert!(
            snap.find_user(Path::new(r"C:\Users\ericj\source\app\.venv"))
                .is_some()
        );
        assert!(
            snap.find_user(Path::new(r"C:\Users\ericj\source\app\.venv2"))
                .is_none()
        );
        assert!(
            snap.find_user(Path::new(r"C:\Users\ericj\source\other\.venv"))
                .is_none()
        );
    }
}

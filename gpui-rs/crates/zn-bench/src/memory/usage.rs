//! Reads the memory of a program and of all processes it started.

use std::collections::HashSet;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// What [`Usage::total`] is on this system.
pub const TOTAL_NAME: &str = if cfg!(windows) {
    "private bytes"
} else if cfg!(target_os = "macos") {
    "physical footprint"
} else {
    "Pss"
};

/// Megabytes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub total: f64,
    /// Linux: the part that is not a file, `Anonymous`.
    pub anonymous: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Process {
    id: u32,
    parent: u32,
    /// Unix: the process group. A child whose parent ended still has it.
    group: Option<u32>,
}

/// The processes that run now, so that [`of_program`] never counts an older one that had a parent with the same number.
pub fn running() -> Result<HashSet<u32>> {
    Ok(system::processes()?.into_iter().map(|p| p.id).collect())
}

/// The memory of the program `root` and of everything it started. `older` ran before it.
pub fn of_program(root: u32, older: &HashSet<u32>) -> Result<Usage> {
    let mut usages = Vec::new();
    for id in family(&system::processes()?, root, older) {
        match system::usage(id)? {
            Some(usage) => usages.push(usage),
            None if id == root => bail!("cannot read the memory of process {root}"),
            // It ended in between.
            None => {}
        }
    }
    Ok(sum(&usages))
}

/// The memory of one process alone, or `None` if it ended.
#[cfg(not(windows))]
pub fn of_process(id: u32) -> Result<Option<Usage>> {
    system::usage(id)
}

fn family(all: &[Process], root: u32, older: &HashSet<u32>) -> Vec<u32> {
    let mut found = vec![root];
    loop {
        let before = found.len();
        for p in all {
            let belongs = p.group == Some(root) || found.contains(&p.parent);
            if belongs && !found.contains(&p.id) && !older.contains(&p.id) {
                found.push(p.id);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

fn sum(usages: &[Usage]) -> Usage {
    Usage {
        total: usages.iter().map(|u| u.total).sum(),
        anonymous: usages.iter().map(|u| u.anonymous).sum(),
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;

    pub fn processes() -> Result<Vec<Process>> {
        let mut all = Vec::new();
        for entry in std::fs::read_dir("/proc")?.flatten() {
            if let Some(id) = entry.file_name().to_str().and_then(|name| name.parse().ok())
                && let Ok(stat) = std::fs::read_to_string(entry.path().join("stat"))
            {
                all.extend(process(id, &stat));
            }
        }
        Ok(all)
    }

    /// `/proc/<pid>/stat`: number, name in brackets, state, parent, group. The name can contain brackets and spaces.
    fn process(id: u32, stat: &str) -> Option<Process> {
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
        Some(Process { id, parent: fields.next()?.parse().ok()?, group: fields.next()?.parse().ok() })
    }

    pub fn usage(id: u32) -> Result<Option<Usage>> {
        Ok(std::fs::read_to_string(format!("/proc/{id}/smaps_rollup")).ok().and_then(|text| rollup(&text)))
    }

    fn rollup(text: &str) -> Option<Usage> {
        let field = |name: &str| {
            let line = text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
            Some(line.split_whitespace().next()?.parse::<f64>().ok()? / 1024.0)
        };
        Some(Usage { total: field("Pss")?, anonymous: Some(field("Anonymous")?) })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_files_of_the_kernel_are_read() {
            let text = "55d0-7ffe ---p 00000000 00:00 0 [rollup]\nRss:  300000 kB\nPss:  204800 kB\n\
                        Pss_Dirty:  99 kB\nPss_Anon:  98 kB\nAnonymous:  102400 kB\nSwap:  0 kB\n";
            assert_eq!(rollup(text), Some(Usage { total: 200.0, anonymous: Some(100.0) }));
            assert_eq!(rollup("Rss: 3 kB\n"), None);
            assert_eq!(
                process(7, "7 (a (b) c) S 3 5 5 0 -1"),
                Some(Process { id: 7, parent: 3, group: Some(5) })
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;

    pub fn processes() -> Result<Vec<Process>> {
        let out = std::process::Command::new("ps").args(["-axo", "pid=,ppid=,pgid="]).output()?;
        if !out.status.success() {
            bail!("ps failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(text
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace().map(|field| field.parse().ok());
                Some(Process { id: fields.next()??, parent: fields.next()??, group: fields.next()? })
            })
            .collect())
    }

    /// The physical footprint, as `footprint` and the Activity Monitor show it.
    pub fn usage(id: u32) -> Result<Option<Usage>> {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
        // SAFETY: `RUSAGE_INFO_V4` makes the call write at most one `rusage_info_v4`, which `info` has room for.
        let done = unsafe { libc::proc_pid_rusage(id as i32, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) };
        if done != 0 {
            return Ok(None);
        }
        // SAFETY: the call succeeded, and all fields are integers, for which zero is valid as well.
        let info = unsafe { info.assume_init() };
        Ok(Some(Usage { total: info.ri_phys_footprint as f64 / 1048576.0, anonymous: None }))
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    pub fn processes() -> Result<Vec<Process>> {
        let mut all = Vec::new();
        // SAFETY: a plain call without pointers.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            bail!("cannot list the processes: {}", std::io::Error::last_os_error());
        }
        let mut entry =
            PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        // SAFETY: `snapshot` is open, and `entry` is valid and says its size.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) };
        while more != 0 {
            all.push(Process { id: entry.th32ProcessID, parent: entry.th32ParentProcessID, group: None });
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot, &mut entry) };
        }
        // SAFETY: `snapshot` is open and not used again.
        unsafe { CloseHandle(snapshot) };
        Ok(all)
    }

    /// The private bytes, as `Get-Process` shows them as `PrivateMemorySize64`.
    pub fn usage(id: u32) -> Result<Option<Usage>> {
        // SAFETY: a plain call without pointers.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
        if process.is_null() {
            return Ok(None);
        }
        let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: size, ..Default::default() };
        // SAFETY: `process` is open, and `counters` has the `size` given. The call accepts the larger struct.
        let done = unsafe {
            GetProcessMemoryInfo(process, (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(), size)
        };
        // SAFETY: `process` is open and not used again.
        unsafe { CloseHandle(process) };
        Ok((done != 0).then_some(Usage { total: counters.PrivateUsage as f64 / 1048576.0, anonymous: None }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_processes_of_the_program_count_and_no_others() {
        let p = |id, parent, group| Process { id, parent, group };
        // 40 was started by 30, a child of the program. 50 lost its parent, but kept the group.
        let all = [p(1, 0, Some(1)), p(40, 30, Some(40)), p(30, 10, Some(10)), p(10, 9, Some(10)), p(50, 1, Some(10))];
        let mut found = family(&all, 10, &HashSet::new());
        found.sort_unstable();
        assert_eq!(found, [10, 30, 40, 50]);

        // On Windows a process keeps the number of a parent that ended, and the program can get that number.
        let all = [p(10, 9, None), p(20, 10, None), p(30, 10, None)];
        assert_eq!(family(&all, 10, &HashSet::from([20])), [10, 30]);
    }

    #[test]
    fn usages_are_added_up() {
        let linux = |total, anonymous| Usage { total, anonymous: Some(anonymous) };
        assert_eq!(sum(&[linux(100.0, 40.0), linux(20.5, 10.0)]), linux(120.5, 50.0));
        let other = |total| Usage { total, anonymous: None };
        assert_eq!(sum(&[other(3.0), other(4.0)]), other(7.0));
    }

    #[test]
    fn this_program_has_memory() {
        let usage = of_program(std::process::id(), &HashSet::new()).unwrap();
        assert!(usage.total > 0.0);
        assert_eq!(usage.anonymous.is_some(), cfg!(target_os = "linux"));
    }
}

//! The Windows calls a Windows guest needs. The only module of the agent
//! with unsafe code.

use std::os::windows::io::AsRawHandle;
use std::process::Child;
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, STILL_ACTIVE};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, GetSystemTimes, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

/// A job object holding a program and everything it starts afterwards, so
/// they can be ended together, like a process group on Linux.
pub struct Job(HANDLE);

// SAFETY: a job handle is a kernel handle; any thread may use or close it.
unsafe impl Send for Job {}

impl Job {
    /// Puts `child` in a new job. `None` if Windows refuses; the program
    /// then runs alone and only it is ended.
    pub fn around(child: &Child) -> Option<Job> {
        // SAFETY: both pointers may be null: no name, default security.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return None;
        }
        let job = Job(job);
        // SAFETY: `job.0` is the job just made; the process handle belongs
        // to `child`, which outlives this call.
        let assigned = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
        (assigned != 0).then_some(job)
    }

    /// Ends every process in the job.
    pub fn end(&self) {
        // SAFETY: `self.0` is a job handle this value owns.
        unsafe {
            TerminateJobObject(self.0, 1);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned and closed once. Closing does not end
        // the processes in it.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.encode_wide().chain(std::iter::once(0)).collect()
}

fn ticks(time: &FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

const NO_TIME: FILETIME = FILETIME {
    dwLowDateTime: 0,
    dwHighDateTime: 0,
};

/// All CPUs' idle, kernel and user time so far.
pub fn system_times() -> Option<crate::stats::SystemTimes> {
    let (mut idle, mut kernel, mut user) = (NO_TIME, NO_TIME, NO_TIME);
    // SAFETY: three valid out-pointers to FILETIME values on this stack.
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    (ok != 0).then(|| crate::stats::SystemTimes {
        idle: ticks(&idle),
        kernel: ticks(&kernel),
        user: ticks(&user),
    })
}

/// (used, total) memory in KiB.
pub fn memory_kb() -> (u64, u64) {
    // SAFETY: MEMORYSTATUSEX is plain data; all zero is a valid value.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status` is valid and its length field is set, as required.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return (0, 0);
    }
    let total = status.ullTotalPhys / 1024;
    (total.saturating_sub(status.ullAvailPhys / 1024), total)
}

/// Free space for this user on the drive holding `path`, in KiB.
pub fn disk_free_kb(path: &std::path::Path) -> u64 {
    let path = wide(path.as_os_str());
    let mut free: u64 = 0;
    // SAFETY: `path` ends in a 0; the two totals may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 { 0 } else { free / 1024 }
}

/// An open process handle, closed on drop.
struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: an owned handle, closed once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Process `pid`'s kernel plus user time in 100 ns units and its working
/// set in KiB. `None` once it has ended or cannot be opened.
pub fn process_use(pid: u32) -> Option<(u64, u64)> {
    // SAFETY: plain call; a null result is handled.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let process = Process(handle);
    let mut code: u32 = 0;
    // SAFETY: a valid handle and a valid out-pointer.
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 || code != STILL_ACTIVE as u32 {
        return None;
    }
    let (mut created, mut exited, mut kernel, mut user) = (NO_TIME, NO_TIME, NO_TIME, NO_TIME);
    // SAFETY: a valid handle and four valid out-pointers.
    let ok =
        unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    // SAFETY: plain data; all zero is a valid value.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: a valid handle, a valid out-pointer and its true size.
    if unsafe { K32GetProcessMemoryInfo(process.0, &mut counters, size) } == 0 {
        return None;
    }
    Some((
        ticks(&kernel) + ticks(&user),
        counters.WorkingSetSize as u64 / 1024,
    ))
}

/// The CPU's marketing name, such as "AMD Ryzen 9 7950X 16-Core Processor".
pub fn cpu_name() -> String {
    let key = wide(std::ffi::OsStr::new(
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
    ));
    let value = wide(std::ffi::OsStr::new("ProcessorNameString"));
    let mut buffer = [0u16; 256];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: both names end in a 0; `buffer` holds `bytes` bytes, and the
    // call writes at most that many.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default();
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_are_plausible_on_this_pc() {
        let a = system_times().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let b = system_times().unwrap();
        let cpu = crate::stats::windows_cpu_percent(a, b);
        assert!((0.0..=100.0).contains(&cpu), "{cpu}");
        let (used, total) = memory_kb();
        assert!(
            total > 1024 * 1024 && used > 0 && used <= total,
            "{used} {total}"
        );
        assert!(disk_free_kb(&std::env::temp_dir()) > 0);
        assert!(!cpu_name().trim().is_empty());
    }

    #[test]
    fn this_process_can_be_read_and_a_missing_one_cannot() {
        let (cpu, rss) = process_use(std::process::id()).unwrap();
        assert!(rss > 100, "{rss}");
        let _ = cpu;
        assert_eq!(process_use(0xFFFF_FFF0), None);
    }

    #[test]
    fn an_ended_process_reads_as_none() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        // The handle `child` still holds keeps the pid valid, but the
        // process has an exit code now.
        assert_eq!(process_use(pid), None);
    }
}

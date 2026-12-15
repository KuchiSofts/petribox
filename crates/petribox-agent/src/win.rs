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

/// The agent's virtio serial port. vioserial lets a port be opened only
/// once, so reading and writing share one handle. It is opened for
/// overlapped I/O: with synchronous I/O Windows runs one call at a time on
/// a handle, and a read that waits for the host would hold up every write.
/// Clones share the handle; each call waits for its own result.
#[derive(Clone, Debug)]
pub struct Port(std::sync::Arc<std::os::windows::io::OwnedHandle>);

impl Port {
    pub fn open(path: &str) -> std::io::Result<Port> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
        };
        let name = wide(std::ffi::OsStr::new(path));
        // SAFETY: `name` is NUL-terminated; no security, no template.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let error = std::io::Error::last_os_error();
            return Err(std::io::Error::new(
                error.kind(),
                format!("cannot open {path}: {error}"),
            ));
        }
        // SAFETY: the handle was just opened and nothing else owns it.
        let owned = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle as _) };
        Ok(Port(std::sync::Arc::new(owned)))
    }

    pub fn try_clone(&self) -> Port {
        self.clone()
    }

    /// Ends every call still waiting on the port, from any clone, with an
    /// error. A reader then lets go of its clone, so the handle closes.
    pub fn cancel_io(&self) {
        use windows_sys::Win32::System::IO::CancelIoEx;
        // SAFETY: the handle is open while `self` lives; a null OVERLAPPED
        // cancels all of the calls on it.
        unsafe { CancelIoEx(self.0.as_raw_handle() as HANDLE, std::ptr::null()) };
    }

    /// Starts one overlapped call with `start` and waits for its result.
    fn wait_for(
        &self,
        start: impl FnOnce(HANDLE, *mut windows_sys::Win32::System::IO::OVERLAPPED) -> i32,
    ) -> std::io::Result<usize> {
        use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, GetLastError};
        use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
        use windows_sys::Win32::System::Threading::CreateEventW;
        let handle = self.0.as_raw_handle() as HANDLE;
        // SAFETY: no security, manual reset, not signalled, no name.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: OVERLAPPED is plain data; all zero is a valid value.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event;
        let mut done: u32 = 0;
        let started = start(handle, &mut overlapped);
        // SAFETY: read right after the call it reports on.
        let error = unsafe { GetLastError() };
        let result = if started == 0 && error != ERROR_IO_PENDING {
            Err(std::io::Error::from_raw_os_error(error as i32))
        // SAFETY: `overlapped` stays in place until the call has finished,
        // which this waits for (the last argument).
        } else if unsafe { GetOverlappedResult(handle, &overlapped, &mut done, 1) } == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(done as usize)
        };
        // SAFETY: the event belongs to this call, which is over.
        unsafe { CloseHandle(event) };
        result
    }
}

impl std::io::Read for Port {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE;
        use windows_sys::Win32::Storage::FileSystem::ReadFile;
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: `buf` is valid for `len` bytes until the call has
        // finished, which `wait_for` waits for.
        match self
            .wait_for(|h, o| unsafe { ReadFile(h, buf.as_mut_ptr(), len, std::ptr::null_mut(), o) })
        {
            // The other end went away: the end of the stream.
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => Ok(0),
            other => other,
        }
    }
}

impl std::io::Write for Port {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        use windows_sys::Win32::Storage::FileSystem::WriteFile;
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: as for `read`.
        self.wait_for(|h, o| unsafe { WriteFile(h, buf.as_ptr(), len, std::ptr::null_mut(), o) })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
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

    /// A pipe server that stands in for the host's end of the port.
    fn pipe_server(name: &str) -> std::fs::File {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
        let name = wide(std::ffi::OsStr::new(name));
        // SAFETY: `name` is a NUL-terminated wide string; no security.
        let pipe = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(pipe, windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE);
        // SAFETY: the pipe was just made and nothing else owns it.
        unsafe { std::fs::File::from_raw_handle(pipe as _) }
    }

    /// A round of the agent that ends must not leave a read waiting on
    /// the port: it holds the port open, and vioserial lets it be opened
    /// only once, so the next round could not open it.
    #[test]
    fn a_waiting_read_can_be_cancelled() {
        use std::io::Read;
        let name = format!(r"\\.\pipe\petribox-cancel-test-{}", std::process::id());
        let _host = pipe_server(&name);
        let port = Port::open(&name).unwrap();
        let mut reader = port.try_clone();
        let (ended, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut got = [0u8; 1];
            let _ = ended.send(reader.read(&mut got).is_err());
        });
        std::thread::sleep(std::time::Duration::from_millis(200));

        port.cancel_io();

        let failed = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the read still waits");
        assert!(failed, "a cancelled read is an error, not data");
    }

    #[test]
    fn a_waiting_read_does_not_hold_up_a_write() {
        use std::io::{Read, Write};
        // vioserial lets a port be opened once, so reading and writing
        // share one handle. A read that waits for the host must not stop
        // the agent from writing.
        let name = format!(r"\\.\pipe\petribox-port-test-{}", std::process::id());
        let mut host = pipe_server(&name);
        let port = Port::open(&name).unwrap();
        let mut reader = port.try_clone();
        let waiting = std::thread::spawn(move || {
            let mut got = [0u8; 5];
            reader.read_exact(&mut got).unwrap();
            got
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (done, writes) = std::sync::mpsc::channel();
        let mut writer = port.try_clone();
        std::thread::spawn(move || {
            writer.write_all(b"hello").unwrap();
            done.send(()).unwrap();
        });
        writes
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the write waited for the read");
        let mut got = [0u8; 5];
        host.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hello");
        host.write_all(b"world").unwrap();
        assert_eq!(&waiting.join().unwrap(), b"world");
    }

    #[test]
    fn a_closed_host_ends_reads_and_fails_writes() {
        use std::io::{Read, Write};
        let name = format!(r"\\.\pipe\petribox-port-closed-{}", std::process::id());
        let host = pipe_server(&name);
        let mut port = Port::open(&name).unwrap();
        assert_eq!(port.read(&mut []).unwrap(), 0);
        assert_eq!(port.write(&[]).unwrap(), 0);
        drop(host);
        assert_eq!(port.read(&mut [0u8; 4]).unwrap(), 0, "end of the stream");
        assert!(
            port.write(b"lost").is_err(),
            "a write with no reader is an error, never 0 bytes written"
        );
    }

    #[test]
    fn a_port_that_cannot_open_names_itself() {
        let error = Port::open(r"\\.\pipe\petribox-no-such-port").unwrap_err();
        assert!(
            error.to_string().contains("petribox-no-such-port"),
            "{error}"
        );
    }
}

//! The Windows calls a Windows guest needs. The only module of the agent
//! with unsafe code.

use std::os::windows::io::AsRawHandle;
use std::process::Child;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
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

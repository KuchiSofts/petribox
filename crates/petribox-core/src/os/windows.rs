//! Windows implementations of the host layer.

use crate::{Error, Result};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Globalization::{GetACP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, DETACHED_PROCESS, GetCurrentProcess, OpenProcess,
    OpenProcessToken, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

pub use uds_windows::{UnixListener, UnixStream};

/// A Windows job object that ends every process in it when it is dropped,
/// and also when this process dies without dropping it.
pub struct KillOnDropJob {
    handle: HANDLE,
}

// SAFETY: a job object handle may be used and closed from any thread.
unsafe impl Send for KillOnDropJob {}

impl KillOnDropJob {
    pub fn new() -> Result<Self> {
        // SAFETY: null attributes and a null name are valid and make an unnamed job.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(last_os_error("creating a job object"));
        }
        let job = KillOnDropJob { handle };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is the struct this information class expects, with its true size.
        let ok = unsafe {
            SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(last_os_error("configuring a job object"));
        }
        Ok(job)
    }

    pub fn assign(&self, child: &Child) -> Result<()> {
        // SAFETY: both handles are open; `child` is borrowed for the whole call.
        let ok = unsafe { AssignProcessToJobObject(self.handle, child.as_raw_handle()) };
        if ok == 0 {
            return Err(last_os_error("adding a process to a job object"));
        }
        Ok(())
    }
}

impl Drop for KillOnDropJob {
    fn drop(&mut self) {
        // SAFETY: the handle is open and owned by this value alone.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Puts this process in a kill-on-close job that is never closed by hand.
/// Every process it starts afterwards is in the job from its first
/// instruction, and Windows ends them all when this process ends, however
/// it ends.
pub fn end_children_with_this_process() -> Result<()> {
    let job = KillOnDropJob::new()?;
    // SAFETY: the job handle is open; the pseudo handle of this process is
    // always valid.
    let ok = unsafe { AssignProcessToJobObject(job.handle, GetCurrentProcess()) };
    if ok == 0 {
        return Err(last_os_error("adding this process to a job object"));
    }
    // The handle must stay open for as long as this process lives: closing
    // it would end this process too.
    std::mem::forget(job);
    Ok(())
}

fn last_os_error(context: &str) -> Error {
    Error::io(context, io::Error::last_os_error())
}

/// Starts `cmd` with no console and in its own process group, so it lives on
/// after this process and its console are gone. Stdio the caller set is kept.
/// Stdio left at the default is inherited: give a background process null or
/// piped stdio, or it keeps the caller's pipes open for as long as it runs.
pub fn spawn_detached(cmd: &mut Command) -> Result<Child> {
    keep_std_handles_private();
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    cmd.spawn()
        .map_err(|e| Error::io("starting a background process", e))
}

/// Stops this process's own standard handles from being copied into the
/// children it starts from now on. Windows copies every inheritable handle
/// into a child, even when the child's stdio points somewhere else, so a
/// background child would hold the caller's output pipe open and the caller
/// would wait for it. Children that share our stdio still work, because the
/// standard library hands each of them a fresh copy.
fn keep_std_handles_private() {
    let handles = [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        // SAFETY: only a flag on our own handle changes. A missing or closed
        // handle makes the call fail, which changes nothing.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

/// Puts the child in its own process group, so Ctrl+C in this console does
/// not reach it, and gives it no console window of its own.
pub fn own_process_group(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

/// The Windows system folder, asked from Windows itself so that neither PATH
/// nor an emptied environment changes which tools run.
fn system_dir() -> PathBuf {
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer is writable for the length passed.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return PathBuf::from(r"C:\Windows\System32");
    }
    PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len]))
}

/// A command that opens no console window and reads no input. Every helper
/// program goes through this: a process that has no console of its own would
/// otherwise get a new window for each one it starts.
pub fn quiet_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn system_tool(relative: &str) -> Command {
    quiet_command(&system_dir().join(relative))
}

fn powershell(script: &str) -> Command {
    let mut cmd = system_tool(r"WindowsPowerShell\v1.0\powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    cmd
}

/// `S-1-` followed by digits and dashes only, so it is safe to pass on.
fn valid_sid(sid: &str) -> bool {
    let digits_and_dashes = sid.bytes().skip(1).all(|b| b.is_ascii_digit() || b == b'-');
    sid.starts_with("S-1-") && digits_and_dashes
}

/// The host's own IPv4 networks, so the guest network can refuse them:
/// every interface address with its on-link prefix length, and every
/// gateway as a /32.
pub fn host_ipv4_networks() -> Vec<(std::net::Ipv4Addr, u8)> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN};
    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    /// The IPv4 address in a socket address, if it is one.
    ///
    /// SAFETY: `sockaddr` is null or points at a socket address that lives
    /// as long as the call.
    unsafe fn v4(sockaddr: *const SOCKADDR) -> Option<std::net::Ipv4Addr> {
        // SAFETY: see above; an AF_INET address is a SOCKADDR_IN.
        unsafe {
            if sockaddr.is_null() || (*sockaddr).sa_family != AF_INET {
                return None;
            }
            let v4 = &*sockaddr.cast::<SOCKADDR_IN>();
            Some(std::net::Ipv4Addr::from(
                v4.sin_addr.S_un.S_addr.to_ne_bytes(),
            ))
        }
    }
    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_INCLUDE_GATEWAYS;
    let mut size: u32 = 16 * 1024;
    for _ in 0..4 {
        // u64 items keep the buffer aligned for the structures written into it.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let first = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: the buffer is `size` bytes long and suitably aligned; the
        // call writes at most `size` bytes and updates `size` when it needs more.
        let status = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                flags,
                std::ptr::null(),
                first,
                &mut size,
            )
        };
        if status == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if status != 0 {
            return Vec::new();
        }
        let mut found = Vec::new();
        let mut adapter = first.cast_const();
        // SAFETY: on success the buffer holds a linked list of adapters whose
        // pointers all point inside `buf`, which lives until the walk ends.
        unsafe {
            while !adapter.is_null() {
                let mut unicast = (*adapter).FirstUnicastAddress.cast_const();
                while !unicast.is_null() {
                    if let Some(ip) = v4((*unicast).Address.lpSockaddr) {
                        found.push((ip, (*unicast).OnLinkPrefixLength));
                    }
                    unicast = (*unicast).Next;
                }
                let mut gateway = (*adapter).FirstGatewayAddress.cast_const();
                while !gateway.is_null() {
                    if let Some(ip) = v4((*gateway).Address.lpSockaddr) {
                        found.push((ip, 32));
                    }
                    gateway = (*gateway).Next;
                }
                adapter = (*adapter).Next;
            }
        }
        return found;
    }
    Vec::new()
}

/// Watches another process, to notice when it has ended.
pub struct ProcessWatch(Handle);

impl ProcessWatch {
    pub fn open(pid: u32) -> Result<ProcessWatch> {
        if pid == 0 {
            return Err(Error::Engine("no process to watch".into()));
        }
        // SAFETY: OpenProcess takes plain values; a null handle means failure.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return Err(Error::io(
                "watching the owner process",
                io::Error::last_os_error(),
            ));
        }
        Ok(ProcessWatch(Handle(handle)))
    }

    pub fn exited(&self) -> bool {
        // SAFETY: the handle is open for as long as self lives.
        unsafe { WaitForSingleObject(self.0.0, 0) == WAIT_OBJECT_0 }
    }
}

#[cfg(test)]
fn parse_sid(whoami_csv: &str) -> Option<String> {
    let sid = whoami_csv.trim().rsplit(',').next()?.trim_matches('"');
    valid_sid(sid).then(|| sid.to_string())
}

/// Closes a handle when it goes out of scope.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful Windows call and is
        // closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

/// The security id of the account this process runs as, such as
/// `S-1-5-21-...`, read from the process's own token.
fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no
    // closing; `token` is written only on success.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(token);
    let mut needed = 0u32;
    // SAFETY: a null buffer of length 0 only asks for the size needed.
    unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 words keep the TOKEN_USER at the start aligned for its pointer.
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    let size = u32::try_from(buffer.len() * 8).map_err(io::Error::other)?;
    // SAFETY: the buffer holds at least `needed` bytes and lives past the call.
    let got = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut needed,
        )
    };
    if got == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the buffer starts with a TOKEN_USER whose
    // SID pointer points into the same buffer.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: `sid` is valid while `buffer` lives; `text` is written on success.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success `text` is a NUL-terminated string that this code
    // must free with LocalFree, which happens right after it is copied.
    let wide = unsafe {
        let length = (0..).take_while(|&i| *text.add(i) != 0).count();
        let copy = std::slice::from_raw_parts(text, length).to_vec();
        LocalFree(text.cast());
        copy
    };
    Ok(String::from_utf16_lossy(&wide))
}

/// The code page programs that are not Unicode-aware use for file names.
pub fn ansi_code_page() -> u32 {
    // SAFETY: no arguments, no state.
    unsafe { GetACP() }
}

/// Whether every letter of `path` exists in that code page. QEMU opens its
/// files through it, so a path with other letters fails in QEMU.
pub fn fits_code_page(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let text: Vec<u16> = path.as_os_str().encode_wide().collect();
    if text.is_empty() {
        return true;
    }
    let Ok(length) = i32::try_from(text.len()) else {
        return false;
    };
    let mut lossy = 0;
    // SAFETY: `text` holds `length` units; a null output buffer of size 0
    // only asks for the size and whether a letter had no match.
    let written = unsafe {
        WideCharToMultiByte(
            ansi_code_page(),
            WC_NO_BEST_FIT_CHARS,
            text.as_ptr(),
            length,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            &mut lossy,
        )
    };
    written > 0 && lossy == 0
}

/// Makes the folder `dir`, with the current user as the only account that
/// has access to it and to everything created in it later. The folder never
/// exists with other permissions, not even for a moment. Fails with
/// `AlreadyExists` when `dir` is there.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let sid = current_user_sid()?;
    if !valid_sid(&sid) {
        return Err(io::Error::other("could not read the current user id"));
    }
    // Protected (P), so nothing is inherited from the folder above; one
    // entry with full access for this user, passed on to files (OI) and
    // folders (CI) inside.
    let sddl = wide(&format!("D:P(A;OICI;FA;;;{sid})"));
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated and lives past the call; on success
    // `descriptor` is allocated by Windows and freed below with LocalFree.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let path = wide_path(dir);
    // SAFETY: both pointers are valid for the call; the descriptor is freed
    // once, after it.
    let created = unsafe { CreateDirectoryW(path.as_ptr(), &attributes) };
    let result = if created == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    };
    // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
    unsafe { LocalFree(descriptor) };
    result
}

/// `text` as a NUL-terminated UTF-16 string.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// `path` as a NUL-terminated UTF-16 string, made absolute and given the
/// `\\?\` prefix when it is too long for the plain form.
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut text: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    const MAX_PLAIN: usize = 247;
    if text.len() > MAX_PLAIN && !absolute.as_os_str().to_string_lossy().starts_with(r"\\") {
        text = r"\\?\".encode_utf16().chain(text).collect();
    }
    text.push(0);
    text
}

/// The access entries of `path` as icacls prints them, such as
/// `NT AUTHORITY\SYSTEM:(I)(F)`. For tests that check permissions.
pub fn access_entries(path: &Path) -> Vec<String> {
    let out = system_tool("icacls.exe").arg(path).output().unwrap();
    let listing = String::from_utf8_lossy(&out.stdout).to_string();
    let path_text = path.display().to_string();
    listing
        .lines()
        .map(|line| line.strip_prefix(&path_text).unwrap_or(line).trim())
        .filter(|line| line.contains(":("))
        .map(str::to_string)
        .collect()
}

/// Quotes one argument the way Windows programs split their command line.
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut quoted = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            other => {
                quoted.push_str(&"\\".repeat(backslashes));
                quoted.push(other);
                backslashes = 0;
            }
        }
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

const ELEVATE_CONTEXT: &str = "running a program as administrator";
/// The program and its arguments reach the script through the environment,
/// so nothing from the caller is ever parsed as PowerShell.
const ELEVATE_SCRIPT: &str = "try { \
    $a = @{ FilePath = $env:PETRIBOX_ELEVATE_EXE; Verb = 'RunAs'; Wait = $true; PassThru = $true; ErrorAction = 'Stop' }; \
    if ($env:PETRIBOX_ELEVATE_ARGS) { $a.ArgumentList = $env:PETRIBOX_ELEVATE_ARGS }; \
    $p = Start-Process @a; \
    Write-Output ('exit=' + $p.ExitCode) \
    } catch { Write-Output 'failed' }";

fn parse_elevated_output(stdout: &str) -> Result<i32> {
    stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix("exit="))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| {
            let reason = "the administrator prompt was declined or the program could not start";
            Error::io(
                ELEVATE_CONTEXT,
                io::Error::new(io::ErrorKind::PermissionDenied, reason),
            )
        })
}

/// Runs `exe` as administrator with an already joined argument string. Shows
/// the Windows permission prompt, waits for the program and returns its exit code.
fn run_elevated_line(exe: &Path, arguments: &str) -> Result<i32> {
    let output = powershell(ELEVATE_SCRIPT)
        .env("PETRIBOX_ELEVATE_EXE", exe)
        .env("PETRIBOX_ELEVATE_ARGS", arguments)
        .output()
        .map_err(|e| Error::io(ELEVATE_CONTEXT, e))?;
    parse_elevated_output(&String::from_utf8_lossy(&output.stdout))
}

/// Runs `exe` as administrator. Shows the Windows permission prompt, waits
/// for the program and returns its exit code.
pub fn run_elevated(exe: &Path, args: &[String]) -> Result<i32> {
    run_elevated_line(exe, &join_args(args))
}

/// Runs an installer that would ask for administrator rights as the current
/// user instead, with no permission prompt. `arguments` reaches the program
/// exactly as written, with no quoting added. Returns the exit code.
pub fn run_as_invoker(exe: &Path, arguments: &str) -> Result<i32> {
    let status = quiet_command(exe)
        .raw_arg(arguments)
        .env("__COMPAT_LAYER", "RunAsInvoker")
        .status()
        .map_err(|e| Error::io("running an installer", e))?;
    Ok(status.code().unwrap_or(-1))
}

/// Opens an https page in the user's browser, with Windows' own "open".
pub fn open_web_page(url: &str) -> Result<()> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if !super::is_web_page(url) {
        return Err(Error::config("link", "not an https web page"));
    }
    let (verb, page) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and live through the call;
    // the other pointers may be null.
    let done = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            page.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Anything above 32 means the browser was asked.
    if done as isize > 32 {
        Ok(())
    } else {
        Err(Error::io(
            "opening the page in the browser",
            io::Error::other(format!("Windows answered {}", done as isize)),
        ))
    }
}

fn is_feature_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Turns on an optional Windows feature. Shows the Windows permission prompt.
/// The feature works after the next restart.
pub fn enable_windows_feature(name: &str) -> Result<()> {
    /// The exit code that means "done, restart needed".
    const RESTART_NEEDED: i32 = 3010;
    if !is_feature_name(name) {
        return Err(Error::config("feature", "not a Windows feature name"));
    }
    let args = [
        "/online",
        "/enable-feature",
        &format!("/featurename:{name}"),
        "/all",
        "/norestart",
    ]
    .map(String::from);
    match run_elevated(&system_dir().join("dism.exe"), &args)? {
        0 | RESTART_NEEDED => Ok(()),
        code => {
            let reason = io::Error::other(format!("dism ended with code {code}"));
            Err(Error::io("turning on a Windows feature", reason))
        }
    }
}

/// Whether an optional Windows feature is on. `None` when Windows has no
/// feature of that name or the question could not be asked.
pub fn windows_feature_enabled(name: &str) -> Option<bool> {
    const ENABLED: &str = "1";
    if !is_feature_name(name) {
        return None;
    }
    let script = "(Get-CimInstance -ClassName Win32_OptionalFeature \
        -Filter ('Name=''' + $env:PETRIBOX_FEATURE + '''')).InstallState";
    let output = powershell(script)
        .env("PETRIBOX_FEATURE", name)
        .output()
        .ok()?;
    let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let known = !state.is_empty() && state.bytes().all(|b| b.is_ascii_digit());
    known.then(|| state == ENABLED)
}

#[cfg(test)]
mod tests {

    #[test]
    fn host_networks_carry_their_on_link_prefix_and_the_gateway() {
        let nets = host_ipv4_networks();
        assert!(
            nets.contains(&(std::net::Ipv4Addr::LOCALHOST, 8)),
            "loopback with its /8: {nets:?}"
        );
        let real: Vec<_> = nets.iter().filter(|(ip, _)| !ip.is_loopback()).collect();
        assert!(
            real.iter().any(|(_, prefix)| *prefix < 32),
            "a real interface with its subnet: {nets:?}"
        );
        assert!(
            real.iter().any(|(_, prefix)| *prefix == 32),
            "the default gateway as a /32: {nets:?}"
        );
    }

    #[test]
    fn a_watch_sees_a_process_end() {
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let watch = ProcessWatch::open(child.id()).unwrap();
        assert!(!watch.exited());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(watch.exited());
        assert!(ProcessWatch::open(0).is_err(), "pid 0 is never an owner");
    }

    use super::*;
    use std::process::{Command, Stdio};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    #[test]
    fn job_kills_child_when_dropped() {
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let job = KillOnDropJob::new().unwrap();
        job.assign(&child).unwrap();
        drop(job);
        let started = Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "child outlived its job"
            );
            sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn detached_child_reports_its_exit_code() {
        let mut child = spawn_detached(Command::new("cmd").args(["/c", "exit 7"])).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(7));
    }

    #[test]
    fn a_private_folder_has_one_entry_and_passes_it_on() {
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private");
        create_private_dir(&private).unwrap();
        let own = access_entries(&private);
        assert_eq!(own.len(), 1, "{own:?}");
        assert!(own[0].ends_with(":(OI)(CI)(F)"), "{own:?}");
        assert!(!own[0].contains("(I)"), "nothing from the folder above");

        // Windows 11 marks the copied entry as inherited, (I); Windows
        // Server writes it as an entry of its own. Either way the folder
        // inside must have that one entry and no other.
        std::fs::create_dir(private.join("inside")).unwrap();
        let inside = access_entries(&private.join("inside"));
        let account = own[0].split(":(").next().unwrap();
        assert_eq!(inside.len(), 1, "{inside:?}");
        assert!(inside[0].starts_with(&format!("{account}:(")), "{inside:?}");
        assert!(inside[0].ends_with("(OI)(CI)(F)"), "{inside:?}");

        let again = create_private_dir(&private).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn feature_query_rejects_odd_names() {
        assert_eq!(windows_feature_enabled("x'; Remove-Item y"), None);
    }

    #[test]
    fn feature_query_has_no_answer_for_an_unknown_feature() {
        assert_eq!(windows_feature_enabled("No-Such-Feature-Petribox"), None);
    }

    #[test]
    #[ignore = "needs a Windows edition that has the HypervisorPlatform feature"]
    fn feature_query_reads_a_real_feature() {
        assert!(windows_feature_enabled("HypervisorPlatform").is_some());
    }

    const HELPER_ENV: &str = "PETRIBOX_TEST_DETACH_HELPER";

    /// The middle process of `detached_child_does_not_hold_the_callers_pipe`.
    /// Does nothing when run as a normal test.
    #[test]
    #[expect(
        clippy::zombie_processes,
        reason = "the child is meant to outlive this process"
    )]
    fn detach_helper() {
        if std::env::var_os(HELPER_ENV).is_none() {
            return;
        }
        let child = spawn_detached(
            Command::new("ping")
                .args(["-n", "8", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .unwrap();
        println!("child-pid={}", child.id());
        // A later child that shares our output must still reach it.
        Command::new("cmd")
            .args(["/c", "echo shared-output-works"])
            .status()
            .unwrap();
    }

    /// A tool that starts a sandbox in the background reads our output until
    /// the pipe closes. The background process must not keep that pipe open.
    #[test]
    fn detached_child_does_not_hold_the_callers_pipe() {
        let started = Instant::now();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "os::windows::tests::detach_helper",
                "--nocapture",
            ])
            .env(HELPER_ENV, "1")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output() // returns when every holder of the stdout pipe has closed it
            .unwrap();
        let waited = started.elapsed();
        let text = String::from_utf8_lossy(&output.stdout);
        let pid: String = text
            .split("child-pid=")
            .nth(1)
            .expect("the helper printed its child")
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        Command::new("taskkill")
            .args(["/pid", &pid, "/f"])
            .output()
            .unwrap();
        assert!(
            waited < Duration::from_secs(4),
            "the caller waited {waited:?} for its pipe"
        );
        assert!(text.contains("shared-output-works"), "{text}");
    }

    const JOB_HELPER_ENV: &str = "PETRIBOX_TEST_JOB_HELPER";

    /// Run only as a child of the test below: joins a kill-on-close job,
    /// starts a long child, says its pid, and dies without cleaning up.
    #[test]
    fn job_helper() {
        if std::env::var_os(JOB_HELPER_ENV).is_none() {
            return;
        }
        end_children_with_this_process().unwrap();
        let child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        println!("child-pid={}", child.id());
        std::process::exit(3);
    }

    /// A supervisor that is killed must not leave its QEMU running.
    #[test]
    fn children_end_with_a_process_that_holds_them() {
        use std::io::BufRead;
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "os::windows::tests::job_helper", "--nocapture"])
            .env(JOB_HELPER_ENV, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Only the pid line: the child may hold the pipe open.
        let text = std::io::BufReader::new(helper.stdout.take().unwrap())
            .lines()
            .map_while(|line| line.ok())
            .find(|line| line.contains("child-pid="))
            .expect("the helper printed its child");
        assert_eq!(helper.wait().unwrap().code(), Some(3));
        let pid: u32 = text
            .split("child-pid=")
            .nth(1)
            .expect("the helper printed its child")
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap();
        let ended = match ProcessWatch::open(pid) {
            Ok(watch) => {
                let began = Instant::now();
                while !watch.exited() && began.elapsed() < Duration::from_secs(3) {
                    sleep(Duration::from_millis(50));
                }
                watch.exited()
            }
            Err(_) => true,
        };
        if !ended {
            let _ = Command::new("taskkill")
                .args(["/pid", &pid.to_string(), "/f"])
                .output();
        }
        assert!(ended, "the child outlived the process that started it");
    }

    #[test]
    fn arguments_are_quoted_only_when_needed() {
        let args =
            |list: &[&str]| join_args(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(args(&["/S", "/all"]), "/S /all");
        assert_eq!(args(&["a b", ""]), r#""a b" """#);
        assert_eq!(args(&[r"C:\dir one\"]), r#""C:\dir one\\""#);
        assert_eq!(args(&[r#"say "hi""#]), r#""say \"hi\"""#);
    }

    #[test]
    fn reads_the_exit_code_of_an_elevated_run() {
        assert_eq!(parse_elevated_output("exit=0\r\n").unwrap(), 0);
        assert_eq!(parse_elevated_output("noise\r\nexit=-5\r\n").unwrap(), -5);
        assert!(matches!(
            parse_elevated_output("failed\r\n"),
            Err(Error::Io { .. })
        ));
        assert!(matches!(parse_elevated_output(""), Err(Error::Io { .. })));
    }

    #[test]
    fn runs_a_program_as_the_current_user_with_exact_arguments() {
        let cmd = system_dir().join("cmd.exe");
        assert_eq!(run_as_invoker(&cmd, "/c exit 7").unwrap(), 7);
        assert!(matches!(
            run_as_invoker(Path::new("no-such-program.exe"), ""),
            Err(Error::Io { .. })
        ));
    }

    #[test]
    fn a_child_in_its_own_group_still_runs() {
        let mut cmd = quiet_command(&system_dir().join("cmd.exe"));
        cmd.args(["/c", "exit 4"]);
        own_process_group(&mut cmd);
        assert_eq!(cmd.status().unwrap().code(), Some(4));
    }

    #[test]
    fn quiet_command_runs_a_program() {
        let status = quiet_command(&system_dir().join("cmd.exe"))
            .args(["/c", "exit 3"])
            .status();
        assert_eq!(status.unwrap().code(), Some(3));
    }

    #[test]
    fn turning_on_a_feature_refuses_odd_names() {
        // Returns before anything is run, so no permission prompt appears.
        let result = enable_windows_feature("x & calc");
        assert!(matches!(result, Err(Error::Config { .. })), "{result:?}");
    }

    /// Reading the id from this process's token replaced `whoami.exe`,
    /// which took half a second, and several seconds when many sandboxes
    /// started at once.
    #[test]
    fn the_user_id_from_the_token_is_the_one_whoami_reports() {
        let whoami = system_tool("whoami.exe")
            .args(["/user", "/fo", "csv", "/nh"])
            .output()
            .unwrap();
        let expected = parse_sid(&String::from_utf8_lossy(&whoami.stdout)).unwrap();
        assert_eq!(current_user_sid().unwrap(), expected);
    }

    #[test]
    fn reads_the_user_id_from_whoami() {
        let line = format!("\"pc\\someone\",\"{}\"\r\n", "S-1-5-21-1-2-3-1001");
        assert_eq!(parse_sid(&line).as_deref(), Some("S-1-5-21-1-2-3-1001"));
        assert_eq!(parse_sid("\"a\",\"S-1-5; calc\""), None);
        assert_eq!(parse_sid(""), None);
    }
}

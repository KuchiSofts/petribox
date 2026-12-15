//! Starts QEMU for one sandbox and controls it while it runs.

use crate::agent::AgentLink;
use crate::args::{Firmware, Tuning, VmFiles, build_args};
use crate::locate::QemuInstall;
use crate::qmp::QmpClient;
use crate::ready::GuestPort;
use petribox_core::engine::{
    AgentHandle, Capabilities, EndReason, Engine, GuestFacts, Install, ShutdownMode, Vm,
};
use petribox_core::images::{BootFiles, ImageManifest, boot_files, load_manifest};
use petribox_core::os::{self, KillOnDropJob, UnixStream};
use petribox_core::paths::DataPaths;
use petribox_core::rundir::RunDir;
use petribox_core::spec::{GuestOs, NetworkMode, SystemKind, VmSpec};
use petribox_core::{Error, Result};
use petribox_net::policy::Policy;
use petribox_net::tcp::SystemConnector;
use serde_json::json;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// How long QEMU gets to open its sockets after it was started.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const QMP_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// QEMU greets on its control socket once the machine is set up, which a
/// busy PC can take a while to do. This long is waited while QEMU runs.
const GREETING_TIMEOUT: Duration = Duration::from_secs(60);
/// Keeps `poll_ready` within its promise of about 100 ms.
const GUEST_PORT_READ_TIMEOUT: Duration = Duration::from_millis(100);
/// How long QEMU gets to end by itself after `quit` before it is killed.
const QUIT_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);
const LOG_FILE: &str = "qemu.log";
/// The kernel command line after `root=`, the same one the image's boot
/// loader passes.
pub(crate) const KERNEL_ARGS: &str = "ro quiet console=tty1 console=ttyS0";
/// The file in the run folder that gets what the guest writes to its
/// serial console.
pub(crate) const SERIAL_LOG: &str = "serial.log";
/// After a failed connection, how long to wait to see whether QEMU is ending.
const EXIT_GRACE: Duration = Duration::from_millis(500);
const ENDED_EARLY: &str = "QEMU ended before it was ready";

fn first_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

/// Runs `qemu-img` and waits for it. When it fails, the error is the first
/// line it printed, or `failed` when it printed nothing.
pub(crate) fn qemu_img(install: &QemuInstall, args: &[&OsStr], failed: &str) -> Result<()> {
    qemu_img_until(install, args, failed, &AtomicBool::new(false))
}

/// `qemu_img` that ends qemu-img and gives `Error::Cancelled` soon after
/// `cancel` is set.
pub(crate) fn qemu_img_until(
    install: &QemuInstall,
    args: &[&OsStr],
    failed: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    const CONTEXT: &str = "running qemu-img";
    let mut child = os::quiet_command(&install.img())
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| Error::io("starting qemu-img", e))?;
    // Read on a thread of its own, so a chatty qemu-img never blocks.
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let said = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut stderr, &mut text);
        text
    });
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| Error::io(CONTEXT, e))? {
            break status;
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if status.success() {
        return Ok(());
    }
    let said = said.join().unwrap_or_default();
    Err(Error::Engine(
        first_line(&said).unwrap_or(failed).to_string(),
    ))
}

pub struct QemuEngine {
    pub install: QemuInstall,
    pub tuning: Tuning,
    /// The data folder, where `launch` looks for the image's kernel.
    pub paths: DataPaths,
}

/// What a boot gets besides the sandbox's disk.
#[derive(Default)]
pub struct BootExtras<'a> {
    /// A read-only disk with first-boot settings, used when an image is built.
    pub seed: Option<&'a Path>,
    /// A writable disk the guest copies files onto, used when an image is built.
    pub export: Option<&'a Path>,
    /// Kernel, ramdisk and command line, to start the kernel directly.
    pub kernel: Option<(&'a Path, Option<&'a Path>, &'a str)>,
    /// CD images, used when Windows is installed.
    pub cdroms: &'a [&'a Path],
    /// The USB stick with Windows' answer file.
    pub setup_stick: Option<&'a Path>,
    /// A restart of the guest ends QEMU. WHPX does not reset a Windows
    /// guest's processors properly, so a Windows build starts a new QEMU
    /// for each restart instead.
    pub no_reboot: bool,
    /// The machine stops at a power-off and QEMU is ended from here once
    /// the reason has been read. Used for installs.
    pub no_shutdown: bool,
    /// What the image itself asks for.
    pub image: ImageBoot,
    /// UEFI settings used where they are, not copied: an install keeps
    /// what its installer writes there across restarts.
    pub vars_in_place: Option<&'a Path>,
    /// The disk boots before the CDs.
    pub disk_first: bool,
}

/// The UEFI settings an install leaves behind, kept beside the user's own
/// image so that the boot entry its installer wrote is still there.
pub const VARS_FILE: &str = "vars.fd";

/// How an image wants to be started, beyond the engine's own settings.
#[derive(Debug, Default, PartialEq)]
pub struct ImageBoot {
    pub firmware: Option<Firmware>,
    pub windows_cpu: bool,
    /// The disk is on the SATA controller: a Windows Petribox did not
    /// install, which has no virtio driver.
    pub sata_disk: bool,
    /// The system needs an old PC's hardware: Windows XP or 7.
    pub old_pc: Option<SystemKind>,
    /// The UEFI settings each sandbox starts from a copy of.
    pub vars: Option<PathBuf>,
    /// The system has no Petribox agent, so it never reports in.
    pub no_agent: bool,
}

/// Only the user's own images carry boot settings; the images Petribox
/// builds start with the engine's.
pub fn image_boot(image_dir: &Path, manifest: &ImageManifest) -> ImageBoot {
    if manifest.os != GuestOs::Custom {
        return ImageBoot::default();
    }
    let firmware = if manifest.firmware == "bios" {
        Firmware::Bios
    } else {
        Firmware::Uefi
    };
    let vars = image_dir.join(VARS_FILE);
    ImageBoot {
        firmware: Some(firmware),
        windows_cpu: manifest.kind.is_some_and(SystemKind::is_windows),
        // A Windows with Petribox's agent was installed by Petribox, with
        // the virtio drivers.
        sata_disk: manifest.kind == Some(SystemKind::Windows) && manifest.agent.is_none(),
        old_pc: manifest.kind.filter(|kind| kind.old_pc()),
        vars: vars.is_file().then_some(vars),
        no_agent: manifest.agent.is_none(),
    }
}

impl QemuEngine {
    /// The image's kernel and ramdisk with the command line to start them,
    /// when the image has them. QEMU then starts the kernel itself and the
    /// firmware and boot loader are skipped. A sandbox that keeps its data
    /// may have installed a newer kernel on its own disk, so it always
    /// starts through its own boot loader.
    pub fn direct_boot(&self, spec: &VmSpec) -> Result<Option<(BootFiles, String)>> {
        if spec.persist.is_some() {
            return Ok(None);
        }
        let manifest = load_manifest(&self.paths, spec.os)?;
        let files = manifest.and_then(|m| boot_files(&self.paths, &m));
        Ok(files.map(|f| {
            let append = format!("root={} {KERNEL_ARGS}", f.root);
            (f, append)
        }))
    }

    /// Starts QEMU and connects to its control socket and its guest port.
    pub fn start(
        &self,
        spec: &VmSpec,
        run: &RunDir,
        disk: &Path,
        extras: &BootExtras,
    ) -> Result<QemuVm> {
        const CONTEXT: &str = "starting QEMU";
        let at = |name: &str| run.path.join(name);
        let (qmp_sock, agent_sock) = (run.socket("qmp")?, run.socket("agent")?);
        let (vnc_sock, net_sock) = (run.socket("vnc")?, run.socket("net")?);
        let (serial_log, log_path) = (at(SERIAL_LOG), at(LOG_FILE));
        let tuning = Tuning {
            firmware: extras.image.firmware.unwrap_or(self.tuning.firmware),
            ..self.tuning.clone()
        };
        let vars = match tuning.firmware {
            Firmware::Uefi if extras.vars_in_place.is_some() => {
                extras.vars_in_place.map(Path::to_path_buf)
            }
            Firmware::Uefi if extras.kernel.is_none() => {
                let vars = at(VARS_FILE);
                let template = match &extras.image.vars {
                    Some(own) => own.clone(),
                    None => self.install.firmware_vars_template(),
                };
                run_vars(&template, &vars)?;
                Some(vars)
            }
            _ => None,
        };
        let files = VmFiles {
            disk,
            seed: extras.seed,
            vars: vars.as_deref(),
            qmp_sock: &qmp_sock,
            agent_sock: &agent_sock,
            net_sock: &net_sock,
            vnc_sock: Some(&vnc_sock),
            serial_log: &serial_log,
            export: extras.export,
            kernel: extras.kernel,
            cdroms: extras.cdroms,
            setup_stick: extras.setup_stick,
            no_reboot: extras.no_reboot,
            no_shutdown: extras.no_shutdown,
            windows_cpu: extras.image.windows_cpu,
            sata_disk: extras.image.sata_disk,
            old_pc: extras.image.old_pc,
            disk_first: extras.disk_first,
        };
        let title = format!("petribox {} {}", spec.os, run.id);
        let log = File::create(&log_path).map_err(|e| Error::io(CONTEXT, e))?;
        let log_too = log.try_clone().map_err(|e| Error::io(CONTEXT, e))?;

        let mut command = os::quiet_command(&self.install.system());
        command
            .args(build_args(&self.install, spec, &files, &tuning, &title))
            .stdout(log)
            .stderr(log_too);
        os::own_process_group(&mut command);
        let mut child = command.spawn().map_err(|e| Error::io(CONTEXT, e))?;
        // From here on QEMU ends when `job` is dropped, which covers every
        // early return below and a crash of this process.
        let job = match KillOnDropJob::new().and_then(|job| job.assign(&child).map(|()| job)) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill();
                return Err(error);
            }
        };

        let connected =
            connect(&mut child, &qmp_sock, &agent_sock, &log_path).and_then(|(qmp, port)| {
                let net = match spec.network {
                    NetworkMode::Internet => Some(start_network(connect_or_exit(
                        &mut child, &net_sock, &log_path,
                    )?)?),
                    NetworkMode::None | NetworkMode::Host => None,
                };
                Ok((qmp, port, net))
            });
        match connected {
            Ok((qmp, port, net)) => Ok(QemuVm {
                reports_ready: !extras.image.no_agent,
                no_shutdown: extras.no_shutdown,
                found_off: false,
                child,
                _job: job,
                qmp,
                port,
                agent: None,
                _net: net,
                cut_short: Arc::new(AtomicBool::new(false)),
            }),
            // QEMU can open its socket and then end, for example when the
            // accelerator is missing. Its own words say more than ours.
            Err(error) => Err(exit_reason(&mut child, &log_path).unwrap_or(error)),
        }
    }
}

fn connect(
    child: &mut Child,
    qmp_sock: &Path,
    agent_sock: &Path,
    log_path: &Path,
) -> Result<(QmpClient<UnixStream>, GuestPort<UnixStream>)> {
    let with_timeout = |stream: &UnixStream, timeout| {
        let set = stream.set_read_timeout(Some(timeout));
        set.map_err(|e| Error::io("setting up a control socket", e))
    };
    let qmp_stream = connect_or_exit(child, qmp_sock, log_path)?;
    with_timeout(&qmp_stream, QMP_READ_TIMEOUT)?;
    let deadline = Instant::now() + GREETING_TIMEOUT;
    let mut qemu_runs = || Instant::now() < deadline && matches!(child.try_wait(), Ok(None));
    let qmp = QmpClient::handshake_waiting(qmp_stream, &mut qemu_runs)?;
    let port_stream = connect_or_exit(child, agent_sock, log_path)?;
    with_timeout(&port_stream, GUEST_PORT_READ_TIMEOUT)?;
    Ok((qmp, GuestPort::new(port_stream)))
}

/// How old the host's networks may get before the guest network reads them again.
const HOST_NETS_EVERY: Duration = Duration::from_secs(5);

/// Petribox's own guest network, which runs on a thread of its own until the
/// sandbox is dropped or QEMU closes the link.
struct Network {
    stop: Arc<AtomicBool>,
}

impl Drop for Network {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn start_network(link: UnixStream) -> Result<Network> {
    const CONTEXT: &str = "starting the guest network";
    let reader = link.try_clone().map_err(|e| Error::io(CONTEXT, e))?;
    let stop = Arc::new(AtomicBool::new(false));
    // Read again every few seconds, so a VPN or a new Wi-Fi is covered.
    let policy = Policy::watching(Arc::new(os::host_ipv4_networks), HOST_NETS_EVERY);
    let thread_stop = stop.clone();
    std::thread::Builder::new()
        .name("petribox-net".into())
        .spawn(move || {
            let _ = petribox_net::serve::serve(
                reader,
                link,
                policy,
                Arc::new(SystemConnector),
                thread_stop,
            );
        })
        .map_err(|e| Error::io(CONTEXT, e))?;
    Ok(Network { stop })
}

/// If QEMU has ended, or ends within a moment, the first line of its log.
fn exit_reason(child: &mut Child, log_path: &Path) -> Option<Error> {
    let deadline = Instant::now() + EXIT_GRACE;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            return None;
        }
        sleep(POLL);
    }
    let log = fs::read_to_string(log_path).unwrap_or_default();
    Some(Error::Engine(
        first_line(&log).unwrap_or(ENDED_EARLY).to_string(),
    ))
}

/// Connects to a socket QEMU is about to open. If QEMU ends first, the
/// error is the first line it wrote to its log.
fn connect_or_exit(child: &mut Child, socket: &Path, log_path: &Path) -> Result<UnixStream> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        if let Ok(stream) = UnixStream::connect(socket) {
            return Ok(stream);
        }
        if let Ok(Some(_)) = child.try_wait() {
            let log = fs::read_to_string(log_path).unwrap_or_default();
            return Err(Error::Engine(
                first_line(&log).unwrap_or(ENDED_EARLY).to_string(),
            ));
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout(
                "waiting for QEMU to open its control socket".into(),
            ));
        }
        sleep(POLL);
    }
}

impl Engine for QemuEngine {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            cpu_name: true,
            agent: true,
            snapshot_start: false,
        }
    }

    fn create_overlay(&self, backing: &Path, overlay: &Path) -> Result<()> {
        let mut args = ["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"]
            .map(OsStr::new)
            .to_vec();
        args.extend([backing.as_os_str(), overlay.as_os_str()]);
        qemu_img(&self.install, &args, "qemu-img could not make the disk")
    }

    fn launch(&self, spec: &VmSpec, run: &RunDir, disk: &Path) -> Result<Box<dyn Vm>> {
        let boot = self.direct_boot(spec)?;
        let kernel = boot
            .as_ref()
            .map(|(f, append)| (f.kernel.as_path(), f.initrd.as_deref(), append.as_str()));
        let image = load_manifest(&self.paths, spec.os)?
            .map(|m| image_boot(&self.paths.image_dir(spec.os), &m))
            .unwrap_or_default();
        Ok(Box::new(self.start(
            spec,
            run,
            disk,
            &sandbox_extras(kernel, image),
        )?))
    }

    fn launch_install(
        &self,
        spec: &VmSpec,
        run: &RunDir,
        install: &Install,
    ) -> Result<Box<dyn Vm>> {
        Ok(Box::new(self.start_install(spec, run, install)?))
    }
}

/// How a sandbox boots. A restart from inside stops the machine: WHPX does
/// not reset a guest properly, so the supervisor starts a new QEMU on the
/// same disk instead. QEMU waits with the machine off, so the supervisor can
/// read whether the guest restarted or shut down.
fn sandbox_extras<'a>(
    kernel: Option<(&'a Path, Option<&'a Path>, &'a str)>,
    image: ImageBoot,
) -> BootExtras<'a> {
    BootExtras {
        kernel,
        image,
        no_reboot: true,
        no_shutdown: true,
        ..BootExtras::default()
    }
}

impl QemuEngine {
    /// Starts an install: the ISO as a CD, the new disk booted first once
    /// it holds a system, and the install's own firmware settings.
    fn start_install(&self, spec: &VmSpec, run: &RunDir, install: &Install) -> Result<QemuVm> {
        let firmware = if install.firmware == "bios" {
            Firmware::Bios
        } else {
            Firmware::Uefi
        };
        if firmware == Firmware::Uefi && !install.vars.exists() {
            copy_writable(&self.install.firmware_vars_template(), &install.vars)?;
        }
        let windows = install.kind.is_windows();
        let cdroms = [install.iso.as_path()];
        let extras = BootExtras {
            cdroms: &cdroms,
            // WHPX does not reset a Windows guest properly; the supervisor
            // starts a new QEMU for each restart instead.
            no_reboot: windows,
            no_shutdown: true,
            image: ImageBoot {
                firmware: Some(firmware),
                windows_cpu: windows,
                sata_disk: install.kind == SystemKind::Windows,
                old_pc: Some(install.kind).filter(|kind| kind.old_pc()),
                vars: None,
                no_agent: true,
            },
            vars_in_place: (firmware == Firmware::Uefi).then_some(install.vars.as_path()),
            disk_first: true,
            ..BootExtras::default()
        };
        self.start(spec, run, &install.disk, &extras)
    }
}

/// The firmware settings of a run: a writable copy of `template` the first
/// time, then what the guest wrote, for the QEMU started after a restart.
fn run_vars(template: &Path, vars: &Path) -> Result<()> {
    if vars.exists() {
        return Ok(());
    }
    copy_writable(template, vars)
}

/// Copies UEFI settings for QEMU to write to. A kept image's settings are
/// read-only, and a copy keeps that flag on Windows.
fn copy_writable(from: &Path, to: &Path) -> Result<()> {
    const CONTEXT: &str = "copying the firmware settings";
    fs::copy(from, to).map_err(|e| Error::io(CONTEXT, e))?;
    let mut permissions = fs::metadata(to)
        .map_err(|e| Error::io(CONTEXT, e))?
        .permissions();
    if permissions.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(to, permissions).map_err(|e| Error::io(CONTEXT, e))?;
    }
    Ok(())
}

/// QEMU run states after which the machine never runs again.
pub(crate) const DEAD_STATES: [&str; 3] = ["internal-error", "guest-panicked", "io-error"];

/// How the machine ended. `found_off`: QEMU was found waiting with the
/// machine off and ended from here; only then does the guest's last
/// `SHUTDOWN` reason explain the end.
fn end_reason(found_off: bool, qmp_reason: Option<&str>) -> EndReason {
    if !found_off {
        return EndReason::Unknown;
    }
    match qmp_reason {
        Some("guest-reset") => EndReason::Reset,
        Some("guest-shutdown") => EndReason::PowerOff,
        _ => EndReason::Unknown,
    }
}

pub struct QemuVm {
    reports_ready: bool,
    /// QEMU runs with `-no-shutdown`: a machine that is off is ended here.
    no_shutdown: bool,
    /// The machine was found off, not crashed, before QEMU was ended.
    found_off: bool,
    child: Child,
    _job: KillOnDropJob,
    qmp: QmpClient<UnixStream>,
    port: GuestPort<UnixStream>,
    agent: Option<Arc<AgentLink<UnixStream>>>,
    _net: Option<Network>,
    cut_short: Arc<AtomicBool>,
}

impl QemuVm {
    /// The next line the guest sent over its port, if a whole one is there.
    /// Returns within about 100 ms.
    pub fn next_guest_line(&mut self) -> Result<Option<String>> {
        self.port.next_line()
    }

    /// QEMU's run state of the machine, such as `running`, `paused` or
    /// `internal-error`.
    pub fn run_state(&mut self) -> Result<String> {
        let status = self.qmp.execute("query-status", None)?;
        status["status"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::Engine("QEMU gave no run state".into()))
    }

    /// Presses and releases Enter on the guest's keyboard.
    pub fn press_enter(&mut self) -> Result<()> {
        let keys = json!({ "keys": [{ "type": "qcode", "data": "ret" }] });
        self.qmp.execute("send-key", Some(keys)).map(|_| ())
    }

    /// QEMU's exit code, if it has ended.
    fn child_exit(&mut self) -> Result<Option<i32>> {
        let status = self
            .child
            .try_wait()
            .map_err(|e| Error::io("checking on QEMU", e))?;
        Ok(status.map(|status| status.code().unwrap_or(-1)))
    }

    /// Whether QEMU ended within `limit`.
    fn ended_within(&mut self, limit: Duration) -> Result<bool> {
        let deadline = Instant::now() + limit;
        loop {
            if self.try_wait_exit()?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            sleep(POLL);
        }
    }
}

impl Vm for QemuVm {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn poll_ready(&mut self) -> Result<Option<GuestFacts>> {
        let facts = self.port.poll_ready()?;
        if facts.is_some() && self.port.agent_version().is_some() && self.agent.is_none() {
            // From here on the agent link owns the port; nothing else reads it.
            let stream = self
                .port
                .stream()
                .try_clone()
                .map_err(|e| Error::io("opening the guest agent's port", e))?;
            self.agent = Some(Arc::new(AgentLink::new(stream, self.port.take_buffer())));
        }
        Ok(facts)
    }

    fn agent_version(&self) -> Option<u32> {
        self.port.agent_version()
    }

    fn reports_ready(&self) -> bool {
        self.reports_ready
    }

    fn end_reason(&mut self) -> EndReason {
        end_reason(self.found_off, self.qmp.shutdown_reason().as_deref())
    }

    fn agent(&self) -> Option<Arc<dyn AgentHandle>> {
        self.agent.clone().map(|link| link as Arc<dyn AgentHandle>)
    }

    fn try_wait_exit(&mut self) -> Result<Option<i32>> {
        let ended = self.child_exit()?;
        if ended.is_some() || !self.no_shutdown {
            return Ok(ended);
        }
        // Reading the state also reads the SHUTDOWN event that came first.
        let Ok(state) = self.run_state() else {
            return Ok(None);
        };
        if state == "shutdown" {
            self.found_off = true;
        } else if !DEAD_STATES.contains(&state.as_str()) {
            return Ok(None);
        }
        // The machine is off or dead, and nothing more runs in it.
        let _ = self.qmp.execute("quit", None);
        let deadline = Instant::now() + QUIT_WAIT;
        while Instant::now() < deadline {
            if let Some(code) = self.child_exit()? {
                return Ok(Some(code));
            }
            sleep(POLL);
        }
        let _ = self.child.kill();
        self.child
            .wait()
            .map(|status| Some(status.code().unwrap_or(-1)))
            .map_err(|e| Error::io("ending QEMU", e))
    }

    fn screenshot(&mut self, dest: &Path) -> Result<()> {
        let arguments = json!({ "filename": dest.to_string_lossy(), "format": "png" });
        self.qmp.execute("screendump", Some(arguments)).map(|_| ())
    }

    fn cut_short(&self) -> Arc<AtomicBool> {
        self.cut_short.clone()
    }

    fn shutdown(&mut self, mode: ShutdownMode) -> Result<()> {
        if let ShutdownMode::Graceful { wait } = mode {
            // Presses the guest's power button. A guest that ignores it is
            // ended below like any other.
            let _ = self.qmp.execute("system_powerdown", None);
            let deadline = Instant::now() + wait;
            while !self.cut_short.load(Ordering::SeqCst) && Instant::now() < deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if self.ended_within((POLL * 5).min(left))? {
                    return Ok(());
                }
            }
        }
        let _ = self.qmp.execute("quit", None);
        if self.ended_within(QUIT_WAIT)? {
            return Ok(());
        }
        let _ = self.child.kill();
        self.child
            .wait()
            .map(|_| ())
            .map_err(|e| Error::io("ending QEMU", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #67: WHPX does not reset a guest properly, so a restart from
    /// inside ends QEMU and the supervisor starts a new one, for every
    /// sandbox.
    /// A restart starts a new QEMU in the same run folder: the firmware
    /// settings the guest wrote stay, as on a real PC.
    #[test]
    fn a_restart_keeps_the_firmware_settings() {
        let d = tempfile::tempdir().unwrap();
        let template = d.path().join("template.fd");
        fs::write(&template, b"template").unwrap();
        let vars = d.path().join("vars.fd");
        run_vars(&template, &vars).unwrap();
        assert_eq!(fs::read(&vars).unwrap(), b"template");
        fs::write(&vars, b"written by the guest").unwrap();
        run_vars(&template, &vars).unwrap();
        assert_eq!(fs::read(&vars).unwrap(), b"written by the guest");
    }

    #[test]
    fn a_sandbox_restart_ends_qemu() {
        for image in [
            ImageBoot::default(),
            ImageBoot {
                windows_cpu: true,
                ..ImageBoot::default()
            },
        ] {
            let extras = sandbox_extras(None, image);
            assert!(extras.no_reboot);
            // QEMU waits with the machine off, so the supervisor can tell a
            // restart from a power-off.
            assert!(extras.no_shutdown);
        }
    }

    #[test]
    fn firmware_settings_are_copied_writable() {
        let d = tempfile::tempdir().unwrap();
        let kept = d.path().join("kept.fd");
        fs::write(&kept, b"settings").unwrap();
        let mut read_only = fs::metadata(&kept).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&kept, read_only).unwrap();
        let copy = d.path().join("run.fd");
        copy_writable(&kept, &copy).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"settings");
        assert!(!fs::metadata(&copy).unwrap().permissions().readonly());
        assert!(fs::metadata(&kept).unwrap().permissions().readonly());
        let mut writable = fs::metadata(&kept).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        writable.set_readonly(false);
        fs::set_permissions(&kept, writable).unwrap();
    }

    fn custom_manifest(firmware: &str, kind: Option<SystemKind>) -> ImageManifest {
        let mut value = serde_json::json!({
            "os": "custom", "release": "my.iso", "source_url": "file:my.iso",
            "source_sha256": "s", "built_utc": "t", "firmware": firmware,
            "disk_bytes": 1, "idle_used_kb": 0
        });
        if let Some(kind) = kind {
            value["kind"] = serde_json::to_value(kind).unwrap();
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn only_a_guest_power_off_ends_an_install() {
        assert_eq!(end_reason(true, Some("guest-reset")), EndReason::Reset);
        assert_eq!(
            end_reason(true, Some("guest-shutdown")),
            EndReason::PowerOff
        );
        assert_eq!(end_reason(true, Some("host-signal")), EndReason::Unknown);
        assert_eq!(end_reason(true, None), EndReason::Unknown);
        // A restart QEMU handled itself earlier does not explain a later
        // crash: only a machine found off counts.
        assert_eq!(end_reason(false, Some("guest-reset")), EndReason::Unknown);
        assert_eq!(
            end_reason(false, Some("guest-shutdown")),
            EndReason::Unknown
        );
    }

    #[test]
    fn a_bios_image_boots_without_uefi() {
        let d = tempfile::tempdir().unwrap();
        let boot = image_boot(d.path(), &custom_manifest("bios", None));
        assert_eq!(boot.firmware, Some(Firmware::Bios));
        assert!(!boot.windows_cpu);
        assert!(boot.no_agent, "nothing in the user's own system reports in");
        assert_eq!(boot.vars, None);
    }

    #[test]
    fn a_windows_kind_gets_the_windows_cpu() {
        let d = tempfile::tempdir().unwrap();
        let boot = image_boot(
            d.path(),
            &custom_manifest("uefi", Some(SystemKind::Windows)),
        );
        assert_eq!(boot.firmware, Some(Firmware::Uefi));
        assert!(boot.windows_cpu && boot.sata_disk && boot.no_agent);
        assert_eq!(boot.old_pc, None);
    }

    /// Petribox installed the drivers and the agent in a trimmed Windows.
    #[test]
    fn a_trimmed_windows_image_boots_like_petribox_windows() {
        let d = tempfile::tempdir().unwrap();
        let mut manifest = custom_manifest("uefi", Some(SystemKind::Windows));
        manifest.agent = Some(petribox_proto::VERSION);
        let boot = image_boot(d.path(), &manifest);
        assert!(boot.windows_cpu);
        assert!(!boot.sata_disk, "the virtio disk driver is installed");
        assert!(!boot.no_agent, "the agent reports in");
    }

    #[test]
    fn a_windows_xp_image_starts_on_an_old_pc() {
        let d = tempfile::tempdir().unwrap();
        let boot = image_boot(
            d.path(),
            &custom_manifest("bios", Some(SystemKind::WindowsXp)),
        );
        assert_eq!(boot.firmware, Some(Firmware::Bios));
        assert!(boot.windows_cpu);
        assert_eq!(boot.old_pc, Some(SystemKind::WindowsXp));
    }

    #[test]
    fn a_windows_7_image_starts_on_an_old_pc() {
        let d = tempfile::tempdir().unwrap();
        let boot = image_boot(
            d.path(),
            &custom_manifest("bios", Some(SystemKind::Windows7)),
        );
        assert!(boot.windows_cpu);
        assert_eq!(boot.old_pc, Some(SystemKind::Windows7));
    }

    #[test]
    fn an_image_with_its_own_firmware_settings_starts_from_them() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("vars.fd"), b"entries").unwrap();
        let boot = image_boot(d.path(), &custom_manifest("uefi", None));
        assert_eq!(boot.vars, Some(d.path().join("vars.fd")));
    }

    #[test]
    fn images_petribox_builds_keep_the_engine_settings() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("vars.fd"), b"stray").unwrap();
        let mut ubuntu = custom_manifest("bios", Some(SystemKind::Windows));
        ubuntu.os = GuestOs::Ubuntu;
        assert_eq!(image_boot(d.path(), &ubuntu), ImageBoot::default());
    }
    use crate::locate;
    use petribox_core::paths::DataPaths;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    /// A program that stays up for a while and does nothing, in place of QEMU.
    fn idle_child() -> Child {
        let mut command = if cfg!(windows) {
            let mut c = Command::new(r"C:\Windows\System32\ping.exe");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        command.stdout(Stdio::null()).spawn().unwrap()
    }

    /// QEMU opens its control socket at once but greets only when the
    /// machine is set up. A greeting later than one read timeout must not
    /// fail the start while QEMU is still running.
    #[test]
    fn a_greeting_after_the_read_timeout_is_waited_for() {
        use petribox_core::os::UnixListener;
        use std::io::{BufRead, BufReader, Write};
        let dir = tempfile::tempdir().unwrap();
        let (qmp_sock, agent_sock) = (dir.path().join("q.sock"), dir.path().join("a.sock"));
        let qmp = UnixListener::bind(&qmp_sock).unwrap();
        let agent = UnixListener::bind(&agent_sock).unwrap();
        let fake_qemu = std::thread::spawn(move || {
            let (stream, _) = qmp.accept().unwrap();
            sleep(QMP_READ_TIMEOUT + Duration::from_secs(1));
            let mut writer = stream.try_clone().unwrap();
            writeln!(
                writer,
                r#"{{"QMP": {{"version": {{}}, "capabilities": []}}}}"#
            )
            .unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            writeln!(writer, r#"{{"return": {{}}}}"#).unwrap();
            agent.accept().unwrap()
        });
        let mut child = idle_child();
        let log = dir.path().join("qemu.log");
        let connected = connect(&mut child, &qmp_sock, &agent_sock, &log);
        let _ = child.kill();
        assert!(connected.is_ok(), "{:?}", connected.err());
        fake_qemu.join().unwrap();
    }

    #[test]
    fn first_line_skips_blank_lines() {
        assert_eq!(
            first_line("\r\n  \nqemu: bad thing\nmore"),
            Some("qemu: bad thing")
        );
        assert_eq!(first_line(" \n"), None);
    }

    fn engine_in(paths: &DataPaths) -> QemuEngine {
        QemuEngine {
            install: QemuInstall {
                dir: "Q".into(),
                version: (11, 1, 0),
            },
            tuning: Tuning::default(),
            paths: paths.clone(),
        }
    }

    #[test]
    fn capabilities_of_this_engine() {
        let engine = engine_in(&DataPaths { root: "D".into() });
        let c = engine.capabilities();
        assert!(c.cpu_name && c.agent && !c.snapshot_start);
    }

    #[test]
    fn the_kernel_is_used_when_the_image_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        let engine = engine_in(&paths);
        let throwaway = petribox_core::config::resolve(
            "ubuntu",
            &petribox_core::config::Overrides::default(),
            2,
        )
        .unwrap();
        assert_eq!(engine.direct_boot(&throwaway).unwrap(), None);

        let image = paths.image_dir(petribox_core::spec::GuestOs::Ubuntu);
        std::fs::create_dir_all(&image).unwrap();
        std::fs::write(image.join("vmlinuz"), "k").unwrap();
        std::fs::write(image.join("initrd.img"), "i").unwrap();
        let manifest = serde_json::json!({
            "os": "ubuntu", "release": "26.04", "source_url": "u", "source_sha256": "s",
            "built_utc": "t", "firmware": "uefi", "disk_bytes": 1, "idle_used_kb": 1,
            "kernel": "vmlinuz", "initrd": "initrd.img", "root": "LABEL=cloudimg-rootfs"
        });
        std::fs::write(image.join("manifest.json"), manifest.to_string()).unwrap();
        let (files, append) = engine.direct_boot(&throwaway).unwrap().unwrap();
        assert_eq!(files.kernel, image.join("vmlinuz"));
        assert_eq!(files.initrd, Some(image.join("initrd.img")));
        assert_eq!(
            append,
            "root=LABEL=cloudimg-rootfs ro quiet console=tty1 console=ttyS0"
        );
        // A kept sandbox may install a newer kernel on its own disk, so it
        // starts through its own boot loader.
        let kept = VmSpec {
            persist: Some("box-1".into()),
            ..throwaway
        };
        assert_eq!(engine.direct_boot(&kept).unwrap(), None);
    }

    // The tests below start the real program with software emulation and no
    // window, on an empty disk. They need no Windows feature and no guest.

    struct Real {
        _dir: tempfile::TempDir,
        engine: QemuEngine,
        paths: DataPaths,
        spec: VmSpec,
    }

    fn real(accel: &str) -> Real {
        let install =
            locate::find(&DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        let overrides = petribox_core::config::Overrides {
            cpus: Some(1),
            memory: Some("512M".into()),
            headless: true,
            ..Default::default()
        };
        let spec = petribox_core::config::resolve("ubuntu", &overrides, 16).unwrap();
        let tuning = Tuning {
            accel: accel.into(),
            cpu_base: "max".into(),
            ..Tuning::default()
        };
        Real {
            _dir: dir,
            engine: QemuEngine {
                install,
                tuning,
                paths: paths.clone(),
            },
            paths,
            spec,
        }
    }

    /// An empty base disk plus an overlay on it, made by the engine.
    fn disks(real: &Real, run: &RunDir) -> std::path::PathBuf {
        let base = real.paths.root.join("base.qcow2");
        let made = os::quiet_command(&real.engine.install.img())
            .args(["create", "-q", "-f", "qcow2"])
            .arg(&base)
            .arg("1G")
            .status()
            .unwrap();
        assert!(made.success());
        let overlay = run.path.join("disk.qcow2");
        real.engine.create_overlay(&base, &overlay).unwrap();
        assert!(overlay.is_file());
        overlay
    }

    /// Types `text` on the guest's keyboard. Knows only what the test types.
    fn type_text(vm: &mut QemuVm, text: &str) {
        for c in text.chars() {
            let code = match c {
                ' ' => "spc".to_string(),
                '-' => "minus".to_string(),
                '\n' => "ret".to_string(),
                c => c.to_string(),
            };
            let keys = json!({ "keys": [{ "type": "qcode", "data": code }] });
            vm.qmp.execute("send-key", Some(keys)).unwrap();
            sleep(Duration::from_millis(50));
        }
    }

    /// The whole own-ISO path on the real program: an install whose guest
    /// powers itself off (the UEFI shell's `reset -s`) is kept as the
    /// custom image, with its firmware settings, and then starts as one.
    #[test]
    #[ignore = "needs QEMU"]
    fn real_install_that_powers_off_is_kept() {
        use crate::image_custom::{self, CustomBuild};
        let real = real("tcg");
        let iso = real.paths.root.join("blank.iso");
        fs::write(&iso, vec![0u8; 1 << 20]).unwrap();
        let build = CustomBuild {
            iso,
            kind: SystemKind::Other,
            firmware: "uefi".into(),
            disk_size: "1G".into(),
        };
        let prepared = image_custom::prepare(&real.engine.install, &real.paths, build).unwrap();
        let overrides = petribox_core::config::Overrides {
            cpus: Some(1),
            memory: Some("512M".into()),
            no_net: true,
            headless: true,
            ..Default::default()
        };
        let spec = petribox_core::config::resolve("custom", &overrides, 16).unwrap();
        let run = RunDir::create(&real.paths).unwrap();
        let mut vm = real
            .engine
            .start_install(&spec, &run, &prepared.install)
            .unwrap();
        assert!(!vm.reports_ready());
        // The shell comes up after the CD and the empty disk fail to boot.
        // Typing early only leaves a wrong line, which Enter clears.
        let deadline = Instant::now() + Duration::from_secs(240);
        while vm.try_wait_exit().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the guest never powered off");
            sleep(Duration::from_secs(10));
            if vm.try_wait_exit().unwrap().is_none() {
                type_text(&mut vm, "\nreset -s\n");
            }
        }
        assert_eq!(vm.end_reason(), EndReason::PowerOff);
        drop(vm);
        run.remove().unwrap();

        let cancel = AtomicBool::new(false);
        let manifest =
            image_custom::finish(&real.engine.install, &real.paths, prepared, &cancel).unwrap();
        assert_eq!(manifest.kind, Some(SystemKind::Other));
        let dir = real.paths.image_dir(GuestOs::Custom);
        let golden = real.paths.golden_disk(GuestOs::Custom);
        for kept in [&golden, &dir.join(VARS_FILE)] {
            assert!(
                fs::metadata(kept).unwrap().permissions().readonly(),
                "{kept:?}"
            );
        }
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("install") || name.contains("sealed"))
            .collect();
        assert!(left.is_empty(), "{left:?}");

        let run = RunDir::create(&real.paths).unwrap();
        let disk = run.path.join("disk.qcow2");
        real.engine.create_overlay(&golden, &disk).unwrap();
        let mut vm = real.engine.launch(&spec, &run, &disk).unwrap();
        assert!(!vm.reports_ready());
        sleep(Duration::from_secs(2));
        assert_eq!(vm.try_wait_exit().unwrap(), None);
        vm.shutdown(ShutdownMode::Kill).unwrap();
        run.remove().unwrap();
    }

    /// Types `line` again and again until QEMU ends, then says why.
    fn type_until_ended(vm: &mut QemuVm, line: &str) -> EndReason {
        let deadline = Instant::now() + Duration::from_secs(240);
        while vm.try_wait_exit().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the guest never ended");
            sleep(Duration::from_secs(10));
            if vm.try_wait_exit().unwrap().is_none() {
                type_text(vm, line);
            }
        }
        vm.end_reason()
    }

    /// A Windows install restarts by ending QEMU; the next start runs on the
    /// same disk and firmware settings, and a power-off is still seen.
    #[test]
    #[ignore = "needs QEMU"]
    fn real_windows_install_restart_ends_qemu_as_a_reset() {
        use crate::image_custom::{self, CustomBuild};
        let real = real("tcg");
        let iso = real.paths.root.join("blank.iso");
        fs::write(&iso, vec![0u8; 1 << 20]).unwrap();
        let build = CustomBuild {
            iso,
            kind: SystemKind::Windows,
            firmware: "uefi".into(),
            disk_size: "1G".into(),
        };
        let prepared = image_custom::prepare(&real.engine.install, &real.paths, build).unwrap();
        let overrides = petribox_core::config::Overrides {
            cpus: Some(1),
            memory: Some("512M".into()),
            no_net: true,
            headless: true,
            ..Default::default()
        };
        let spec = petribox_core::config::resolve("custom", &overrides, 16).unwrap();
        let run = RunDir::create(&real.paths).unwrap();
        let install = &prepared.install;
        let mut vm = real.engine.start_install(&spec, &run, install).unwrap();
        assert_eq!(type_until_ended(&mut vm, "\nreset\n"), EndReason::Reset);
        drop(vm);
        let mut vm = real.engine.start_install(&spec, &run, install).unwrap();
        assert_eq!(
            type_until_ended(&mut vm, "\nreset -s\n"),
            EndReason::PowerOff
        );
        drop(vm);
        run.remove().unwrap();
    }

    #[test]
    #[ignore = "needs QEMU"]
    fn real_launch_screenshot_and_kill() {
        let real = real("tcg");
        let run = RunDir::create(&real.paths).unwrap();
        let disk = disks(&real, &run);
        let mut vm = real.engine.launch(&real.spec, &run, &disk).unwrap();
        assert!(vm.pid() > 0);
        let started = Instant::now();
        assert_eq!(
            vm.poll_ready().unwrap(),
            None,
            "no guest system, so never ready"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(vm.try_wait_exit().unwrap(), None);
        let shot = real.paths.root.join("shot.png");
        vm.screenshot(&shot).unwrap();
        assert_eq!(&std::fs::read(&shot).unwrap()[..4], b"\x89PNG");
        vm.shutdown(ShutdownMode::Kill).unwrap();
        assert!(vm.try_wait_exit().unwrap().is_some());
        run.remove().unwrap();
    }

    #[test]
    #[ignore = "needs QEMU"]
    fn real_graceful_shutdown_ends_a_guest_that_does_not_listen() {
        let real = real("tcg");
        let run = RunDir::create(&real.paths).unwrap();
        let disk = disks(&real, &run);
        let mut vm = real.engine.launch(&real.spec, &run, &disk).unwrap();
        let started = Instant::now();
        vm.shutdown(ShutdownMode::Graceful {
            wait: Duration::from_secs(1),
        })
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(vm.try_wait_exit().unwrap().is_some());
    }

    #[test]
    #[ignore = "needs QEMU"]
    fn real_launch_says_why_qemu_stopped() {
        let real = real("no-such-accelerator");
        let run = RunDir::create(&real.paths).unwrap();
        let disk = disks(&real, &run);
        let started = Instant::now();
        let result = real.engine.launch(&real.spec, &run, &disk);
        let Err(Error::Engine(said)) = result else {
            panic!("expected an engine error")
        };
        assert!(said.contains("no-such-accelerator"), "{said}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    #[ignore = "needs QEMU"]
    fn real_vm_ends_when_its_owner_lets_go() {
        let real = real("tcg");
        let run = RunDir::create(&real.paths).unwrap();
        let disk = disks(&real, &run);
        let vm = real.engine.launch(&real.spec, &run, &disk).unwrap();
        drop(vm); // no shutdown call: this is what a crash of the owner looks like
        run.remove().unwrap(); // only works once QEMU has let go of its files
    }

    /// The supervisor from the core crate with the real engine: the sandbox
    /// starts, answers over its control socket and leaves nothing behind.
    #[test]
    #[ignore = "needs QEMU"]
    fn real_sandbox_under_the_supervisor_leaves_nothing() {
        use petribox_core::control::{Request, State, request};
        use petribox_core::rundir::list_ids;
        use petribox_core::supervisor::{Supervise, supervise};
        use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let real = real("tcg");
        let image = real.paths.golden_disk(real.spec.os);
        std::fs::create_dir_all(image.parent().unwrap()).unwrap();
        let made = os::quiet_command(&real.engine.install.img())
            .args(["create", "-q", "-f", "qcow2"])
            .arg(&image)
            .arg("1G")
            .status()
            .unwrap();
        assert!(made.success());
        let job = Supervise {
            paths: &real.paths,
            engine: &real.engine,
            spec: real.spec.clone(),
            started: Instant::now(),
            ready_timeout: Duration::from_millis(500),
            stop: Arc::new(AtomicBool::new(false)),
            install: None,
            powered_off: Arc::new(AtomicBool::new(false)),
        };
        let stop = job.stop.clone();
        let ask = |dir: &Path, req: &Request| request(dir, req, Duration::from_secs(5));

        let (last, seen) = std::thread::scope(|scope| {
            let sandbox = scope.spawn(move || {
                let mut seen = Vec::new();
                let last = supervise(job, &mut |status| seen.push(status.state));
                (last, seen)
            });
            let checked = catch_unwind(AssertUnwindSafe(|| {
                let deadline = Instant::now() + Duration::from_secs(30);
                let (dir, status) = loop {
                    assert!(Instant::now() < deadline, "the sandbox never answered");
                    if let Some(id) = list_ids(&real.paths).unwrap().first() {
                        let dir = real.paths.run().join(id);
                        if let Ok(status) = ask(&dir, &Request::Status)
                            && status.state == State::Unresponsive
                        {
                            break (dir, status);
                        }
                    }
                    sleep(POLL);
                };
                assert!(status.pid > 0 && status.facts.is_none());
                let shot = real.paths.root.join("shot.png");
                ask(&dir, &Request::Screenshot { path: shot.clone() }).unwrap();
                assert_eq!(&std::fs::read(&shot).unwrap()[..4], b"\x89PNG");
                let reply = ask(&dir, &Request::Stop { force: false }).unwrap();
                assert_eq!(reply.state, State::Closing);
            }));
            stop.store(true, Ordering::SeqCst);
            let done = sandbox.join().unwrap();
            if let Err(panic) = checked {
                resume_unwind(panic);
            }
            done
        });
        assert_eq!(last.unwrap().state, State::Closing);
        assert_eq!(seen, [State::Starting, State::Unresponsive, State::Closing]);
        let left = std::fs::read_dir(real.paths.run()).unwrap().count();
        assert_eq!(left, 0, "the run folder is gone");
    }
}

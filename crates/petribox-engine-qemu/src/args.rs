//! Builds the QEMU command line for one sandbox.
//!
//! Nothing here opens a TCP port: the control channel and the guest port are
//! Unix domain sockets, and the network is QEMU's user-mode network, which
//! only makes outgoing connections.

use crate::locate::QemuInstall;
use petribox_core::spec::{GuestOs, NetworkMode, SystemKind, VmSpec};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Firmware {
    Uefi,
    Bios,
}

/// The engine settings that were chosen by measuring on a real machine.
/// They are recorded in `docs/engine-notes.md`.
#[derive(Clone, Debug)]
pub struct Tuning {
    /// The value of `-accel`.
    pub accel: String,
    /// The CPU model the guest's CPU is built from.
    pub cpu_base: String,
    pub firmware: Firmware,
    pub display_device: String,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            accel: "whpx".into(),
            cpu_base: "host".into(),
            firmware: Firmware::Uefi,
            display_device: "virtio-vga".into(),
        }
    }
}

/// The files and sockets of one sandbox.
#[derive(Clone, Copy, Debug)]
pub struct VmFiles<'a> {
    pub disk: &'a Path,
    /// A second, read-only disk with first-boot settings, used when an image is built.
    pub seed: Option<&'a Path>,
    /// This sandbox's own copy of the UEFI settings store.
    pub vars: Option<&'a Path>,
    pub qmp_sock: &'a Path,
    pub agent_sock: &'a Path,
    /// The socket QEMU listens on for Petribox's own guest network.
    pub net_sock: &'a Path,
    /// The VNC socket a Petribox window shows the guest's screen through.
    pub vnc_sock: Option<&'a Path>,
    pub serial_log: &'a Path,
    /// A writable disk the guest copies files onto, used when an image is built.
    pub export: Option<&'a Path>,
    /// Kernel, initial ramdisk and kernel command line. QEMU then starts
    /// the kernel itself, with no firmware menu or boot loader.
    pub kernel: Option<(&'a Path, Option<&'a Path>, &'a str)>,
    /// Read-only CD images, used when Windows is installed.
    pub cdroms: &'a [&'a Path],
    /// A read-only USB stick with Windows' answer file, which Windows setup
    /// only looks for on removable media.
    pub setup_stick: Option<&'a Path>,
    /// A restart of the guest ends QEMU in place of resetting the machine.
    pub no_reboot: bool,
    /// A power-off stops the machine and leaves QEMU running, so the reason
    /// can still be read: on Windows, the socket loses what QEMU sent last
    /// once QEMU has ended.
    pub no_shutdown: bool,
    /// The guest is Windows, whatever `spec.os` says: the user's own
    /// Windows image.
    pub windows_cpu: bool,
    /// The system disk is on the SATA (AHCI) controller: the user's own
    /// Windows, whose setup has no virtio driver.
    pub sata_disk: bool,
    /// An old PC's hardware, for Windows XP or 7: the i440FX machine with
    /// IDE disks and UHCI USB, a network card and display the system has a
    /// driver for, and no virtio device, which it would ask a driver for.
    pub old_pc: Option<SystemKind>,
    /// The firmware tries the disk before the CDs: an install, whose
    /// installer restarts into the system it put on the disk.
    pub disk_first: bool,
}

/// QEMU splits option values at commas. A doubled comma stands for one.
pub fn escape_opt(value: &str) -> String {
    value.replace(',', ",,")
}

fn escape_path(path: &Path) -> String {
    escape_opt(&path.display().to_string())
}

/// CPU features whose registers only XSAVE saves: AVX and everything built
/// on it. QEMU names, as `-cpu help` lists them.
const NEEDS_XSAVE: &[&str] = &[
    "avx",
    "avx2",
    "fma",
    "fma4",
    "xop",
    "f16c",
    "avx-vnni",
    "avx-vnni-int8",
    "avx-vnni-int16",
    "avx-ifma",
    "avx-ne-convert",
    "vaes",
    "vpclmulqdq",
    "sha512",
    "sm3",
    "sm4",
    "avx512f",
    "avx512dq",
    "avx512ifma",
    "avx512pf",
    "avx512er",
    "avx512cd",
    "avx512bw",
    "avx512vl",
    "avx512vbmi",
    "avx512vbmi2",
    "avx512vnni",
    "avx512bitalg",
    "avx512-vpopcntdq",
    "avx512-4vnniw",
    "avx512-4fmaps",
    "avx512-bf16",
    "avx512-fp16",
    "avx512-vp2intersect",
    "avx10",
    "amx-tile",
    "amx-int8",
    "amx-bf16",
    "amx-fp16",
    "amx-complex",
    "amx-avx512",
    "amx-fp8",
    "amx-movrs",
    "amx-tf32",
    "xfd",
    "apxf",
    "mpx",
    "avx10-128",
    "avx10-256",
    "avx10-512",
    "avx10-vnni-int",
];

pub fn build_args(
    q: &QemuInstall,
    spec: &VmSpec,
    files: &VmFiles,
    tuning: &Tuning,
    title: &str,
) -> Vec<String> {
    let hardware = &spec.hardware;
    let mut args: Vec<String> = Vec::new();
    let mut add = |flag: &str, value: String| args.extend([flag.to_string(), value]);

    add("-name", escape_opt(title));
    let old_pc = files.old_pc.is_some();
    add("-machine", if old_pc { "pc" } else { "q35" }.into());
    add("-accel", tuning.accel.clone());
    // Windows 11 Enterprise starts its own hypervisor for virtualization-
    // based security when the CPU shows VMX. Under WHPX, which has no nested
    // virtualization, the guest then stops with an unrecoverable exception
    // as soon as the installed system starts. XSAVE is hidden too: with it,
    // QEMU logs "failed to get xsave state" and the guest dies the same way
    // on its first start after setup. Every feature that keeps its state
    // through XSAVE goes with it: the guest cannot use them, and a program
    // that tests the AVX2 bit alone would run AVX code and crash.
    let windows = spec.os == GuestOs::Windows11 || files.windows_cpu;
    let cpu = if windows && tuning.accel == "whpx" {
        let mut cpu = format!("{},-vmx,-xsave", tuning.cpu_base);
        for feature in NEEDS_XSAVE {
            cpu.push_str(",-");
            cpu.push_str(feature);
        }
        cpu
    } else {
        tuning.cpu_base.clone()
    };
    add(
        "-cpu",
        match &hardware.cpu_name {
            Some(name) => format!("{cpu},model-id={}", escape_opt(name)),
            None => cpu,
        },
    );
    add("-smp", hardware.cpus.to_string());
    add("-m", format!("{}M", hardware.memory_mib));
    add("-rtc", "base=utc".into());
    if let Some((kernel, initrd, append)) = files.kernel {
        // These are taken whole: QEMU does not split them at commas.
        add("-kernel", kernel.display().to_string());
        if let Some(initrd) = initrd {
            add("-initrd", initrd.display().to_string());
        }
        add(
            "-append",
            match &spec.selftest {
                Some(test) => format!("{append} petribox.selftest={test}"),
                None => append.to_string(),
            },
        );
    } else if tuning.firmware == Firmware::Uefi {
        let code = escape_path(&q.firmware_code());
        add(
            "-drive",
            format!("if=pflash,format=raw,unit=0,readonly=on,file={code}"),
        );
        if let Some(vars) = files.vars {
            add(
                "-drive",
                format!("if=pflash,format=raw,unit=1,file={}", escape_path(vars)),
            );
        }
    }
    // Windows setup has no virtio driver for the user's own Windows, so
    // that disk is on the AHCI controller, for the install and every run.
    if files.disk_first || files.sata_disk || old_pc {
        add(
            "-drive",
            format!(
                "if=none,id=hd0,format=qcow2,discard=unmap,file={}",
                escape_path(files.disk)
            ),
        );
        let device = if old_pc {
            "ide-hd,drive=hd0,bus=ide.0,unit=0"
        } else if files.sata_disk {
            "ide-hd,drive=hd0,bus=ide.5"
        } else {
            "virtio-blk-pci,drive=hd0"
        };
        let boot = if files.disk_first { ",bootindex=0" } else { "" };
        add("-device", format!("{device}{boot}"));
    } else {
        add(
            "-drive",
            format!(
                "if=virtio,format=qcow2,discard=unmap,file={}",
                escape_path(files.disk)
            ),
        );
    }
    if let Some(seed) = files.seed {
        add(
            "-drive",
            format!(
                "if=virtio,format=raw,readonly=on,file={}",
                escape_path(seed)
            ),
        );
    }
    if let Some(export) = files.export {
        add(
            "-drive",
            format!("if=virtio,format=raw,file={}", escape_path(export)),
        );
    }
    for (index, cd) in files.cdroms.iter().enumerate() {
        add(
            "-drive",
            format!(
                // A raw format: a file that QEMU probed as qcow2 could
                // name a backing file on the host for the guest to read.
                "if=none,id=cd{index},media=cdrom,readonly=on,format=raw,file={}",
                escape_path(cd)
            ),
        );
        let boot = if files.disk_first {
            format!(",bootindex={}", index + 1)
        } else {
            String::new()
        };
        // The old PC has four IDE places and the disk takes the first: CDs
        // go on the second channel, then beside the disk.
        let bus = if old_pc {
            match index {
                0 | 1 => format!("ide.1,unit={index}"),
                _ => "ide.0,unit=1".to_string(),
            }
        } else {
            format!("ide.{index}")
        };
        add("-device", format!("ide-cd,drive=cd{index},bus={bus}{boot}"));
    }
    let nic = match files.old_pc {
        Some(SystemKind::WindowsXp) => "rtl8139,netdev=n0",
        Some(_) => "e1000,netdev=n0",
        None => "virtio-net-pci,netdev=n0",
    };
    match spec.network {
        NetworkMode::Internet => {
            add(
                "-netdev",
                format!(
                    "stream,id=n0,server=on,addr.type=unix,addr.path={}",
                    escape_path(files.net_sock)
                ),
            );
            add("-device", nic.into());
        }
        NetworkMode::Host => {
            add("-netdev", "user,id=n0".into());
            add("-device", nic.into());
        }
        NetworkMode::None => add("-nic", "none".into()),
    }
    let (width, height) = hardware.display;
    let display = match files.old_pc {
        // XP has a driver for this card; the guest picks its own size.
        Some(SystemKind::WindowsXp) => "cirrus-vga".to_string(),
        // Windows 7 drives the standard VGA card through its VESA modes and
        // picks its own size; the sandbox's size is only offered to it.
        Some(_) => format!("VGA,xres={width},yres={height}"),
        None => format!("{},xres={width},yres={height}", tuning.display_device),
    };
    add("-device", display);
    add(
        "-display",
        if spec.headless || files.vnc_sock.is_some() {
            "none"
        } else {
            "sdl"
        }
        .into(),
    );
    if let Some(vnc) = files.vnc_sock {
        add("-vnc", format!("unix:{}", escape_path(vnc)));
    }
    add(
        "-device",
        if old_pc {
            "piix3-usb-uhci"
        } else {
            "qemu-xhci"
        }
        .into(),
    );
    add("-device", "usb-tablet".into());
    if let Some(stick) = files.setup_stick {
        add(
            "-drive",
            format!(
                "if=none,id=stick,format=raw,readonly=on,file={}",
                escape_path(stick)
            ),
        );
        add("-device", "usb-storage,drive=stick,removable=on".into());
    }
    // The socket is there either way: the supervisor connects to it. An old
    // PC has no agent and no device for it.
    if !old_pc {
        add("-device", "virtio-serial-pci".into());
    }
    add(
        "-chardev",
        format!(
            "socket,id=agent0,path={},server=on,wait=off",
            escape_path(files.agent_sock)
        ),
    );
    if !old_pc {
        add(
            "-device",
            "virtserialport,chardev=agent0,name=petribox.agent".into(),
        );
    }
    add(
        "-qmp",
        format!("unix:{},server=on,wait=off", escape_path(files.qmp_sock)),
    );
    add("-serial", format!("file:{}", escape_path(files.serial_log)));

    if files.no_reboot {
        args.push("-no-reboot".to_string());
    }
    if files.no_shutdown {
        args.push("-no-shutdown".to_string());
    }

    // `-nodefaults` takes no value. It goes right after the name.
    args.insert(2, "-nodefaults".to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use petribox_core::spec::{Hardware, NetworkMode, SystemKind, VmSpec};
    use std::path::Path;

    fn spec() -> VmSpec {
        petribox_core::config::resolve("ubuntu", &Default::default(), 16).unwrap()
    }

    fn q() -> QemuInstall {
        QemuInstall {
            dir: "Q".into(),
            version: (11, 1, 0),
        }
    }

    fn tuning() -> Tuning {
        Tuning {
            accel: "whpx".into(),
            cpu_base: "host".into(),
            firmware: Firmware::Uefi,
            display_device: "virtio-vga".into(),
        }
    }

    fn files() -> VmFiles<'static> {
        VmFiles {
            disk: Path::new("R/disk.qcow2"),
            seed: None,
            vars: Some(Path::new("R/vars.fd")),
            qmp_sock: Path::new("R/qmp.sock"),
            agent_sock: Path::new("R/agent.sock"),
            net_sock: Path::new("R/net.sock"),
            vnc_sock: None,
            serial_log: Path::new("R/serial.log"),
            export: None,
            kernel: None,
            cdroms: &[],
            setup_stick: None,
            no_reboot: false,
            no_shutdown: false,
            windows_cpu: false,
            sata_disk: false,
            old_pc: None,
            disk_first: false,
        }
    }

    const APPEND: &str = "root=LABEL=cloudimg-rootfs ro quiet console=ttyS0";

    #[test]
    fn direct_kernel_boot_skips_firmware() {
        let kernel = (
            Path::new("K/vmlinuz"),
            Some(Path::new("K/initrd.img")),
            APPEND,
        );
        let f = VmFiles {
            kernel: Some(kernel),
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(has(&a, "-kernel", "K/vmlinuz") && has(&a, "-initrd", "K/initrd.img"));
        assert!(has(&a, "-append", APPEND));
        assert!(!a.iter().any(|x| x.contains("pflash")));
    }

    #[test]
    fn a_kernel_without_a_ramdisk_gets_no_initrd() {
        let append = "root=/dev/vda1 ro quiet";
        let f = VmFiles {
            kernel: Some((Path::new("K/vmlinuz"), None, append)),
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(has(&a, "-kernel", "K/vmlinuz") && has(&a, "-append", append));
        assert!(!a.iter().any(|x| x == "-initrd"));
    }

    /// A kernel started without a ramdisk finds its root as `/dev/vda1`, so
    /// the system disk must stay the first virtio disk.
    #[test]
    fn the_system_disk_is_the_first_virtio_disk() {
        let f = VmFiles {
            kernel: Some((Path::new("K/vmlinuz"), None, "root=/dev/vda1")),
            seed: Some(Path::new("R/seed.img")),
            export: Some(Path::new("R/export.img")),
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        let first = a.iter().find(|x| x.starts_with("if=virtio,")).unwrap();
        assert!(first.ends_with("file=R/disk.qcow2"), "{first}");
    }

    #[test]
    fn the_export_disk_is_writable() {
        let f = VmFiles {
            export: Some(Path::new("R/export.img")),
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(has(&a, "-drive", "if=virtio,format=raw,file=R/export.img"));
        let plain = build_args(&q(), &spec(), &files(), &tuning(), "t");
        assert!(!plain.iter().any(|x| x.contains("export")));
        assert!(!plain.iter().any(|x| x == "-kernel" || x == "-append"));
    }

    #[test]
    fn a_guest_reboot_can_end_qemu() {
        let f = VmFiles {
            no_reboot: true,
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(a.iter().any(|x| x == "-no-reboot"));
        let plain = build_args(&q(), &spec(), &files(), &tuning(), "t");
        assert!(!plain.iter().any(|x| x == "-no-reboot"));
    }

    #[test]
    fn a_cd_image_is_never_probed_for_its_format() {
        let iso = Path::new("C:/isos/my.iso");
        let cds = [iso, iso];
        let f = VmFiles {
            cdroms: &cds,
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        let drives: Vec<_> = a.iter().filter(|x| x.contains("media=cdrom")).collect();
        assert_eq!(drives.len(), 2, "{a:?}");
        for drive in drives {
            assert!(drive.contains(",format=raw,"), "{drive}");
        }
    }

    #[test]
    fn your_own_windows_gets_a_disk_its_setup_can_see() {
        let own = VmFiles {
            windows_cpu: true,
            sata_disk: true,
            ..files()
        };
        let a = build_args(&q(), &spec(), &own, &tuning(), "t");
        let disk = escape_path(files().disk);
        assert!(
            has(
                &a,
                "-drive",
                &format!("if=none,id=hd0,format=qcow2,discard=unmap,file={disk}")
            ),
            "{a:?}"
        );
        assert!(has(&a, "-device", "ide-hd,drive=hd0,bus=ide.5"), "{a:?}");
        let install = VmFiles {
            disk_first: true,
            ..own
        };
        let a = build_args(&q(), &spec(), &install, &tuning(), "t");
        assert!(
            has(&a, "-device", "ide-hd,drive=hd0,bus=ide.5,bootindex=0"),
            "{a:?}"
        );
        assert!(
            !a.iter().any(|x| x.contains("virtio-blk-pci,drive=hd0")),
            "{a:?}"
        );
    }

    /// Windows XP has no driver for AHCI, virtio, xHCI or the newer
    /// network cards, and stops at a blue screen without a disk it can see.
    #[test]
    fn windows_xp_gets_a_pc_it_has_drivers_for() {
        let iso = [Path::new("D/xp.iso")];
        let f = VmFiles {
            windows_cpu: true,
            old_pc: Some(SystemKind::WindowsXp),
            disk_first: true,
            vars: None,
            cdroms: &iso,
            ..files()
        };
        let bios = Tuning {
            firmware: Firmware::Bios,
            ..tuning()
        };
        let a = build_args(&q(), &spec(), &f, &bios, "t");
        assert!(has(&a, "-machine", "pc"), "{a:?}");
        assert!(
            has(
                &a,
                "-device",
                "ide-hd,drive=hd0,bus=ide.0,unit=0,bootindex=0"
            ),
            "{a:?}"
        );
        assert!(
            has(
                &a,
                "-device",
                "ide-cd,drive=cd0,bus=ide.1,unit=0,bootindex=1"
            ),
            "{a:?}"
        );
        assert!(has(&a, "-device", "rtl8139,netdev=n0"), "{a:?}");
        assert!(has(&a, "-device", "cirrus-vga"), "{a:?}");
        assert!(has(&a, "-device", "piix3-usb-uhci"), "{a:?}");
        assert!(has(&a, "-device", "usb-tablet"), "{a:?}");
        // No device XP would ask a driver for.
        for x in &a {
            assert!(!x.contains("virtio") && !x.contains("xhci"), "{x}");
        }
        // The guest port's socket is still there for the supervisor.
        assert!(
            a.iter().any(|x| x.starts_with("socket,id=agent0,")),
            "{a:?}"
        );
    }

    /// Windows 7 has drivers for an Intel e1000 card and a standard VGA
    /// display, but none for the RTL8139 or for xHCI USB.
    #[test]
    fn windows_7_gets_its_own_network_card_and_display() {
        let f = VmFiles {
            windows_cpu: true,
            old_pc: Some(SystemKind::Windows7),
            vars: None,
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(has(&a, "-machine", "pc"), "{a:?}");
        assert!(
            has(&a, "-device", "ide-hd,drive=hd0,bus=ide.0,unit=0"),
            "{a:?}"
        );
        assert!(has(&a, "-device", "e1000,netdev=n0"), "{a:?}");
        assert!(has(&a, "-device", "VGA,xres=1920,yres=1080"), "{a:?}");
        assert!(has(&a, "-device", "piix3-usb-uhci"), "{a:?}");
        for x in &a {
            assert!(!x.contains("virtio") && !x.contains("xhci"), "{x}");
        }
    }

    #[test]
    fn an_old_pc_fits_three_cds_beside_its_disk() {
        let cds = [
            Path::new("D/a.iso"),
            Path::new("D/b.iso"),
            Path::new("D/c.iso"),
        ];
        let f = VmFiles {
            old_pc: Some(SystemKind::WindowsXp),
            cdroms: &cds,
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(
            has(&a, "-device", "ide-cd,drive=cd0,bus=ide.1,unit=0"),
            "{a:?}"
        );
        assert!(
            has(&a, "-device", "ide-cd,drive=cd1,bus=ide.1,unit=1"),
            "{a:?}"
        );
        assert!(
            has(&a, "-device", "ide-cd,drive=cd2,bus=ide.0,unit=1"),
            "{a:?}"
        );
    }

    #[test]
    fn an_install_waits_at_a_power_off() {
        let f = VmFiles {
            no_shutdown: true,
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(a.iter().any(|x| x == "-no-shutdown"), "{a:?}");
        let plain = build_args(&q(), &spec(), &files(), &tuning(), "t");
        assert!(!plain.iter().any(|x| x == "-no-shutdown"), "{plain:?}");
    }

    #[test]
    fn an_install_boots_the_disk_before_the_cd() {
        let iso = Path::new("C:/isos/my.iso");
        let cds = [iso];
        let f = VmFiles {
            cdroms: &cds,
            disk_first: true,
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        let disk = escape_path(files().disk);
        assert!(
            has(
                &a,
                "-drive",
                &format!("if=none,id=hd0,format=qcow2,discard=unmap,file={disk}")
            ),
            "{a:?}"
        );
        assert!(
            has(&a, "-device", "virtio-blk-pci,drive=hd0,bootindex=0"),
            "{a:?}"
        );
        assert!(
            has(&a, "-device", "ide-cd,drive=cd0,bus=ide.0,bootindex=1"),
            "{a:?}"
        );
        // Without it, nothing changes for the Windows 11 build.
        let plain = build_args(
            &q(),
            &spec(),
            &VmFiles {
                cdroms: &cds,
                ..files()
            },
            &tuning(),
            "t",
        );
        assert!(
            has(&plain, "-device", "ide-cd,drive=cd0,bus=ide.0"),
            "{plain:?}"
        );
        assert!(!plain.iter().any(|x| x.contains("bootindex")), "{plain:?}");
    }

    /// A Windows that Petribox installed has the virtio disk driver.
    #[test]
    fn the_windows_cpu_alone_keeps_the_virtio_disk() {
        let f = VmFiles {
            windows_cpu: true,
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(
            a.iter().any(|x| x.starts_with("if=virtio,format=qcow2")),
            "{a:?}"
        );
        assert!(!a.iter().any(|x| x.contains("ide-hd")), "{a:?}");
        assert!(
            has(&a, "-cpu", &format!("host,-vmx,-xsave,{}", hidden())),
            "{a:?}"
        );
    }

    /// Without XSAVE the guest cannot use AVX, so the CPU must not offer
    /// it: programs that test only the AVX2 bit, such as the Inno Setup
    /// loader, run AVX code and crash ("Runtime error 255").
    #[test]
    fn a_cpu_without_xsave_offers_no_avx() {
        let windows = petribox_core::config::resolve("windows11", &Default::default(), 16).unwrap();
        let a = build_args(&q(), &windows, &files(), &tuning(), "t");
        let at = a.iter().position(|x| x == "-cpu").unwrap();
        let hidden: Vec<&str> = a[at + 1]
            .split(',')
            .filter_map(|f| f.strip_prefix('-'))
            .collect();
        for needs_xsave in [
            "xsave",
            "avx",
            "avx2",
            "fma",
            "f16c",
            "avx512f",
            "avx512bw",
            "avx512vl",
            "avx-vnni",
            "vaes",
            "vpclmulqdq",
            "amx-tile",
            "avx10",
            "avx10-512",
            "apxf",
            "mpx",
        ] {
            assert!(hidden.contains(&needs_xsave), "{needs_xsave}: {a:?}");
        }
    }

    #[test]
    fn a_windows_kind_hides_vmx_and_xsave() {
        let custom = petribox_core::config::resolve("custom", &Default::default(), 16).unwrap();
        assert!(has(&args(&custom, &tuning()), "-cpu", "host"));
        let f = VmFiles {
            windows_cpu: true,
            ..files()
        };
        let a = build_args(&q(), &custom, &f, &tuning(), "t");
        assert!(
            has(&a, "-cpu", &format!("host,-vmx,-xsave,{}", hidden())),
            "{a:?}"
        );
    }

    #[test]
    fn windows_under_whpx_gets_no_vmx() {
        let windows = petribox_core::config::resolve("windows11", &Default::default(), 16).unwrap();
        let a = build_args(&q(), &windows, &files(), &tuning(), "t");
        assert!(
            has(&a, "-cpu", &format!("host,-vmx,-xsave,{}", hidden())),
            "{a:?}"
        );
        let mut named = windows.clone();
        named.hardware.cpu_name = Some("Test CPU".into());
        let a = build_args(&q(), &named, &files(), &tuning(), "t");
        assert!(
            has(
                &a,
                "-cpu",
                &format!("host,-vmx,-xsave,{},model-id=Test CPU", hidden())
            ),
            "{a:?}"
        );
        // Ubuntu never starts a hypervisor, and another accelerator is left alone.
        assert!(has(&args(&spec(), &tuning()), "-cpu", "host"));
        let tcg = Tuning {
            accel: "tcg".into(),
            cpu_base: "max".into(),
            ..tuning()
        };
        let a = build_args(&q(), &windows, &files(), &tcg, "t");
        assert!(has(&a, "-cpu", "max"), "{a:?}");
    }

    #[test]
    fn windows_setup_gets_its_cds_and_a_usb_stick() {
        let cds = [Path::new("D/win11.iso"), Path::new("D/virtio-win.iso")];
        let f = VmFiles {
            cdroms: &cds,
            setup_stick: Some(Path::new("R/setup.img")),
            ..files()
        };
        let a = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(has(
            &a,
            "-drive",
            "if=none,id=cd0,media=cdrom,readonly=on,format=raw,file=D/win11.iso"
        ));
        assert!(has(&a, "-device", "ide-cd,drive=cd0,bus=ide.0"));
        assert!(has(
            &a,
            "-drive",
            "if=none,id=cd1,media=cdrom,readonly=on,format=raw,file=D/virtio-win.iso"
        ));
        assert!(has(&a, "-device", "ide-cd,drive=cd1,bus=ide.1"));
        assert!(has(
            &a,
            "-drive",
            "if=none,id=stick,format=raw,readonly=on,file=R/setup.img"
        ));
        assert!(has(&a, "-device", "usb-storage,drive=stick,removable=on"));
        // The stick sits on the USB controller, so that comes first.
        let xhci = a.iter().position(|x| x == "qemu-xhci").unwrap();
        let stick = a.iter().position(|x| x.starts_with("usb-storage")).unwrap();
        assert!(xhci < stick);
        let plain = build_args(&q(), &spec(), &files(), &tuning(), "t");
        assert!(
            !plain
                .iter()
                .any(|x| x.contains("cdrom") || x.contains("usb-storage"))
        );
    }

    fn args(spec: &VmSpec, t: &Tuning) -> Vec<String> {
        build_args(&q(), spec, &files(), t, "petribox ubuntu 3fa9c2d1")
    }

    /// QEMU refuses to start on a CPU feature it does not know, so every
    /// hidden name must be one it lists. Needs QEMU: set PETRIBOX_QEMU_DIR.
    #[test]
    #[ignore = "runs QEMU from PETRIBOX_QEMU_DIR"]
    fn qemu_knows_every_hidden_feature() {
        let dir = std::env::var_os("PETRIBOX_QEMU_DIR").expect("PETRIBOX_QEMU_DIR");
        let exe = std::path::Path::new(&dir).join("qemu-system-x86_64.exe");
        let out = std::process::Command::new(exe)
            .args(["-cpu", "help"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let flags = text
            .split("Recognized CPUID flags:")
            .nth(1)
            .expect("flag list");
        let known: Vec<&str> = flags.split_whitespace().collect();
        for feature in NEEDS_XSAVE {
            assert!(known.contains(feature), "QEMU does not know {feature}");
        }
    }

    /// The features a Windows CPU under WHPX hides after VMX and XSAVE.
    fn hidden() -> String {
        let flags: Vec<String> = NEEDS_XSAVE.iter().map(|f| format!("-{f}")).collect();
        flags.join(",")
    }

    fn has(a: &[String], flag: &str, value: &str) -> bool {
        a.windows(2).any(|w| w[0] == flag && w[1] == value)
    }

    #[test]
    fn default_matches_the_reference() {
        let a = args(&spec(), &tuning());
        let code = q().firmware_code().display().to_string();
        let reference = [
            "-name",
            "petribox ubuntu 3fa9c2d1",
            "-nodefaults",
            "-machine",
            "q35",
            "-accel",
            "whpx",
            "-cpu",
            "host",
            "-smp",
            "4",
            "-m",
            "4096M",
            "-rtc",
            "base=utc",
            "-drive",
            &format!("if=pflash,format=raw,unit=0,readonly=on,file={code}"),
            "-drive",
            "if=pflash,format=raw,unit=1,file=R/vars.fd",
            "-drive",
            "if=virtio,format=qcow2,discard=unmap,file=R/disk.qcow2",
            "-netdev",
            "stream,id=n0,server=on,addr.type=unix,addr.path=R/net.sock",
            "-device",
            "virtio-net-pci,netdev=n0",
            "-device",
            "virtio-vga,xres=1920,yres=1080",
            "-display",
            "sdl",
            "-device",
            "qemu-xhci",
            "-device",
            "usb-tablet",
            "-device",
            "virtio-serial-pci",
            "-chardev",
            "socket,id=agent0,path=R/agent.sock,server=on,wait=off",
            "-device",
            "virtserialport,chardev=agent0,name=petribox.agent",
            "-qmp",
            "unix:R/qmp.sock,server=on,wait=off",
            "-serial",
            "file:R/serial.log",
        ];
        assert_eq!(a.len(), 43);
        assert_eq!(a, reference);
    }

    #[test]
    fn internet_mode_uses_a_stream_socket() {
        let a = args(&spec(), &tuning());
        assert!(
            has(
                &a,
                "-netdev",
                "stream,id=n0,server=on,addr.type=unix,addr.path=R/net.sock"
            ),
            "{a:?}"
        );
        assert!(has(&a, "-device", "virtio-net-pci,netdev=n0"));
        assert!(
            !a.iter().any(|x| x.starts_with("user")),
            "never QEMU's own network"
        );
    }

    #[test]
    fn host_mode_uses_qemus_user_network() {
        let s = VmSpec {
            network: NetworkMode::Host,
            ..spec()
        };
        let a = args(&s, &tuning());
        assert!(has(&a, "-netdev", "user,id=n0") && has(&a, "-device", "virtio-net-pci,netdev=n0"));
        assert!(!a.iter().any(|x| x.contains("net.sock")));
    }

    #[test]
    fn a_selftest_goes_on_the_kernel_line() {
        let s = VmSpec {
            selftest: Some("net:https://example.com/".into()),
            ..spec()
        };
        let f = VmFiles {
            kernel: Some((
                Path::new("R/vmlinuz"),
                Some(Path::new("R/initrd")),
                "root=/dev/vda1 quiet",
            )),
            ..files()
        };
        let a = build_args(&q(), &s, &f, &tuning(), "t");
        assert!(
            has(
                &a,
                "-append",
                "root=/dev/vda1 quiet petribox.selftest=net:https://example.com/"
            ),
            "{a:?}"
        );
        let plain = build_args(&q(), &spec(), &f, &tuning(), "t");
        assert!(has(&plain, "-append", "root=/dev/vda1 quiet"));
    }

    #[test]
    fn every_sandbox_has_a_vnc_socket() {
        let vnc = Path::new("C:/data/run/ab12cd34/vnc.sock");
        let f = VmFiles {
            vnc_sock: Some(vnc),
            ..files()
        };
        for headless in [true, false] {
            let s = VmSpec { headless, ..spec() };
            let a = build_args(&q(), &s, &f, &tuning(), "t");
            assert!(
                has(&a, "-vnc", "unix:C:/data/run/ab12cd34/vnc.sock"),
                "{a:?}"
            );
            assert!(
                has(&a, "-display", "none"),
                "a VNC sandbox opens no second SDL window: {a:?}"
            );
        }
        let without = build_args(&q(), &spec(), &files(), &tuning(), "t");
        assert!(!without.iter().any(|x| x == "-vnc"));
    }

    #[test]
    fn a_usb_tablet_gives_absolute_pointer_positions() {
        let a = build_args(&q(), &spec(), &files(), &tuning(), "t");
        assert!(has(&a, "-device", "qemu-xhci") && has(&a, "-device", "usb-tablet"));
    }

    #[test]
    fn hardware_and_switches() {
        let mut s = spec();
        s.hardware = Hardware {
            cpus: 2,
            memory_mib: 2048,
            cpu_name: Some("Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz".into()),
            display: (1280, 720),
        };
        s.network = NetworkMode::None;
        s.headless = true;
        let a = args(
            &s,
            &Tuning {
                firmware: Firmware::Bios,
                ..tuning()
            },
        );
        assert!(has(
            &a,
            "-cpu",
            "host,model-id=Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"
        ));
        assert!(has(&a, "-smp", "2") && has(&a, "-m", "2048M"));
        assert!(has(&a, "-nic", "none") && has(&a, "-display", "none"));
        assert!(has(&a, "-device", "virtio-vga,xres=1280,yres=720"));
        assert!(
            !a.iter()
                .any(|x| x.contains("pflash") || x.contains("netdev"))
        );
    }

    #[test]
    fn tuning_reaches_the_command_line() {
        let t = Tuning {
            accel: "whpx,kernel-irqchip=off".into(),
            cpu_base: "max".into(),
            firmware: Firmware::Uefi,
            display_device: "virtio-gpu-pci".into(),
        };
        let a = args(&spec(), &t);
        assert!(has(&a, "-accel", "whpx,kernel-irqchip=off") && has(&a, "-cpu", "max"));
        assert!(has(&a, "-device", "virtio-gpu-pci,xres=1920,yres=1080"));
    }

    #[test]
    fn commas_and_spaces_survive() {
        let mut s = spec();
        s.hardware.cpu_name = Some("Fast, Cheap CPU".into());
        let f = VmFiles {
            disk: Path::new("My Files, old/disk.qcow2"),
            seed: Some(Path::new("R/seed.img")),
            ..files()
        };
        let a = build_args(&q(), &s, &f, &tuning(), "one, two");
        assert!(has(&a, "-name", "one,, two"));
        assert!(has(&a, "-cpu", "host,model-id=Fast,, Cheap CPU"));
        assert!(has(
            &a,
            "-drive",
            "if=virtio,format=qcow2,discard=unmap,file=My Files,, old/disk.qcow2"
        ));
        assert!(has(
            &a,
            "-drive",
            "if=virtio,format=raw,readonly=on,file=R/seed.img"
        ));
        let disk = a.iter().position(|x| x.contains("disk.qcow2")).unwrap();
        assert!(
            a[disk + 2].contains("seed.img"),
            "the seed comes right after the main disk"
        );
    }

    #[test]
    fn every_path_is_escaped() {
        let f = VmFiles {
            disk: Path::new("a,b/disk"),
            seed: Some(Path::new("a,b/seed")),
            vars: Some(Path::new("a,b/vars")),
            qmp_sock: Path::new("a,b/qmp"),
            agent_sock: Path::new("a,b/agent"),
            net_sock: Path::new("R/net.sock"),
            vnc_sock: None,
            serial_log: Path::new("a,b/serial"),
            export: Some(Path::new("a,b/export")),
            kernel: None,
            cdroms: &[Path::new("a,b/cd")],
            setup_stick: Some(Path::new("a,b/stick")),
            no_reboot: false,
            no_shutdown: false,
            windows_cpu: false,
            sata_disk: false,
            old_pc: None,
            disk_first: false,
        };
        let install = QemuInstall {
            dir: "q,q".into(),
            version: (11, 1, 0),
        };
        let a = build_args(&install, &spec(), &f, &tuning(), "t");
        for name in [
            "disk", "seed", "vars", "qmp", "agent", "serial", "export", "cd", "stick",
        ] {
            let arg = a.iter().find(|x| x.contains(&format!("/{name}"))).unwrap();
            assert!(arg.contains(&format!("a,,b/{name}")), "{arg}");
        }
        assert!(
            a.iter().any(|x| x.contains("file=q,,q")),
            "the firmware path"
        );
    }

    #[test]
    fn bios_ignores_a_vars_file() {
        let a = args(
            &spec(),
            &Tuning {
                firmware: Firmware::Bios,
                ..tuning()
            },
        );
        assert_eq!(a.len(), 39);
        assert!(!a.iter().any(|x| x.contains("vars.fd")));
    }

    #[test]
    fn no_tcp_anywhere() {
        for a in args(&spec(), &tuning()) {
            for bad in ["tcp", "telnet", "127.0.0.1", "localhost", "hostfwd"] {
                assert!(!a.contains(bad), "{a}");
            }
        }
    }

    #[test]
    fn default_tuning_matches_engine_notes() {
        let notes = include_str!("../../../docs/engine-notes.md");
        let value = |key: &str| {
            let line = notes
                .lines()
                .find_map(|l| l.strip_prefix(&format!("- {key}: ")))
                .unwrap();
            line.split_whitespace().next().unwrap().to_string()
        };
        let t = Tuning::default();
        assert_eq!(
            (t.accel, t.cpu_base, t.display_device),
            (value("accel"), value("cpu_base"), value("display_device"))
        );
        let noted = if value("firmware") == "uefi" {
            Firmware::Uefi
        } else {
            Firmware::Bios
        };
        assert_eq!(t.firmware, noted);
    }

    /// Starts the real program, paused and without acceleration or a window,
    /// with the full command line, and talks to it over its control socket.
    #[test]
    #[ignore = "needs QEMU"]
    fn real_qemu_accepts_the_command_line() {
        use crate::{locate, qmp::QmpClient};
        use petribox_core::os;
        use petribox_core::paths::DataPaths;
        use std::time::Duration;

        let qemu = locate::find(&DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let made = os::quiet_command(&qemu.img())
            .args(["create", "-q", "-f", "qcow2"])
            .arg(at("disk.qcow2"))
            .arg("1G")
            .status()
            .unwrap();
        assert!(made.success());
        std::fs::copy(qemu.firmware_vars_template(), at("vars.fd")).unwrap();
        for name in ["seed.img", "cd0.iso", "cd1.iso", "stick.img"] {
            std::fs::write(at(name), vec![0u8; 1024 * 1024]).unwrap();
        }
        let (disk, seed, vars) = (at("disk.qcow2"), at("seed.img"), at("vars.fd"));
        let (cd0, cd1, stick) = (at("cd0.iso"), at("cd1.iso"), at("stick.img"));
        let cdroms = [cd0.as_path(), cd1.as_path()];
        let (qmp_sock, agent_sock, serial_log) =
            (at("qmp.sock"), at("agent.sock"), at("serial.log"));
        let f = VmFiles {
            disk: &disk,
            seed: Some(&seed),
            vars: Some(&vars),
            qmp_sock: &qmp_sock,
            agent_sock: &agent_sock,
            net_sock: Path::new("R/net.sock"),
            vnc_sock: None,
            serial_log: &serial_log,
            export: None,
            kernel: None,
            cdroms: &cdroms,
            setup_stick: Some(&stick),
            no_reboot: true,
            no_shutdown: false,
            windows_cpu: false,
            sata_disk: false,
            old_pc: None,
            disk_first: false,
        };
        let mut s = spec();
        s.headless = true;
        s.hardware.cpus = 2;
        s.hardware.cpu_name = Some("Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz".into());
        let t = Tuning {
            accel: "tcg".into(),
            cpu_base: "max".into(),
            ..tuning()
        };
        let mut child = os::quiet_command(&qemu.system())
            .args(build_args(&qemu, &s, &f, &t, "petribox test"))
            .arg("-S")
            .stderr(std::fs::File::create(at("qemu.err")).unwrap())
            .spawn()
            .unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let stream = os::connect_retry(&qmp_sock, Duration::from_secs(15)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut c = QmpClient::handshake(stream).unwrap();
            assert_eq!(
                c.execute("query-status", None).unwrap()["status"],
                "prelaunch"
            );
            os::connect_retry(&agent_sock, Duration::from_secs(5)).unwrap();
            c.execute("quit", None).unwrap();
        }));
        let _ = child.kill();
        let _ = child.wait();
        let said = std::fs::read_to_string(at("qemu.err")).unwrap_or_default();
        assert!(
            outcome.is_ok() && said.trim().is_empty(),
            "QEMU said: {said}"
        );
    }
}

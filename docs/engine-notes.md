# Engine notes

QEMU 11.1.0, installer qemu-w64-setup-20260811.exe, checked 2026-12-07 on Windows 11.

## Chosen flags

- accel: whpx
- cpu_base: host
- firmware: uefi (the other firmware is timed again in Task 14)
- display_device: virtio-vga (revisited in Task 14)

## Checks

- CPU name reaches the guest: pass. With `-cpu host,model-id=Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz` the guest kernel logs `smpboot: CPU0: <host vendor> Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz` and `smp: Brought up 1 node, 4 CPUs`. The model name is the requested one. The CPU vendor id stays the host's, so when the host CPU is from another vendor the kernel puts that vendor's name in front.
- Unix domain sockets for QMP and the guest port: pass. QEMU creates both sockets, and the QMP client connects, pauses, resumes and ends it.
- Seconds to login prompt on the serial port, stock cloud image, first boot, 4 CPUs, 4096 MB: UEFI 20.9 and 37.3, BIOS 21.9 and 21.0. Most of it is the image's first-boot setup, so the two firmwares are not told apart here. Without a network card both take 136 s, because the stock image waits 120 s for a network.
- `-netdev user` can block host loopback: no. Its options are `restrict`, `hostfwd` and `guestfwd`, and `restrict=on` cuts all traffic.
- Pause and resume: pass under the Windows hypervisor and under software emulation
- Display types in this build: none, gtk, sdl, egl-headless, curses, spice-app, dbus
- The installer runs without administrator rights when started with the environment variable `__COMPAT_LAYER=RunAsInvoker` and the arguments `/S /D=<folder>`. It takes 30 s and 1207 MB on disk.

## The Ubuntu image

- Packages are removed in `runcmd`, not in `bootcmd`. cloud-init runs `bootcmd` early in the boot, before the system's services may start. The first build removed packages there, and the removal script of `packagekit` asked systemd to restart a service. That request waits until the boot has gone on, and the boot waits for `bootcmd`, so the build stood still until its 45 minute limit. `runcmd` runs when the system is up, after cloud-init has installed the desktop.
- Removing after installing is safe for this list. Checked against the 26.04 package lists on 2026-12-07: all 9 installed names and all 16 removed names exist, and none of the removed packages is a hard dependency of the desktop set, directly or through other packages (670 packages).
- `needrestart` is on the removal list. It restarts services after package work, which a throwaway system has no use for.
- The build on the test PC, with the download already there: 4 min 23 s. The image is 2.7 GB on disk (budget 5 GB) and the idle desktop uses 713 MB of memory (budget 1024 MB). The download is 845 MB.
- A build that fails keeps the guest's console output in `images/ubuntu/last-build.log`. The last lines say where it stopped.
- A second removal list takes the server tools a desktop test machine does not use: manual pages, `command-not-found`, the tracing tools (`bpftrace`, `bpfcc-tools`, `linux-perf`), `rsyslog`, the SSH server, `git`, `vim`, the AWS libraries and a few more. apt pulls other packages along with them, so the list runs only after a dry run shows that nothing on a protected list (kernel, boot loader, systemd, the desktop, `sudo`) goes too. A trial on a copy removed 92 packages and 535 MB; the desktop, Files, Terminal and the network still worked. Kernel headers stay: removing them takes the running kernel's packages along, and the first trial hung on that question.
- Ready is reported once `gnome-shell` owns a picture buffer on the virtual graphics card (`/sys/kernel/debug/dri/*/framebuffer`). The session starts the ready script 1 to 2 s before the first desktop frame; before this wait, a screenshot taken on the ready line still showed the firmware's 1280x800 picture. The card's number differs between firmwares, so the path has a wildcard. The wait gives up after 10 s.
- With both changes the image is 2.1 GB on disk and the idle desktop uses 687 MB. The build took 6 min 33 s with the download.

## The Windows hypervisor

- QEMU's `-accel whpx` works when Windows runs on its hypervisor. On the test PC the optional feature "Windows Hypervisor Platform" reads as off and "Virtual Machine Platform" is on, and the accelerator works. So the state of that one feature does not decide it. `vsb setup` starts a paused machine for 3 seconds and takes that as the answer.
- The check must use a real machine type. `-accel whpx -machine none` stops with an internal error on every host.
- QEMU prints `warning: Ignoring request for interrupt vector 0` once at each start under this accelerator. It is harmless.
- A paused machine with the default flags is up, with both sockets open, about 0.4 s after QEMU starts.

# Engine notes

QEMU 11.1.0, installer qemu-w64-setup-20260811.exe, checked 2026-12-07 on Windows 11.

## Chosen flags

The Windows Hypervisor Platform feature was still off when this was written. These are the first candidates. The probe after the restart confirms or replaces them.

- accel: whpx (not yet confirmed)
- cpu_base: host (not yet confirmed)
- firmware: uefi (not yet confirmed)
- display_device: virtio-vga (revisited in Task 14)

## Checks

- CPU name reaches the guest: not yet run, needs the Windows Hypervisor Platform feature
- Unix domain sockets for QMP and the guest port: pass. QEMU creates both sockets, and the QMP client connects, pauses, resumes and ends it. Run under software emulation (`-accel tcg`).
- Seconds to login prompt, stock cloud image: not yet run
- `-netdev user` can block host loopback: no. Its options are `restrict`, `hostfwd` and `guestfwd`, and `restrict=on` cuts all traffic.
- Pause and resume: pass under software emulation, not yet run under the Windows hypervisor
- Display types in this build: none, gtk, sdl, egl-headless, curses, spice-app, dbus
- The installer runs without administrator rights when started with the environment variable `__COMPAT_LAYER=RunAsInvoker` and the arguments `/S /D=<folder>`. It takes 30 s and 1207 MB on disk.

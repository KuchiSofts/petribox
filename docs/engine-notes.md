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

## The Windows hypervisor

- QEMU's `-accel whpx` works when Windows runs on its hypervisor. On the test PC the optional feature "Windows Hypervisor Platform" reads as off and "Virtual Machine Platform" is on, and the accelerator works. So the state of that one feature does not decide it. `vsb setup` starts a paused machine for 3 seconds and takes that as the answer.
- The check must use a real machine type. `-accel whpx -machine none` stops with an internal error on every host.
- QEMU prints `warning: Ignoring request for interrupt vector 0` once at each start under this accelerator. It is harmless.
- A paused machine with the default flags is up, with both sockets open, about 0.4 s after QEMU starts.

# Measurements

Numbers from the step 1 acceptance runs. Start time is the `start_ms` that `vsb run ubuntu --detach --json` reports: from the start of the supervisor process to the guest's ready line, which the guest sends once the desktop of the `tester` session is on screen. Each row is `cargo xtask bench-start --runs 10` (one start thrown away first, then ten starts with a window and the default hardware).

## Setup

- QEMU 11.1.0 under the Windows hypervisor (`-accel whpx`)
- Ubuntu 26.04 cloud image, built by `vsb image build ubuntu`
- Default hardware: 4 CPUs, 4096 MiB, 1920x1080, networking on

## Start time

| Boot path | Display device | Median | Minimum | Maximum | 10 s target |
|---|---|---|---|---|---|
| UEFI firmware, GRUB | virtio-vga | 20.9 s | 17.9 s | 24.5 s | missed |

## Display device and firmware

Time from QEMU's start to the ready line, without a window, three starts each, measured with a test script that runs QEMU directly. A compile ran on the same PC during some of these starts, so single high values are noise.

| Firmware | Display device | Ready after |
|---|---|---|
| BIOS | virtio-vga | 16.8 s, 16.9 s, 17.1 s |
| BIOS | VGA | 15.8 s, 17.1 s, 27.0 s |
| BIOS | bochs-display | no ready line within 20 s in all three |
| UEFI | virtio-vga | 18.8 s, 23.1 s, one with no ready line within 20 s |

virtio-vga stays: VGA is no faster, and bochs-display never reported ready. The BIOS path is 2 to 4 s faster than UEFI. Booting the kernel directly skips both, so the firmware setting stays at UEFI for the image build.

## Image

| Image | Size on disk | Memory in use when idle | Budget (5 GB, 1 GB) |
|---|---|---|---|
| First build | 2.7 GB | 713 MB | met |
| With the second removal list | 2.1 GB | 687 MB | met |

The image build took 6 min 33 s, including the 845 MB download.

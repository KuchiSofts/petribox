# Measurements

Numbers from the step 1 acceptance runs. Start time is the `start_ms` that `petri run ubuntu --detach --json` reports: from the start of the supervisor process to the guest's ready line, which the guest sends once the desktop of the `tester` session is on screen. Each row is `cargo xtask bench-start --runs 10` (one start thrown away first, then ten starts with a window and the default hardware).

## Setup

- QEMU 11.1.0 under the Windows hypervisor (`-accel whpx`)
- Ubuntu 26.04 cloud image, built by `petri image build ubuntu`
- Default hardware: 4 CPUs, 4096 MiB, 1920x1080, networking on

## Start time

| Boot path | Display device | Median | Minimum | Maximum | 10 s target |
|---|---|---|---|---|---|
| UEFI firmware, GRUB | virtio-vga | 20.9 s | 17.9 s | 24.5 s | missed |
| Kernel started directly by QEMU | virtio-vga | 16.1 s | 14.8 s | 82.3 s (see below) | missed |

Without its one slow run, the direct start series lies between 14.8 s and 18.0 s. The slow run took 82.3 s; what it waited for is described under "Slow starts" below.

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
| With the kernel kept beside the disk (17 MB kernel, 43 MB ramdisk) | 2.1 GB | 685 MB | met |

The image build took 6 min 33 s, including the 845 MB download. With the kernel copied out and the measuring boot started directly, it took 5 min 33 s with the download already there.

## Slow starts

One start in the direct series took 82.3 s. Its run folder was gone before its logs could be read. Fifteen more starts with their logs kept took between 13.7 s and 17.6 s (median 15.0 s), and none was slow. The cause is not known yet.

In the fastest of those fifteen (13.7 s), QEMU was up and connected 1.35 s after the supervisor started, and the remaining 12.3 s were the guest starting Linux and the desktop.

One image build failed 20 s in with "timed out: waiting for QEMU to answer": QEMU accepted the control connection but did not greet within 5 s at the first boot. The same build run again straight after worked. The cause is not known yet.

## Guest network

Measured on 2026-12-07 with the `internet` mode, Petribox's own network.

| What | Result | Goal |
|------|--------|------|
| 100 MB download in the guest (four 25 MB files from speed.cloudflare.com) | 34.7 MB/s on average | at least 20 MB/s |
| The same 25 MB file on the host itself | 111.7 MB/s | for comparison |
| Image build, which installs the desktop packages with apt over this network | worked, 2.1 GB image, 694 MB idle | works |

Cloudflare's test service refuses a single 100 MB request (HTTP 403), so the download is measured in four parts. A 100 MB file from Hetzner's test servers came at 17 MB/s on the host itself, which is the limit of that route, not of Petribox.

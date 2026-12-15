# Measurements

Numbers from the step 1 acceptance runs. Start time is the `start_ms` that `petri run ubuntu --detach --json` reports: from the start of the supervisor process to the guest's ready line, which the guest sends once the desktop of the `tester` session is on screen. Each row is `cargo xtask bench-start --runs 10` (one start thrown away first, then ten starts with a window and the default hardware). With `--headless` the starts open no window.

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

## Start without a ramdisk

Measured on 2026-12-14 with `cargo xtask bench-start --runs 10` on the same PC, one image before and one after the change.

| Image | Median | Minimum | Maximum |
|---|---|---|---|
| Kernel started with its ramdisk | 12.7 s | 12.4 s | 12.7 s |
| Kernel started without a ramdisk, root on `/dev/vda1` | 10.2 s | 9.9 s | 10.5 s |

The Ubuntu kernel has the disk, ext4 and virtio drivers built in, so it can mount the root disk on its own. Leaving out the ramdisk saves about 2.5 s. In a guest started this way, no unit failed and `systemd-analyze` reported 1.4 s for the kernel and 3.3 s for user space. Images built before this change name their ramdisk in the manifest and still start with it.

Starting from a saved snapshot was tried as well. QEMU 11.1 under the Windows hypervisor refuses to save one ("State blocked due to missing dirty memory tracking support"), so that path is closed for now.

## Windows 11: the agent without PowerShell

Measured on 2026-12-15 with `petri run` on a kept Windows 11 sandbox (`persist = true`), before and after its agent was swapped for the new one.

| Agent started by | Start times |
|---|---|
| A Windows PowerShell loop (`start.ps1`) | 22.6 s (first start), 18.4 s |
| The sign-in task directly | 11.7 s, 12.0 s, 11.6 s, 11.7 s |

Inside the guest, the PowerShell process existed 6.4 s after boot, but its script began only about 14 s after boot: Windows PowerShell is slow to start while the desktop signs in. The agent now has no window and starts again on its own, so the sign-in task runs it directly. A new image is needed to get this.

The first start of the kept sandbox took 4 s longer than the later ones, so Windows does some work once on the first start after the image is made. A throwaway sandbox starts from the image every time.

Throwaway sandboxes, measured on 2026-12-15 on two Windows 11 images built from the same ISO, one before this change and one after, five starts each taken in turns:

| Image | Start times | Median |
|---|---|---|
| Before (agent through PowerShell) | 23.8, 22.2, 22.5, 22.5, 23.0 s | 22.5 s |
| After (agent started directly) | 12.7, 12.6, 12.2, 12.7, 13.4 s | 12.7 s |

## Tried and dropped

Measured on 2026-12-15, starts of the two variants taken in turns in one session:

| Change | Default | With the change |
|---|---|---|
| Ubuntu with 8 or 2 CPUs instead of 4 (6 starts each) | 9.2 s median with 4 | 9.5 s with 8, 10.5 s with 2 |
| Disk writes not flushed (`cache=unsafe`), Ubuntu, 5 starts each | 9.4 s median | 9.5 s |
| Disk writes not flushed (`cache=unsafe`), Windows 11, 4 starts each | 23.7 s median | 23.6 s |

Four CPUs stay the default, and the disk cache stays as it is.


Measured on 2026-12-14 with `cargo xtask bench-start --runs 10 --headless`, one image before and one after each change.

| Change | Median | Minimum | Maximum |
|---|---|---|---|
| None (image without a ramdisk) | 12.9 s | 12.6 s | 13.4 s |
| `/boot` and `/boot/efi` mounted on first use, and the phone, camera, online accounts, modem and smart card services masked | 13.8 s | 12.9 s | 14.0 s |

Together the two changes do not help, and they were not measured one at a time. The guest's log suggests why: `/boot` is mounted during the start anyway, because the `/boot/efi` automount inside it needs it, and systemd-logind opens `/boot/efi` 6.5 s in. GNOME still asks for the masked services over D-Bus and gets an error for each.

The 12.9 s here and the 10.2 s above are the same image measured in two different sessions. A window cannot change the time: it opens only after the start time is taken, and QEMU gets the same arguments either way. Compare numbers only within one session.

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

## Sandbox window

Measured on 2026-12-07 with Ubuntu 26.04 in the app's own window, 1920x1080 guest screen, 100% Windows scaling.

| What | Result | Goal |
|------|--------|------|
| App window CPU with the guest at rest, over 10 s | 0 ms (owner window and a second viewer window) | no CPU when nothing changes |
| App window memory | 121 MB (owner), 111 MB (viewer) | small |
| Picker window CPU at rest, over 10 s | 0 ms, 86 MB | no CPU when nothing changes |
| Frames a second the window shows, a guest window dragged in circles | 18.8 to 21.4 | 30 |
| Frames a second QEMU sends for scrolling terminal text, read with the bare protocol client | 16.5 | for comparison |
| Close (throwaway) to app, QEMU and run folder gone | 0.5 s | everything gone |

The guest draws its desktop in software, with no GPU, and its CPU reaches 66% while a window is dragged. QEMU sends about 20 frames a second in that case, and the window shows each of them: the bare protocol client and the window measure the same rate. The 30 frames a second goal is not met, and the limit is in the guest. Asking QEMU's next frame as soon as one starts to arrive, and letting Windows keep QEMU's 1 ms timers, did not change the rate.

## Copy into a sandbox

Measured on 2026-12-07 with the app's copy job and the guest agent, into a running Ubuntu 26.04 sandbox.

| What | Result | Goal |
|------|--------|------|
| A folder named "תיקיית בדיקה" with one file, and a 1 GB file | both on the guest Desktop with the same names, nothing skipped | same names |
| Speed of the 1 GB file | 70.6 MB/s (14.5 s) | at least 30 MB/s |

## Screenshots

Measured on 2026-12-11 with `petri screenshot` (debug build, so the time includes starting `petri` each time) on a running Ubuntu 26.04 sandbox. Issue #24 had seen some screenshots take 1 to 5 s; none did here.

| When | Shots | Median | Slowest |
|------|-------|--------|---------|
| Idle desktop | 100 | 96 ms | 183 ms |
| While the guest boots | 30 | 118 ms | 212 ms |
| During a 300 MB copy into the guest | 30 | 100 ms | 115 ms |
| With the sandbox window open on it | 60 | 96 ms | 121 ms |

## App budget over 30 minutes

`cargo xtask budget --minutes 30` starts `Petribox run ubuntu`, measures the app's own process every 10 seconds, and copies a 50 MB folder into the sandbox every 2 minutes. The first 2 minutes after the desktop is ready are the idle period. Growth is the slope of a straight line through the private memory samples after the first 5 minutes. Measured on 2026-12-07 on the Ryzen 9 7950X desktop:

| Measure | Result | Budget |
|---|---|---|
| CPU while the guest is idle | 0.18% of one core | under 1% |
| Highest private memory | 126.7 MB | under 200 MB |
| Memory growth after 5 minutes | 0.01 MB a minute | under 1 MB a minute |
| Samples | 175 | |

QEMU's own CPU and memory are not part of these numbers; they belong to the guest and are shown in the window's toolbar.

# Windows 11 guests

Issue #4. Builds on the main design (`2026-12-07-petribox-design.md`, "Images") and on guest control (`2026-12-11-guest-control-design.md`).

## Why

A developer wants to see their app run on a clean Windows 11, then throw the machine away. Today Petribox only has Ubuntu. Windows 11 is the most asked-for guest, and Thoron as the default browser (#30) waits on it.

## Goals

- `petri image build windows11` downloads Microsoft's Windows 11 Enterprise Evaluation ISO on the user's PC, checks it against the SHA-256 that Microsoft publishes, installs it unattended, trims it and saves it as an image.
- `petri image build windows11 --iso <file>` uses the user's own ISO instead, for example a licensed one.
- The guest has the same features as Ubuntu: a desktop user `tester` with no password, the agent (stats, copy in, run, watch, copy out), the `internet` network that blocks the host and the LAN, and screenshots.
- Starting a sandbox from a built image takes under 30 s on the reference PC.

## Non-goals

- Hosting or bundling Windows media, or any Microsoft file. Everything comes from Microsoft or virtio-win on the user's PC.
- Activation, product keys, or getting around the evaluation's 90-day limit. The license forbids use after the evaluation period, and Petribox does not help to extend it.
- TPM emulation and Secure Boot. QEMU on a Windows host has no TPM emulator.
- Windows on ARM.

## Facts this design rests on

Checked on 2026-12-11; the research notes with sources are in the PR.

- The Evaluation Center link `https://go.microsoft.com/fwlink/?LinkId=2382600&clcid=0x409&culture=en-us&country=us` (en-US x64) needs no form or sign-in. It redirects to the current ISO (26H2, 8.2 GB).
- Microsoft publishes SHA-256 values for the evaluation ISOs in support article KB5130867 (an HTML page). The consumer ISO's link expires after 24 hours and is not for tools, so it is only reachable through `--iso`.
- The evaluation runs 90 days without a key. Its license terms must be read and quoted before release. This is an open item, and release is blocked on it.
- virtio-win (BSD-3-Clause) is at `fedorapeople.org/.../stable-virtio/virtio-win.iso`. It publishes no hash or signature for the ISO.
- Setup reads `Autounattend.xml` from the root of removable media, a CD counts, and loads storage drivers from `DriverPaths` in the windowsPE pass.
- Setup's TPM, Secure Boot and RAM checks are skipped with the `HKLM\SYSTEM\Setup\LabConfig` values `BypassTPMCheck`, `BypassSecureBootCheck` and `BypassRAMCheck`. Microsoft does not document these values, but they are widely used. Without them, setup stops on a PC without a TPM.
- A user program opens a named virtio-serial port as `\\.\Global\<name>`.

## Approaches

1. **Unattended setup from the ISO, all on the user's PC (chosen).** It is the only legal path that needs no hosted media. The same mechanism serves the evaluation ISO and `--iso`.
2. Download a ready-made VHD. Microsoft's dev VMs were withdrawn and are not for automated use, and a third-party image breaks the "publisher only" rule.
3. A Windows container or Windows Sandbox. Neither runs under QEMU, they do not isolate as well as a VM, and Windows Sandbox is the product this one must not copy.

## Download and checks

- Windows ISO: Petribox follows the fwlink, downloads to `images/windows11/download/` with the existing resumable download, and compares the SHA-256 with a value pinned in Petribox for that build. The pinned value is copied from KB5130867, and the code links the article.
  - A new Microsoft build gives a mismatch and the message "Microsoft published a new Windows 11 build; update Petribox, or pass `--iso`".
  - Petribox does not scrape the page at run time, because a page's layout is not a trust anchor.
- virtio-win ISO: downloaded from fedorapeople, at a pinned version number, never "latest". It is compared with a SHA-256 that Petribox pins after a maintainer downloaded and checked it.
  - This is weaker than a publisher hash, and the docs say so.
  - A pinned hash still means a changed file on the server is refused.
- `--iso <file>`: no hash check, because the file is the user's own. Petribox reads the edition list (`sources/install.wim` metadata through the setup itself) only to pick an edition. The order is Enterprise, then Pro, then the first edition.

## Build

Like Ubuntu's build, but with a Windows setup:

1. Create a 64 GB qcow2 disk.
2. Make a small ISO (`PETRISETUP`). Petribox writes it with its own ISO 9660 writer, to avoid a new dependency. It holds:
   - `Autounattend.xml`;
   - `setup\` scripts;
   - the agent (`petribox-agent.exe`);
   - the virtio drivers `viostor`, `NetKVM`, `vioserial` and `Balloon` (w11\amd64), copied out of the virtio-win ISO. One CD holds everything, and drive letters do not matter.
3. Boot QEMU (q35, WHPX, OVMF without Secure Boot, 4 vCPU, 4 GB) with the Windows ISO, `PETRISETUP` and the disk. No network during setup, so setup cannot download updates or ask for an online account.
4. The answer file:
   - windowsPE: LabConfig values, `DriverPaths` to the CD's driver folders, wipe and partition the disk (EFI, MSR, Windows), the chosen edition, and the evaluation license accepted. The user accepts it by running the build; the build prints the license notice first and asks once.
   - specialize: computer name `sandbox`, time zone UTC.
   - oobeSystem: local account `tester` with an empty password and auto logon, `HideOnlineAccountScreens`, `HideEULAPage`, `ProtectYourPC=3`, and a `FirstLogonCommands` entry that runs `setup\first-logon.ps1`.
5. `first-logon.ps1`:
   - installs `vioserial`, `NetKVM` and `Balloon` with `pnputil`;
   - installs the agent as a scheduled task that runs at logon as `tester`;
   - applies the trim (below);
   - writes `PETRI-BUILD-OK` to the serial console, then shuts down.
6. The host watches the serial console and the run time as it does for Ubuntu, with a 90 min limit and failure marks. It then packs the disk with `qemu-img convert -c`.

The local-account step is the risk. If `HideOnlineAccountScreens` with `LocalAccounts` no longer skips the Microsoft-account screen on the evaluation build, the build fails at OOBE. The first trial install settles it; the fallback is the `specialize`-pass OOBE registry value the setup still honours, tested on the same build.

## The trim

Only documented settings and commands, as policies under `HKLM\SOFTWARE\Policies\Microsoft\...`:

- Telemetry: `AllowTelemetry=0`, honoured on Enterprise.
- No consumer apps: `CloudContent\DisableWindowsConsumerFeatures=1`.
- No web search or Cortana.
- No OneDrive sync: `OneDrive\DisableFileSyncNGSC=1`.
- No widgets.
- Windows Update off: `DoNotConnectToWindowsUpdateInternetLocations=1` plus the AU policy, and the service disabled. A sandbox is thrown away; the image is rebuilt to update.
- Delivery Optimization: `DODownloadMode=99`.
- Defender sample upload off: `SubmitSamplesConsent=2`.
- Search indexing: the `WSearch` service disabled.
- Inbox store apps removed with `Remove-AppxProvisionedPackage`, keeping the Store itself, Calculator, Notepad, Paint, Photos and Terminal.

Defender's real-time protection stays on. Tamper Protection blocks the registry route, and a test machine that runs downloaded programs is better off with it. Its cost is measured before deciding anything else.

## Agent on Windows

The same crate, built for `x86_64-pc-windows-gnu` as one static `.exe` (no MSVC runtime to install). What changes:

| Part | Linux | Windows |
|---|---|---|
| Port | `/dev/virtio-ports/org.petribox.agent.0` | `\\.\Global\org.petribox.agent.0` |
| Home, Desktop | `$HOME`, `~/Desktop` | `%USERPROFILE%`, `%USERPROFILE%\Desktop` |
| Ending a program and its children | a process group, killed | a job object, `TerminateJobObject` |
| Stats | `/proc` | `GetSystemTimes`, `GlobalMemoryStatusEx`, `GetDiskFreeSpaceExW` |
| One process | `/proc/<pid>` | `GetProcessTimes`, `GetProcessMemoryInfo` |
| Links in copy out | `O_NOFOLLOW` | `FILE_FLAG_OPEN_REPARSE_POINT`, and reparse points skipped |

`serve`, `receive` and `send` stay as they are.

## Host side

- `GuestOs::Windows11` is already in the spec. The engine picks the Windows build steps, OVMF without Secure Boot, and `-device virtio-tablet-pci` (Windows has a driver from virtio-win).
- `petri exec` runs programs as `tester`; `--cwd` works the same.

## Order of work

1. The Windows agent: port, stats, runner with job objects, copy-out reparse rules. Unit tests on the Windows host, since the code runs there too.
2. ISO 9660 writer for `PETRISETUP`, with tests.
3. Downloads: the evaluation ISO and virtio-win, with pinned hashes and the license notice.
4. The answer file and scripts, then trial installs until the build passes without help. Measure install time, image size and idle memory.
5. The trim, measured before and after.
6. Docs, wiki, README; PR; review.

## Open items

- Read the evaluation license and quote the parts that matter in the docs before release.
- Confirm whether `-cpu host` is accepted under WHPX on x86, or leave the CPU at QEMU's default with host CPUID.
- Confirm the local-account path on the 26H2 evaluation build (first trial).

## Changes made while building it (2026-12-12)

- `PETRISETUP` is a 32 MiB FAT USB stick image, written with the `fatfs` code the Ubuntu seed already uses, in place of an ISO 9660 writer. Setup reads `Autounattend.xml` from removable read/write media.
  - The stick's USB driver is built into setup, and the virtio disk's driver loads later from the virtio-win CD, so setup numbers the stick disk 0. The answer file installs to disk 1.
  - The virtio-win ISO is attached as a second CD. `DriverPaths` lists its `viostor` folder under the drive letters D to L, since the letter is not fixed. `first-logon.ps1` finds the CD by its volume label.
- The agent is built for `x86_64-pc-windows-msvc` with the C runtime linked in (`+crt-static`). It needs only DLLs that ship with Windows, and no MinGW toolchain is needed.
- The agent starts from a scheduled task at sign-in. Since 2026-12-15 the task runs the agent directly: it has no window and starts again on its own. Before that it went through a hidden `start.ps1`, and Windows PowerShell made each start about 6 s slower.
- The owner read the license summary and accepted it on 2026-12-12, with these guards:
  - the build shows the notice and asks before any download;
  - one Windows 11 sandbox runs at a time;
  - the docs say "test use only";
  - the docs say plainly that the LabConfig values are undocumented.
- `--iso` (your own ISO) is not in this first version.

<div align="center">

<img src="assets/brand/petribox-256.png" width="128" height="128" alt="Petribox icon: a glass dish holding a small app window">

# Petribox

Sealed, throwaway virtual machines for testing software on Windows 11.

[![CI](https://github.com/KuchiSofts/petribox/actions/workflows/ci.yml/badge.svg)](https://github.com/KuchiSofts/petribox/actions/workflows/ci.yml)
[![License: MIT or Apache-2.0](https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-14b8a6)](#license)
[![Host: Windows 11](https://img.shields.io/badge/host-Windows%2011-0891b2)](#what-you-need)
[![Made with Rust](https://img.shields.io/badge/made%20with-Rust-0e7490)](https://www.rust-lang.org)
[![Latest release](https://img.shields.io/github/v/release/KuchiSofts/petribox?include_prereleases&color=14b8a6)](https://github.com/KuchiSofts/petribox/releases)

[Quick start](#quick-start) · [The Petribox app](#the-petribox-app) · [Compared with Windows Sandbox](#compared-with-windows-sandbox) · [Commands](#commands) · [Security](#what-a-sandbox-can-reach) · [Wiki](https://github.com/KuchiSofts/petribox/wiki) · [Roadmap](#roadmap) · [Changelog](CHANGELOG.md)

<img src="docs/media/quick-start.gif" width="860" alt="A terminal runs petri run ubuntu --detach; the sandbox is ready, then petri list and petri stop">

<sub>Recorded on a real PC. The wait for the desktop is shortened in the animation; the output shows the real time.</sub>

</div>

Petribox starts a clean virtual machine of the system you pick, from its own window or with one command. Install your app in it, run programs, watch CPU and memory, copy test output back out, then close it. The temporary disk goes away with the sandbox, and no folder of your PC is shared with the guest.

It is made for developers who need to know how their software behaves on a fresh system: does it install, does it start, does it leak memory, does it pin a CPU core. Every command can answer in JSON, so scripts, CI jobs and AI coding agents can drive it too.

> [!NOTE]
> Ubuntu 26.04, Windows 11 (90-day evaluation, for testing) and systems you install from your own ISO work today on Windows 11 hosts. Your own Windows 10 or 11 ISO can be installed and trimmed with no clicks. Android and macOS are on the [roadmap](#roadmap).

## Highlights

| | |
|---|---|
| Clean every time | Each sandbox writes to a temporary copy-on-write disk on top of a read-only image. Closing it deletes that disk. Set `persist = true` in a config file (or turn on "Keep my files" in the app) only when you want a sandbox that remembers. |
| Fast startup | Measured on a desktop PC, Ubuntu reaches a ready desktop in about 10 seconds (median 10.2 s over 10 starts, kernel started directly with no ramdisk) and Windows 11 in about 13 seconds (median 12.7 s over 5 starts). See [docs/measurements.md](docs/measurements.md). |
| Your Windows, trimmed | Point it at your own Windows 10 or 11 ISO and Petribox installs it with no clicks, then trims it: no telemetry, Copilot, Recall, Widgets or ads, and Defender stays on. In our test run it took about 10 minutes. |
| Trimmed images | Built locally on your PC: Ubuntu is about 2.1 GB on disk and uses about 690 MB of RAM when idle; Windows 11 is about 10 to 11 GB on disk and uses about 2.7 GB of RAM when idle. |
| Desktop app and CLI | Open `Petribox.exe` for a native Rust window, or automate everything with `petri.exe` and `--json`. |
| Quiet after it starts | The Windows 11 image runs no update scans, Store updates or Edge updates. Two minutes after start, a sandbox used to spend a minute at up to 222% of one CPU core; it now stays at or below 25%. |
| Restart like a real PC | Restart the guest from inside and the sandbox comes back with its files: about 30 seconds for Windows, 12 for Ubuntu. |
| A media player ready | New Windows 11 and Ubuntu images come with [VLC Redesign](https://github.com/KuchiSofts/vlc-redesign) as the player for videos and music, its installer checked against a pinned SHA-256. |
| Safe network by default | `internet` mode lets the guest reach public internet addresses only, blocking your PC, `localhost`, and your local network. |
| Guest control and file transfer | Copy files in by drag-and-drop or `petri copy`, run commands with `petri exec`, track a process with `petri watch`, and pull artifacts out safely with `petri copy-out`. |
| Custom hardware | Pick CPU count, memory, screen resolution, and even the CPU name that guest software sees. |
| Private by design | No telemetry and no accounts. Paths printed by `petri` replace your home folder with `~`. |
| Light when idle | Over a 30-minute test, the Petribox window used 0.18% of one CPU core while the guest was idle, stayed at or below 127 MB of memory, and did not leak memory. |

<div align="center">
<img src="docs/media/desktop.gif" width="760" alt="The Petribox window boots straight into a clean Ubuntu desktop">
</div>

### Your own Windows, installed and trimmed by itself

<div align="center">
<img src="docs/media/windows-trim.gif" width="760" alt="Windows 11 setup runs from an ISO with no clicks, signs in once, gets trimmed and shuts down; the timer shows about 10 minutes">
<br>
<sub>A real run with the Windows 11 evaluation ISO standing in for your own media, one frame every 15 seconds.</sub>
</div>

## Compared with Windows Sandbox

Windows Sandbox is the quickest way to get a throwaway copy of your own Windows. Petribox is for testing on other systems, and for when the sandbox should see less of your PC.

| | Windows Sandbox | Petribox |
|---|---|---|
| Systems in the sandbox | A copy of the host's Windows | Ubuntu 26.04, Windows 11 (evaluation), your own Windows 10 or 11 ISO trimmed for you, or any system from your own ISO |
| Host edition | Windows Pro, Enterprise or Education | Windows 11 with the Windows Hypervisor Platform |
| Network | On or off; when on, the guest can reach your local network | Internet only by default: your PC, `localhost` and your local network are blocked |
| Clipboard | Shared with the host by default | Not shared |
| Keeping a sandbox | Closing it discards everything | Throwaway by default; a saved sandbox when you ask for one, and a saved Ubuntu sandbox can be shared as one file |
| Scripts and CI | `.wsb` files | Every command answers in JSON: start, copy in, run, watch, copy out, screenshot, stop |
| Start time | A few seconds | About 10 s for Ubuntu, about 13 s for Windows 11 |

## What you need

- Windows 11 (64-bit) with hardware virtualization turned on in firmware. `petri setup` and the Petribox app check the Windows Hypervisor Platform and offer to turn it on if it is off.
- Free disk space: about 1.2 GB for QEMU, about 3.6 GB for the Ubuntu image and its cached download, and about 20 GB if you also build Windows 11 (9 GB download plus a 10 to 11 GB image).
- 8 GB of RAM or more (sandboxes use 4 GB by default).
- An internet connection for first-time setup and building images. Starting a sandbox needs none.

Linux and macOS hosts are planned. The workspace compiles on them, but host support is not tested there yet.

## Quick start

Download the zip from the [latest release](https://github.com/KuchiSofts/petribox/releases/latest) and unpack it anywhere. It holds four files: `Petribox.exe` (the desktop app), `petri.exe` (the command line), `petribox-agent` (the static Linux guest agent), and `petribox-agent.exe` (the static Windows guest agent). Keep the four files together.

With the app:

1. Open `Petribox.exe`. It checks this PC. If QEMU is missing, click "Download and install QEMU"; nothing is downloaded before you click.
2. Click "Download and set up" on the Ubuntu card. Petribox downloads the official Ubuntu 26.04 cloud image, checks it against Ubuntu's published SHA-256 sums, and builds a small desktop image (5 to 15 minutes, once).
3. Click "Start Ubuntu 26.04". The sandbox opens in its own window. Drop files or folders onto the screen to copy them onto the guest's Desktop. Close the window to throw the sandbox away.

From a terminal:

```powershell
.\petri.exe setup
.\petri.exe image build ubuntu
.\petri.exe run ubuntu
```

To build a Windows 11 evaluation image for testing (see [docs/windows11.md](docs/windows11.md) for license terms and details):

```powershell
.\petri.exe image build windows11
.\petri.exe run windows11
```

To build from source, install Rust (the version is pinned in `rust-toolchain.toml`), then run:

```powershell
git clone https://github.com/KuchiSofts/petribox
cd petribox
cargo build --release
cargo xtask agent
```

The host binaries land in `target\release`, the Linux guest agent in `target\x86_64-unknown-linux-musl\release\petribox-agent`, and the Windows guest agent in `target\x86_64-pc-windows-msvc\release\petribox-agent.exe`.

Inside Ubuntu you are logged in as `tester` (password `tester`), with passwordless `sudo`. Inside Windows 11 you are logged in as `tester` (no password, administrator).

<div align="center">
<img src="docs/media/fake-cpu.gif" width="860" alt="petri run ubuntu with a custom CPU name; the guest reports the new name back">
</div>

## The Petribox app

`Petribox.exe` is built in Rust with `eframe` and `egui`, and talks to the sandbox display over a local VNC socket and to the supervisor over a local control socket.

<table>
<tr>
<td width="50%"><img src="docs/media/app-home.png" alt="The Petribox home view: Ubuntu 26.04 and Windows 11 cards marked Ready with their disk and idle memory sizes, a Your own system card, and the Hardware, Network and Storage rows"></td>
<td width="50%"><img src="docs/media/app-trim.png" alt="The Install your own system dialog with Windows 8 or later picked, Trim set to Super, an optional product key field, edition, language, firmware and disk size"></td>
</tr>
<tr>
<td align="center"><sub>Pick a system, check its size, start it.</sub></td>
<td align="center"><sub>Your own Windows ISO, trimmed to Super.</sub></td>
</tr>
</table>

- Pick a system from the home view, inspect disk and idle-memory size, view full build logs, or rebuild and remove images.
- Configure CPUs, memory, screen resolution, CPU name presets, network mode, and throwaway vs. saved storage per system. Settings save automatically and follow your Windows Light or Dark theme.
- Manage running and saved sandboxes from the home view: open a window onto any running sandbox, stop one or all sandboxes, start saved sandboxes, or reset their disks.
- Inside a running sandbox window, use the top bar to copy files or folders in (or drag and drop onto the screen), take PNG screenshots, send special keys (such as `Ctrl+Alt+Del` or `Super`), toggle fit-to-window vs. 1:1 pixels, switch fullscreen, and read live guest CPU, RAM, and disk-free stats.

## Supported systems

Petribox never ships or hosts operating system images. Each system is downloaded from its official source on your PC, verified by SHA-256, and prepared locally.

| System | Status | Where it comes from |
|---|---|---|
| Ubuntu 26.04 desktop | Works | Official cloud image from `cloud-images.ubuntu.com`, checked against Ubuntu's `SHA256SUMS` |
| Windows 11 | Works (test use) | Microsoft's official 90-day Enterprise Evaluation ISO, checked against Microsoft's published SHA-256, built locally with `petri image build windows11`; see [docs/windows11.md](docs/windows11.md) |
| Your own Windows 10 or 11 | Works, trimmed | Your own ISO and license: `petri image build custom --iso <file> --kind windows --trim super` installs it with no clicks and trims it; see [docs/own-iso.md](docs/own-iso.md#trim-your-windows-10-or-11). Tested with the evaluation ISO; Home, Pro and Education media not yet |
| Windows 7, Vista and XP | Hardware ready, untested ([#5](https://github.com/KuchiSofts/petribox/issues/5)) | Your own installation media and license (there is no legal download): `--kind windows-7` or `--kind windows-xp` give them an old PC they have drivers for |
| Android | Planned ([#7](https://github.com/KuchiSofts/petribox/issues/7)) | Official open-source builds |
| macOS | Planned | Mac hosts only; Apple's license allows macOS virtual machines only on Apple hardware |
| Your own image | Works ([#6](https://github.com/KuchiSofts/petribox/issues/6)) | Any installer ISO you provide, installed by hand and kept as you set it up: `petri image build custom --iso <file>`; see [docs/own-iso.md](docs/own-iso.md) |

## How it works

```mermaid
flowchart LR
    cli["petri (CLI)"] -- "local socket, user-only folder" --> sup["supervisor<br/>one per sandbox"]
    sup -- "QMP" --> qemu["QEMU + Windows Hypervisor Platform"]
    qemu --> agent
    app["Petribox window"] -- "screen, keys, mouse<br/>(VNC on a local socket)" --> qemu
    agent["agent in the guest"] -- "ready report, stats, exec,<br/>copy in and out (virtio serial)" --> sup
    sup -- "internet only" --> net(("internet"))
    img[("read-only image")] --> overlay[("temporary disk<br/>deleted on close")]
    overlay --> qemu
```

`petri run` starts a supervisor process that owns the sandbox. The supervisor launches QEMU inside a Windows job object so QEMU cannot outlive it, and talks to QEMU over local sockets in a run folder only your Windows account can open. A small guest agent reports when the desktop is ready, serves CPU and memory readings, executes requested programs, and handles file copies over a virtio serial port. The supervisor runs the guest network so default traffic reaches public internet addresses only. When the sandbox closes, the supervisor deletes the run folder and temporary disk. If anything crashes, the next `petri list` or `petri stop` cleans up leftovers.

<details>
<summary>Workspace crates</summary>

| Crate | Purpose |
|---|---|
| `crates/petribox-core` | Config resolution, data paths, run folders, supervisor, control protocol, copy-in planning, and safe copy-out landing |
| `crates/petribox-engine-qemu` | QEMU arguments, QMP client, host checks, pinned QEMU installer, Ubuntu and Windows 11 image builders |
| `crates/petribox-net` | User-space TCP/UDP/DNS/DHCP network stack enforcing `internet`-only filtering |
| `crates/petribox-proto` | Framed wire protocol shared between the host supervisor and guest agent |
| `crates/petribox-agent` | Static Linux and Windows guest agent for readiness, stats, `exec`, `watch`, copy-in, and copy-out |
| `crates/petribox-cli` | The `petri` command-line tool (`setup`, `image`, `run`, `list`, `stop`, `screenshot`, `copy`, `exec`, `watch`, `copy-out`, `reset`) |
| `crates/petribox-gui` | The `Petribox.exe` desktop app (`eframe`/`egui`) and local VNC client |
| `xtask` | Helper tasks for building guest agents (`cargo xtask agent`), privacy checks, and startup benchmarks |

</details>

## What a sandbox can reach

A sandbox is a full virtual machine under the Windows hypervisor, with its own kernel and its own disk.

It cannot reach:

- Your files. No folder of your PC is shared with the guest. Files you drop on the window or pass to `petri copy` are copied in one way; the guest cannot ask for a host file.
- Your clipboard, microphone, camera, printers, and USB devices.
- Your PC and your local network under the default `internet` network mode.
- The base image. It stays read-only while each sandbox writes to a temporary overlay disk.
- The virtual machine controls. They live on local sockets inside a folder restricted to your Windows account, never on a network port.

When you explicitly pull files back with `petri copy-out`, Petribox writes into a brand-new host folder only (never overwriting existing files), enforces a size cap (`1G` by default), ignores symlinks and junctions inside the guest, checks SHA-256 on every file, stamps Windows' Mark-of-the-Web on every landed file, and appends `.txt` to files Windows Explorer would open or execute on its own (`.lnk`, `.url`, `.scf`, `.library-ms`, `.searchconnector-ms`, `desktop.ini`). If a transfer fails or is cancelled, the staging folder is deleted and nothing is kept.

There are three network modes:

| Mode | The guest reaches |
|---|---|
| `internet` (default) | Public internet addresses only. Petribox's network stack refuses your PC, `localhost`, your local network, and private or special address ranges, even when a DNS name resolves to one. |
| `none` | Nothing. The guest has no network card. |
| `host` | The internet, your PC (including services bound to `localhost`), and your local network. Use it only for trusted software that needs to talk to your PC. The app highlights it in amber. |

A virtual machine is a strong boundary, not a mathematical proof: a bug in QEMU or in the hypervisor could let guest code escape. Keep Windows and the QEMU engine up to date. See [SECURITY.md](SECURITY.md) for how to report a security issue.

## Commands

| Command | What it does |
|---|---|
| `petri setup` | Checks the PC and installs QEMU. `--yes` skips the question. |
| `petri image build ubuntu` | Builds the Ubuntu 26.04 image. Add `--quiet` to suppress progress lines. |
| `petri image build windows11` | Builds the Windows 11 evaluation image after showing the license terms. `--accept-license` accepts for scripts. |
| `petri image list` | Lists built images, their disk size, and idle memory use. |
| `petri image remove <os>` | Deletes a built image (`ubuntu` or `windows11`). |
| `petri run <os or file.toml>` | Starts a sandbox (`ubuntu`, `windows11`, or a TOML config file). |
| `petri list` | Lists running sandboxes. |
| `petri stop <id>` | Stops one sandbox. `petri stop --all` stops all of them. |
| `petri screenshot <id> shot.png` | Saves the guest screen as a PNG file. |
| `petri copy <id> <files or folders>` | Copies files and folders onto the guest's Desktop. Links inside folders are skipped and listed. |
| `petri exec <id> -- <program> [args]` | Runs a program in the guest, prints sanitized output, and exits with its exit code. Supports `--cwd`, `--timeout` (600 s), `--max-output` (16M), and `--json`. Exit codes 124 (time limit), 125 (`petri` failed), 128+n (signal n), and 130 (Ctrl+C) come from `petri`. |
| `petri watch <id> <pid>` | Records a guest process's CPU and memory every second (`--every`) until it ends or for `--for` seconds. |
| `petri copy-out <id> <guest path> <new folder>` | Copies a file or folder from the guest user's home (such as `Desktop/report`) into a new folder on this PC, with Mark-of-the-Web and `--max` (1G). |
| `petri reset <name>` | Deletes the saved disk of a persistent sandbox. |
| `petri export <name> [file]` | Saves a persistent Ubuntu sandbox as one `.petribox` file to share. See [docs/sharing.md](docs/sharing.md). |
| `petri import <file>` | Opens a shared `.petribox` file as a persistent sandbox, after checking it. `--name` picks its name. |
| `petri update` | Installs a newer Petribox release after asking. Each file is checked against the release's checksums and, when the GitHub CLI is installed, its build attestation. The app has an Install button for it. `--check` only looks. See [docs/updates.md](docs/updates.md). |

Every command accepts `--json` and prints JSON output. On failure it prints `{"error":{"code":"...","message":"..."}}` and exits with 1.

<details>
<summary>Automation example (PowerShell + JSON)</summary>

```powershell
$sb = .\petri.exe run ubuntu --detach --headless --cpus 2 --memory 2G --json | ConvertFrom-Json
.\petri.exe copy $sb.id .\dist\my-app.deb --json | Out-Null
.\petri.exe exec $sb.id -- sh -c "uname -a > ~/Desktop/report.txt"
.\petri.exe copy-out $sb.id Desktop/report.txt .\out-report --json | Out-Null
.\petri.exe screenshot $sb.id .\screen.png --json | Out-Null
.\petri.exe stop $sb.id --json | Out-Null
```

</details>

<details>
<summary>Options of <code>petri run</code></summary>

| Option | Meaning | Default |
|---|---|---|
| `--cpus 2` | CPUs the guest gets | 4 |
| `--memory 2G` | Guest memory, at least 512M | 4G |
| `--display 1280x720` | Screen size, from 640x480 to 7680x4320 | 1920x1080 |
| `--cpu-name "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"` | The CPU name programs in the guest see, up to 47 characters | the host's CPU name |
| `--net internet` | `internet`, `none` or `host` (see "What a sandbox can reach") | `internet` |
| `--no-net` | Same as `--net none` | |
| `--headless` | No window | the Petribox window, when `Petribox.exe` is next to `petri.exe` |
| `--detach` | Return once the desktop is up and leave the sandbox running | wait until it closes |

`petri run ubuntu --detach --json` returns once the guest's desktop is on screen. The JSON holds the sandbox id, the CPU count, memory and CPU name the guest reported, and `start_ms`, the time from start to desktop.

</details>

<details>
<summary>Config files</summary>

`petri run` also accepts the path of a TOML file in place of the system name:

```toml
os = "ubuntu"
name = "my-tests"     # needed only with persist = true
persist = false       # true keeps the disk between runs

[hardware]
cpus = 2
memory = "2G"
display = "1280x720"
cpu_name = "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"

[network]
mode = "internet"     # or "none" or "host"; the old "nat" means "internet"
```

Command-line flags override the file. With `persist = true`, the sandbox's disk is kept under its name until you run `petri reset <name>`.

</details>

<details>
<summary>Privacy and where files go</summary>

`petri` connects to the internet only in `petri setup` (to download QEMU), `petri image build` (to download the OS image, drivers, and checksums) and `petri update`. The app does the same, and at most once a day it checks GitHub for the newest Petribox version, sending only `Petribox/<version>` as its user agent. When a newer version is out, the app shows a banner with an Install button. Nothing is downloaded until you click Install or run `petri update` and say yes, and then only from this repository's releases. Turn the check off in Settings or with `check_updates = false` in `settings.toml`. The Ubuntu image has no crash reporting, usage statistics, or update checks, and holds no account or personal data. With networking on, a guest still makes normal OS background connections such as clock sync; `--no-net` stops those too.

Everything lives in one folder: `%LOCALAPPDATA%\petribox`. It holds the engine, images, persistent sandbox disks, `settings.toml`, a `run` folder for active sandboxes, and a `logs` folder. When a start takes more than 30 seconds or fails, its logs are copied to `logs\<id>` (the last five are kept, locally only). Set `PETRIBOX_HOME` to use another folder. When `petri` creates the folder, only your Windows account can open it. QEMU on Windows cannot open paths with characters outside the PC's system code page, so `petri` refuses such folders and asks for plain ASCII paths. Delete the folder to remove everything.

</details>

## Roadmap

<div align="center">
<img src="docs/media/roadmap.svg" width="860" alt="Roadmap. Shipped from 0.1.0 to 0.1.3: Ubuntu 26.04 sandboxes, the Petribox app, Windows 11 evaluation, your own ISO, Windows 10 and 11 trimmed for you, Windows 7 and XP hardware, exec, watch and copy, the internet-only network, petri update. Next: Windows Server 2025 evaluation, Debian, Fedora and Alpine, Thoron as the Windows browser, starting a sandbox in under 10 seconds, Windows 7 and XP tests. Later: Android, Linux hosts, macOS hosts.">
</div>

Each item has an issue or pull request, linked in the [changelog](CHANGELOG.md). New systems are only added when they have a free, legal download from their publisher, or when you bring your own media. Ideas go in an [OS request](https://github.com/KuchiSofts/petribox/issues/new?template=os_request.yml).

## Documentation

The [wiki](https://github.com/KuchiSofts/petribox/wiki) has the full guide: installation, the Petribox app, every command with examples, JSON automation, the security model, troubleshooting, and the FAQ. Design notes, Windows 11 details ([docs/windows11.md](docs/windows11.md)), and measurements live in [`docs/`](docs).

## Contributing

Bug reports, ideas, and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems privately as described in [SECURITY.md](SECURITY.md), never in a public issue.

## License

Petribox is licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you state otherwise, any contribution you submit for inclusion is dual licensed as above, without any additional terms or conditions.

QEMU, Ubuntu, Windows, and the other systems Petribox can download are separate projects under their own licenses. Petribox does not include them.

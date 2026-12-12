<div align="center">

<img src="assets/brand/petribox-256.png" width="128" height="128" alt="Petribox icon: a glass dish holding a small app window">

# Petribox

**Sealed, throwaway virtual machines for testing your software — written 100% in Rust.**

[![CI](https://github.com/KuchiSofts/petribox/actions/workflows/ci.yml/badge.svg)](https://github.com/KuchiSofts/petribox/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/KuchiSofts/petribox?color=14b8a6&label=release)](https://github.com/KuchiSofts/petribox/releases/latest)
[![License: MIT or Apache-2.0](https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-14b8a6)](#license)
[![Host: Windows 11](https://img.shields.io/badge/host-Windows%2011-0891b2)](#requirements)
[![Made with Rust](https://img.shields.io/badge/made%20with-Rust-0e7490)](https://www.rust-lang.org)

[Quick start](#quick-start) · [The app](#the-petribox-app) · [Security](#security-and-isolation) · [CLI](#command-reference) · [Architecture](#architecture) · [Roadmap](#roadmap) · [Wiki](https://github.com/KuchiSofts/petribox/wiki)

<img src="docs/media/quick-start.gif" width="860" alt="A terminal runs petri run ubuntu --detach; the sandbox is ready in about 15 seconds, then petri list and petri stop">

<sub>Recorded on a real PC. The wait for the desktop is shortened in the animation; the output shows the real time.</sub>

</div>

---

Petribox launches a clean, isolated virtual machine of the operating system you choose — from a native desktop app (`Petribox.exe`) or a single command (`petri`). Install your software, test it, inspect how it behaves, and close the window. By default the sandbox disk is deleted on close, and nothing on your PC was ever shared with the guest.

Built for developers, QA engineers, CI pipelines, and AI coding agents who need reproducible, isolated test environments. Every CLI command supports `--json` with stable error codes so scripts and tools can drive Petribox reliably.

> [!NOTE]
> **Current status:** Ubuntu 26.04 desktop guests run today on Windows 11 hosts. Guest command execution, copy-out, Windows 11, Windows XP, Android, custom installer ISOs, and macOS hosts are actively being built on the [roadmap](#roadmap).

## Why Petribox

| Capability | What it gives you |
|---|---|
| **Clean on every run** | Each sandbox writes to a temporary copy-on-write disk over a read-only base image. Closing deletes the temporary disk. Opt into a named **Saved sandbox** whenever you want a machine that keeps its state across runs. |
| **Fast cold boot** | Direct kernel boot skips firmware menus and boot loaders — median **16.1 s** to a ready Ubuntu desktop over 10 windowed runs (about 14 s headless). |
| **Compact footprint** | The Ubuntu image is built and trimmed locally on your PC: **~2.1 GB** on disk and **~690 MB** RAM when idle. |
| **Native Rust desktop app** | Modern Fluent-inspired Light & Dark UI with hardware presets, network controls, saved-sandbox management, live guest telemetry, and one-way drag-and-drop copy-in. |
| **Safe network by default** | Petribox's own userspace network stack (`internet` mode) allows public internet access while blocking your PC, `localhost`, your LAN, VPN ranges, and local DNS names. |
| **Zero idle overhead** | Over a 30-minute benchmark, `Petribox.exe` used **0.18%** of one CPU core while the guest was idle, stayed under **127 MB** RAM, and showed zero memory growth. |
| **Hardware you control** | Choose CPU count, RAM, display resolution, and even the exact CPU model string visible inside the guest. |
| **Scriptable & private** | `--json` on every command, stable error codes, zero telemetry, zero accounts, and automatic `~` redaction of your home folder in logs and output. |

## The Petribox app

<div align="center">
<img src="docs/media/desktop.gif" width="760" alt="The Petribox window boots straight into a clean Ubuntu desktop">
</div>

Open `Petribox.exe` for a fast, self-contained desktop workflow:

- **System cards & guided setup:** Check PC readiness (QEMU + Windows Hypervisor Platform), download and verify QEMU or system images with live progress and clean cancellation, view or copy full build logs, and rebuild or remove images with confirmation.
- **Per-system hardware & network tuning:** Pick one-click presets (**Default**, **Light laptop**, **Workstation**) or fine-tune CPUs, RAM, screen size, and guest CPU name. Switch between **Internet only**, **No network**, and **Host & LAN** (clearly marked in amber whenever enabled).
- **Throwaway or Saved sandboxes:** Launch fresh throwaway machines with one click (or double-click / `Enter`), create named saved sandboxes directly from the **Storage** panel, reopen running windows, force-stop a hanging shutdown, or `Stop all` running sandboxes at once.
- **Interactive sandbox window:** Non-blocking local-socket display, subtle teal focus ring when keyboard input goes to the guest, drag-and-drop one-way file/folder copy onto the guest Desktop, live CPU / RAM / free-disk toolbar badge (with amber low-disk warning), `Actual size` 1:1 scrollable view, fullscreen toggle, system key combos (`Ctrl+Alt+Del`, `Alt+Tab`, `Super`, `Print Screen`), and UTC-timestamped PNG screenshots.
- **Light, Dark, or Follow Windows theme:** Instant live theme switching in **Settings**, plus optional startup launch of your last system.

## Requirements

- **OS:** Windows 11 (64-bit) with hardware virtualization (`Intel VT-x` or `AMD-V` / `SVM`) enabled in firmware. Setup checks the Windows Hypervisor Platform feature and offers to enable it if off.
- **Disk:** About **6 GB** free (~1.2 GB for QEMU and ~3.6 GB for the Ubuntu image and verified download).
- **Memory:** **8 GB RAM** or more recommended (each sandbox uses 4 GB by default, configurable down to 512 MB).
- **Network:** Required only for initial setup and image builds. Starting sandboxes works completely offline.

> Linux and macOS hosts are planned; the workspace already compiles on macOS in CI.

## Quick start

### Option 1 — Prebuilt release (recommended)

Download the zip from the [latest release](https://github.com/KuchiSofts/petribox/releases/latest) and extract it anywhere. Keep `Petribox.exe`, `petri.exe`, and `petribox-agent` in the same folder.

**Using the desktop app:**
1. Open **`Petribox.exe`**. If QEMU or Windows Hypervisor Platform is missing, click the setup button (nothing downloads until you click).
2. On the **Ubuntu 26.04** card, click **Download and set up**. Petribox downloads the official Ubuntu cloud image, verifies Ubuntu's SHA-256 checksums, and builds a trimmed desktop image (5–15 minutes, once).
3. Click **Start Ubuntu 26.04**. Drag files onto the window to copy them onto the guest's Desktop. Close the window to discard the sandbox.

**Using the CLI:**
```powershell
petri setup
petri image build ubuntu
petri run ubuntu
```

Inside the Ubuntu guest, you are automatically logged in as `tester` (password `tester`), with passwordless `sudo`.

### Option 2 — Build from source

Install [Rust](https://rustup.rs) (`rust-toolchain.toml` pins the exact toolchain version automatically), then:

```powershell
git clone https://github.com/KuchiSofts/petribox
cd petribox
cargo build --release
cargo xtask agent
```

Outputs:
- `target\release\Petribox.exe` and `target\release\petri.exe`
- `target\x86_64-unknown-linux-musl\release\petribox-agent` (static Linux guest agent)

<div align="center">
<img src="docs/media/fake-cpu.gif" width="860" alt="petri run ubuntu with a custom CPU name; the guest reports the new name back">
</div>

## Supported systems

Petribox never hosts or redistributes operating system images. Every system is downloaded directly from its official publisher on your PC, verified against published checksums, and prepared locally.

| System | Status | Source |
|---|---|---|
| **Ubuntu 26.04 desktop** | Available | Official cloud image from `cloud-images.ubuntu.com`, verified against Ubuntu's `SHA256SUMS` |
| **Windows 11** | In progress ([#4](https://github.com/KuchiSofts/petribox/issues/4)) | Microsoft's official evaluation ISO, or your own ISO and license |
| **Windows XP** | Planned ([#5](https://github.com/KuchiSofts/petribox/issues/5)) | Your own installation media and license |
| **Android** | Planned ([#7](https://github.com/KuchiSofts/petribox/issues/7)) | Official open-source builds |
| **Custom installer ISO** | Planned ([#6](https://github.com/KuchiSofts/petribox/issues/6)) | Any installer ISO you provide, kept exactly as you install it |
| **macOS** | Planned, Mac hosts only ([#10](https://github.com/KuchiSofts/petribox/issues/10)) | Apple's license permits macOS VMs only on Apple hardware |

## Security and isolation

Security is the first priority of Petribox. Each sandbox is a full hardware-virtualized VM running its own kernel under the Windows hypervisor.

**What a sandbox cannot reach:**
- **Your files:** No host directory is shared. Drag-and-drop and `petri copy` transfer files strictly one way onto the guest's Desktop; the guest cannot request host files.
- **Host peripherals:** Clipboard, microphone, camera, printers, and USB devices are not attached.
- **Your PC and LAN (default):** The default `internet` network blocks host interfaces, `localhost`, private LAN ranges, gateways, and local DNS lookups.
- **The base image:** Marked read-only; every sandbox writes to its own isolated overlay disk.
- **Control channels:** QMP, VNC, agent virtio-serial, and supervisor sockets live only on local Unix domain sockets inside a single-user ACL folder — never on TCP ports.

### Network modes

| Mode | Reachability |
|---|---|
| `internet` *(default)* | Public internet addresses only. Petribox's own userspace network (`petribox-net`) rejects your PC, `localhost`, your local subnets/gateways, all private/reserved IP ranges, and local DNS names. |
| `none` | Completely offline — no virtual network card is attached to the guest. |
| `host` | Public internet plus this PC (including `localhost`) and your local network. Use only for trusted workloads; clearly highlighted in amber in the UI. |

> [!IMPORTANT]
> A virtual machine is a strong isolation boundary, not an absolute mathematical proof: a hypervisor or QEMU vulnerability could still allow escape. Keep Windows and QEMU up to date. Report security issues privately via [SECURITY.md](SECURITY.md).

## Architecture

```mermaid
flowchart LR
    cli["petri (CLI)"] -- "local socket, user-only ACL" --> sup["supervisor<br/>one per sandbox"]
    sup -- "QMP" --> qemu["QEMU + WHPX"]
    qemu --> agent
    app["Petribox app"] -- "screen, keys, mouse<br/>(VNC over local socket)" --> qemu
    agent["petribox-agent<br/>(in guest)"] -- "ready, stats, copy-in<br/>(virtio serial)" --> sup
    sup -- "petribox-net<br/>(internet only)" --> net(("Internet"))
    img[("read-only image")] --> overlay[("temporary disk<br/>deleted on close")]
    overlay --> qemu
```

Each sandbox gets its own lightweight supervisor process that spawns QEMU inside a kill-on-close Windows job object so QEMU can never be orphaned. If anything crashes, the next `petri list` or `petri stop` sweeps stale run folders automatically.

### Workspace crates

| Crate | Purpose |
|---|---|
| [`petribox-gui`](crates/petribox-gui) | Native Rust desktop app (`Petribox.exe`) built with `eframe`/`egui` and a custom RFB/VNC client |
| [`petribox-cli`](crates/petribox-cli) | Scriptable command-line interface (`petri.exe`) with `--json` output on every command |
| [`petribox-core`](crates/petribox-core) | Configuration, data/run folders, single-user Windows ACLs, supervisor, and control protocol |
| [`petribox-engine-qemu`](crates/petribox-engine-qemu) | Pinned QEMU locator/installer, QMP client, direct-boot launcher, and Ubuntu image builder |
| [`petribox-net`](crates/petribox-net) | `#![forbid(unsafe_code)]` userspace `internet`-only network stack (`smoltcp`) |
| [`petribox-agent`](crates/petribox-agent) | `#![forbid(unsafe_code)]` static Linux musl guest agent (ready signal, stats, verified copy-in) |
| [`petribox-proto`](crates/petribox-proto) | `#![forbid(unsafe_code)]` framed wire protocol and 255-byte UTF-8 safe path rules |
| [`xtask`](xtask) | Repo tooling: `cargo xtask agent`, `privacy-check`, `bench-start`, and `budget` |

## Command reference

| Command | Description |
|---|---|
| `petri setup [--yes]` | Checks QEMU and Windows Hypervisor Platform; installs or enables what is missing. |
| `petri image build ubuntu [--quiet]` | Downloads, verifies, and builds the trimmed Ubuntu 26.04 image. |
| `petri image list` | Lists built images with disk size and measured idle memory. |
| `petri image remove ubuntu` | Deletes an image and its cached download. |
| `petri run <os \| file.toml>` | Starts a throwaway or configured sandbox. |
| `petri list` | Lists running sandboxes and cleans up any crashed leftovers. |
| `petri stop <id \| --all> [--force]` | Stops one or all sandboxes (`--force` cuts a graceful shutdown short). |
| `petri screenshot <id> <file.png>` | Captures the guest screen as a PNG (works headless too). |
| `petri copy <id> <paths...>` | Copies files and folders one-way onto the guest's Desktop. |
| `petri reset <name>` | Deletes a saved sandbox's disk so its next run starts clean. |

Every command accepts `--json` and prints a single JSON document. On failure it prints `{"error":{"code":"...","message":"..."}}` and exits with code `1`.

<details>
<summary><strong>Options of <code>petri run</code></strong></summary>

| Option | Meaning | Default |
|---|---|---|
| `--cpus <n>` | Guest CPU count | `4` |
| `--memory <size>` | Guest memory (`512M` minimum) | `4G` |
| `--display <WxH>` | Screen resolution (`640x480` to `7680x4320`) | `1920x1080` |
| `--cpu-name <text>` | Guest-visible CPU model string (up to 47 printable ASCII chars) | Host CPU name |
| `--net <mode>` | `internet`, `none`, or `host` | `internet` |
| `--no-net` | Shorthand for `--net none` | — |
| `--headless` | Run without opening a window | Opens `Petribox.exe` when present |
| `--detach` | Return once the desktop is ready and keep running in the background | Wait until closed |
| `--json` | Emit machine-readable JSON | Plain text |

</details>

<details>
<summary><strong>TOML config files &amp; saved sandboxes</strong></summary>

Pass a `.toml` file to `petri run` (or open it via **Open config...** in `Petribox.exe`):

```toml
os = "ubuntu"
name = "my-tests"     # required when persist = true (1-32 lowercase letters, digits, hyphens)
persist = false       # set true to keep the disk between runs

[hardware]
cpus = 2
memory = "2G"
display = "1280x720"
cpu_name = "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"

[network]
mode = "internet"     # "internet", "none", or "host"
```

CLI flags override values from the file. Saved sandboxes shut down gracefully on close (up to 90 s unless `--force` is passed) and keep their disk until `petri reset <name>`.

</details>

<details>
<summary><strong>JSON automation example (CI &amp; agents)</strong></summary>

```powershell
$vm = petri run ubuntu --detach --headless --json | ConvertFrom-Json
petri copy $vm.id .\dist\my-app --json
petri screenshot $vm.id .\artifacts\desktop.png --json
petri stop $vm.id --json
```

</details>

<details>
<summary><strong>Privacy &amp; data folder layout</strong></summary>

- **Network activity:** `petri` only connects to the internet during `petri setup` (QEMU download) and `petri image build` (OS image and checksums). `Petribox.exe` optionally checks GitHub's latest release tag at most once a day with user-agent `Petribox/<version>` (disable in **Settings** or set `check_updates = false` in `settings.toml`). Nothing is ever downloaded automatically.
- **Local storage:** Everything lives under `%LOCALAPPDATA%\petribox` (override with `PETRIBOX_HOME`): engines, images, saved sandbox disks, `settings.toml`, active `run\` sockets, and up to 5 slow/failed start logs in `logs\`. The folder is created with a single-user Windows ACL so other local accounts cannot access it. Delete the folder to uninstall cleanly.
- **Path redaction:** Printed output and logs replace your home directory with `~`.

</details>

## Roadmap

- [x] Ubuntu 26.04 desktop sandboxes from the CLI on Windows 11
- [x] Native Rust `Petribox.exe` desktop app (Fluent Light/Dark UI, hardware presets, saved sandboxes, drag-and-drop copy-in)
- [x] Guest agent with live CPU/RAM/disk telemetry and default `internet`-only network blocking host & LAN
- [x] Release update notifications
- [ ] Run commands in the guest, watch per-process CPU/RAM, and copy files out ([#3](https://github.com/KuchiSofts/petribox/issues/3))
- [ ] Windows 11 guests from official evaluation media or your own ISO ([#4](https://github.com/KuchiSofts/petribox/issues/4), [#30](https://github.com/KuchiSofts/petribox/issues/30))
- [ ] Windows XP guests from your own media ([#5](https://github.com/KuchiSofts/petribox/issues/5))
- [ ] Custom installer ISO images ([#6](https://github.com/KuchiSofts/petribox/issues/6))
- [ ] Android guests ([#7](https://github.com/KuchiSofts/petribox/issues/7))
- [ ] Signed self-updates from GitHub Releases ([#9](https://github.com/KuchiSofts/petribox/issues/9))
- [ ] Under-10-second sandbox start ([#11](https://github.com/KuchiSofts/petribox/issues/11))
- [ ] macOS hosts and macOS guests on Apple hardware ([#10](https://github.com/KuchiSofts/petribox/issues/10))

## Documentation

- **[GitHub Wiki](https://github.com/KuchiSofts/petribox/wiki):** Full user guide — installation, the desktop app, every command, JSON automation, security model, troubleshooting, and FAQ.
- **[`docs/`](docs):** Architecture specs, [engine notes](docs/engine-notes.md), and [real-hardware measurements](docs/measurements.md).

## Contributing & License

Contributions, bug reports, and ideas are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md). Report security vulnerabilities privately via [SECURITY.md](SECURITY.md).

Dual-licensed under [Apache License 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option. QEMU, Ubuntu, and other guest operating systems are separate projects under their own licenses and are not redistributed by Petribox.

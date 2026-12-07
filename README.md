<div align="center">

<img src="assets/brand/petribox-256.png" width="128" height="128" alt="Petribox icon: a glass dish holding a small app window">

# Petribox

Sealed, throwaway test machines for your software.

[![CI](https://github.com/KuchiSofts/petribox/actions/workflows/ci.yml/badge.svg)](https://github.com/KuchiSofts/petribox/actions/workflows/ci.yml)
[![License: MIT or Apache-2.0](https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-14b8a6)](#license)
[![Host: Windows 11](https://img.shields.io/badge/host-Windows%2011-0891b2)](#what-you-need)
[![Made with Rust](https://img.shields.io/badge/made%20with-Rust-0e7490)](https://www.rust-lang.org)

[Quick start](#quick-start) · [Wiki](https://github.com/KuchiSofts/petribox/wiki) · [Roadmap](#roadmap) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md)

<img src="docs/media/quick-start.gif" width="860" alt="A terminal runs petri run ubuntu --detach; the sandbox is ready in about 15 seconds, then petri list and petri stop">

<sub>Recorded on a real PC. The wait for the desktop is shortened in the animation; the output shows the real time.</sub>

</div>

Petribox starts a clean virtual machine of the system you pick, with one command. Install your app in it, try it, watch how it behaves, then close it. The machine's disk goes away with it, and nothing on your PC was shared with it in the first place.

It is made for developers who need to know how their software behaves on a fresh system: does it install, does it start, does it leak memory, does it pin a CPU core. Every command can answer in JSON, so scripts, CI jobs and AI coding agents such as Claude Code can drive it too.

> [!NOTE]
> Petribox is young. Ubuntu 26.04 works today on Windows 11 hosts. Windows 11, Windows XP, Android, macOS and your own installer images are on the [roadmap](#roadmap).

## Highlights

| | |
|---|---|
| Clean every time | Each sandbox writes to its own temporary disk on top of a read-only image. Closing it deletes that disk. Set `persist = true` in a config file (see "Config files" below) only when you want a machine that remembers. |
| Fast | Measured on a desktop PC, a sandbox shows a ready Ubuntu desktop in about 15 seconds (median 16.1 s over 10 windowed starts). The kernel boots directly, without firmware menus or a boot loader. |
| Light | The Ubuntu image is built and trimmed on your PC: about 2.1 GB on disk, and the desktop uses about 690 MB of memory when idle. |
| Scriptable | `--json` on every command, stable error codes, `petri run --detach` returns once the desktop is on screen, and `petri screenshot` saves the screen as PNG. |
| Hardware you choose | Pick the CPU count, memory, screen size and even the CPU name that programs in the guest see. |
| Private | No telemetry, no accounts. Paths that `petri` prints show your home folder as `~`. |

<div align="center">
<img src="docs/media/desktop.gif" width="760" alt="The Petribox window boots straight into a clean Ubuntu desktop">
</div>

## What you need

- Windows 11, 64-bit, with hardware virtualization turned on in the firmware settings. `petri setup` checks that QEMU can use the Windows hypervisor and offers to turn on the Windows feature "Windows Hypervisor Platform" if it is off.
- About 6 GB of free disk space: 1.2 GB for the QEMU engine and 3.6 GB for the Ubuntu image and its download.
- 8 GB of RAM or more. A sandbox takes 4 GB by default.
- An internet connection for the first setup and for building an image. Starting a sandbox needs none.

Linux and macOS hosts are planned. The code builds on them, but it is not tested there yet.

## Quick start

Build `petri` from source with Rust (the version is pinned in `rust-toolchain.toml`):

```powershell
git clone https://github.com/KuchiSofts/petribox
cd petribox
cargo build --release
```

The program is `target\release\petri.exe`. Then:

1. `petri setup` checks this PC and offers to download QEMU. It asks before it downloads anything.
2. `petri image build ubuntu` downloads the official Ubuntu 26.04 cloud image, checks it against Ubuntu's published SHA-256 sums, and turns it into a small desktop system. It takes 5 to 15 minutes, once.
3. `petri run ubuntu` opens a sandbox in a window. Close the window, or run `petri stop`, and the sandbox and everything in it are gone.

Inside the sandbox you are logged in as `tester` (password `tester`), and `sudo` works without a password.

<div align="center">
<img src="docs/media/fake-cpu.gif" width="860" alt="petri run ubuntu with a custom CPU name; the guest reports the new name back">
</div>

## Supported systems

Petribox never ships or hosts operating system images. Each system is downloaded from its official source on your own PC, checked, and trimmed there.

| System | Status | Where it comes from |
|---|---|---|
| Ubuntu 26.04 desktop | Works | The official cloud image from cloud-images.ubuntu.com, checked against Ubuntu's SHA256SUMS |
| Windows 11 | Planned | Microsoft's official evaluation ISO, or your own ISO and license |
| Windows XP | Planned | Your own installation media and license (there is no legal download) |
| Android | Planned | Official open-source builds |
| macOS | Planned, Mac hosts only | Apple's license allows macOS virtual machines only on Apple hardware |
| Your own image | Planned | Any installer ISO you provide, kept exactly as you set it up |

## How it works

```mermaid
flowchart LR
    cli["petri (CLI)"] -- "local socket, user-only folder" --> sup["supervisor<br/>one per sandbox"]
    sup -- "QMP" --> qemu["QEMU + Windows Hypervisor Platform"]
    qemu --> guest["guest system"]
    guest -- "ready report<br/>(CPU, memory, CPU name)" --> sup
    img[("read-only image")] --> overlay[("temporary disk<br/>deleted on close")]
    overlay --> qemu
```

`petri run` starts a small supervisor process that owns the sandbox. The supervisor launches QEMU in a Windows job object, so QEMU cannot outlive it, and talks to it over local sockets in a run folder that only your account can open. The guest tells the supervisor when its desktop is on screen. When the sandbox closes, the supervisor deletes the run folder and the temporary disk. If anything crashes, the next `petri list` or `petri stop` cleans up what was left.

## What a sandbox can reach

A sandbox is a full virtual machine under the Windows hypervisor, with its own kernel and its own disk.

It cannot reach:

- Your files. No host folder is shared with it.
- Your clipboard, microphone, camera, printers and USB devices.
- The base image. It is read-only, and each sandbox writes to its own temporary disk.
- The controls of the virtual machine. They sit on local sockets in a folder only your account can open, never on a network port.

With networking on (the default) it can reach:

- The internet, through QEMU's user-mode networking. No host setup or admin rights are needed.
- Machines on your local network.
- Services that listen on your PC, including ones bound to `localhost`. QEMU's user-mode networking has no switch to block this. For software you do not trust, start the sandbox with `--no-net`. A network mode that blocks the host and the local network is planned next.

A virtual machine is a strong wall, and it is not a proof: a bug in QEMU or in the hypervisor could let a program out. Keep Windows and the QEMU engine up to date. See [SECURITY.md](SECURITY.md) for how to report a problem.

## Commands

| Command | What it does |
|---|---|
| `petri setup` | Checks the PC and installs QEMU. `--yes` skips the question. |
| `petri image build ubuntu` | Builds the Ubuntu image. |
| `petri image list` | Shows the built images, their size and their memory use when idle. |
| `petri image remove ubuntu` | Deletes an image. |
| `petri run ubuntu` | Starts a sandbox. |
| `petri list` | Shows the running sandboxes. |
| `petri stop <id>` | Closes one sandbox. `petri stop --all` closes all of them. |
| `petri screenshot <id> shot.png` | Saves a picture of a sandbox's screen. |
| `petri reset <name>` | Deletes the disk of a sandbox that keeps its data. |

Every command takes `--json` and then prints one JSON value. On failure it prints `{"error":{"code":"...","message":"..."}}` and exits with 1.

<details>
<summary>Options of <code>petri run</code></summary>

| Option | Meaning | Default |
|---|---|---|
| `--cpus 2` | CPUs the guest gets | 4 |
| `--memory 2G` | Guest memory, at least 512M | 4G |
| `--display 1280x720` | Screen size, from 640x480 to 7680x4320 | 1920x1080 |
| `--cpu-name "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"` | The CPU name programs in the guest see, up to 47 characters | the host's CPU name |
| `--no-net` | No network at all | network on |
| `--headless` | No window | a window |
| `--detach` | Return once the desktop is up and leave the sandbox running | wait until it closes |

`petri run ubuntu --detach --json` returns once the guest's desktop is on screen. The JSON holds the sandbox id, the CPU count, memory and CPU name the guest itself reported, and `start_ms`, the time from start to desktop.

</details>

<details>
<summary>Config files</summary>

`petri run` also takes the path of a TOML file in place of the system name:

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
mode = "nat"          # or "none"
```

Flags on the command line win over the file. With `persist = true` the sandbox's disk is kept under its name until you run `petri reset <name>`.

</details>

<details>
<summary>Privacy and where files go</summary>

`petri` connects to the internet only in `petri setup` (to download QEMU) and `petri image build` (to download the Ubuntu image and its checksums). The Ubuntu image has no crash reporting, no usage statistics and no update checks, and it holds no account or data of yours. With networking on, the guest still makes the normal background connections of a Linux system, such as setting its clock; `--no-net` stops those too.

Everything lives in one folder: `%LOCALAPPDATA%\petribox`. It holds the engine, the images, the disks of sandboxes that keep their data, and a `run` folder for the sandboxes that are running. Set `PETRIBOX_HOME` to use another folder. When `petri` creates the folder, only your Windows account can open it, so other accounts on the PC cannot read your sandboxes or swap the engine or images. QEMU on Windows cannot open files whose path has letters outside the PC's language settings, so `petri` refuses such a folder and asks for one with plain letters. Delete the folder to remove everything.

</details>

## Roadmap

- [x] Ubuntu desktop sandboxes from the command line, on Windows 11
- [ ] Guest agent: copy files in, run commands, record memory and CPU over time, and a network mode that blocks the host and the local network
- [ ] Windows 11 (official evaluation ISO or your own) and Windows XP (your own media)
- [ ] Android
- [ ] Your own installer images: install any system once, set it up your way, make it the default
- [ ] A Petribox window like a single-app sandbox: pick the system (the last choice is remembered), drag files and folders in, close to throw it away
- [ ] Signed updates delivered from this repository's releases
- [ ] macOS hosts, with macOS guests on Apple hardware

## Documentation

The [wiki](https://github.com/KuchiSofts/petribox/wiki) has the full guide: installation, every command with examples, automation with JSON, the security model, troubleshooting and the FAQ. Design notes and measurements live in [`docs/`](docs).

## Contributing

Bug reports, ideas and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems privately as described in [SECURITY.md](SECURITY.md), never in a public issue.

## License

Petribox is licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you state otherwise, any contribution you submit for inclusion is dual licensed as above, without any additional terms or conditions.

QEMU, Ubuntu and the other systems Petribox can download are separate projects under their own licenses. Petribox does not include them.

# petribox

A testing sandbox for developers. It starts a clean, throwaway virtual machine of the operating system you pick. You run your app in it, and when you close the sandbox everything the machine wrote is deleted.

Use it to check that your software installs and runs on a clean system, to watch it for memory leaks or heavy CPU use, or to let a script or an AI coding agent drive tests in a machine that cannot touch your own files.

Status: early development. Ubuntu works today. Windows 11, Windows XP, Android and macOS are planned (see "Plans").

## What you need

- Windows 11, 64-bit, with hardware virtualization turned on in the firmware settings. QEMU uses the Windows hypervisor; `petri setup` checks that it can and, if it cannot, offers to turn on the Windows feature "Windows Hypervisor Platform".
- About 6 GB of free disk space: about 1.2 GB for the virtual machine engine (QEMU) and about 3.6 GB for the Ubuntu image and its download.
- 8 GB of RAM or more. A sandbox takes 4 GB by default.
- An internet connection for the first setup and for building an image. Starting a sandbox needs none.

Linux and macOS hosts are planned. The code builds on them, but they are not tested yet.

## Quick start

Build `petri` from source with Rust (the version is pinned in `rust-toolchain.toml`):

```
cargo build --release
```

The program is `target\release\petri.exe`. Then:

1. `petri setup` checks that this PC can run virtual machines and offers to download QEMU. It asks before it downloads anything.
2. `petri image build ubuntu` downloads the official Ubuntu 26.04 cloud image, checks its SHA-256 sum, and turns it into a small desktop system. This takes 5 to 15 minutes and happens once.
3. `petri run ubuntu` opens a sandbox in a window. Close the window, or run `petri stop`, and the sandbox and everything in it are gone.

Inside the sandbox you are logged in as the user `tester` (password `tester`), and `sudo` works without a password.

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

Every command takes `--json` and then prints one JSON value, which makes `petri` easy to drive from scripts and agents. On failure it prints `{"error":{"code":"...","message":"..."}}` and exits with 1.

### Options of `petri run`

| Option | Meaning | Default |
|---|---|---|
| `--cpus 2` | CPUs the guest gets | 4 |
| `--memory 2G` | Guest memory, at least 512M | 4G |
| `--display 1280x720` | Screen size, from 640x480 to 7680x4320 | 1920x1080 |
| `--cpu-name "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"` | The CPU name programs in the guest see, up to 47 characters | the host's CPU name |
| `--no-net` | No network at all | network on |
| `--headless` | No window | a window |
| `--detach` | Return once the desktop is up and leave the sandbox running | wait until it closes |

`petri run ubuntu --detach --json` returns once the guest's desktop is on screen. The JSON includes the sandbox id, the CPU count, memory and CPU name the guest itself reported, and `start_ms`, the time from start to desktop.

## Config files

`petri run` also takes the path of a TOML file in place of the OS name:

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

## What a sandbox can reach

The sandbox is a full virtual machine under the Windows hypervisor. Programs in it run on their own kernel, with their own disk.

What it cannot reach:

- Your files. No host folder is shared with it.
- Your clipboard, microphone, camera, printers and USB devices.
- The base image. Each sandbox writes to its own temporary disk, and the image file is read-only.
- The controls of the virtual machine. They sit on local sockets in a folder only your user can open, never on a network port.

What it can reach while networking is on, the default:

- The internet, through QEMU's user-mode networking. No host setup or admin rights are needed.
- Machines on your local network.
- Services that listen on your PC, including those bound to `localhost`. QEMU's user-mode networking has no switch to block this. If you are testing something you do not trust, start it with `--no-net`.

A virtual machine is a strong wall, and it is not a proof: a bug in QEMU or in the hypervisor could let a program out. Keep Windows and `petri setup` up to date.

## Privacy

`petri` connects to the internet only in `petri setup` (to download QEMU) and `petri image build` (to download the Ubuntu image and its checksums). The Ubuntu image has no crash reporting, no usage statistics and no update checks, and it holds no account or data of yours. With networking on, the guest still makes the normal background connections of a Linux system, such as setting its clock; `--no-net` stops those too. Paths that `petri` prints show your home folder as `~`.

## Where files go

Everything lives in one folder: `%LOCALAPPDATA%\petribox` on Windows. It holds the engine, the images, the disks of sandboxes that keep their data, and a `run` folder for the sandboxes that are running. Set `PETRIBOX_HOME` to use another folder. When `petri` creates the folder, only your Windows account can open it, so other accounts on the PC cannot read your sandboxes or swap the engine or images. QEMU on Windows cannot open files whose path has letters outside the PC's language settings, so `petri` refuses such a folder and asks for one with plain letters. Delete the folder to remove everything.

If `petri` or the PC crashes, the next `petri list` or `petri stop` cleans up what the dead sandbox left behind.

## Plans

1. Ubuntu, from the command line. Done.
2. An agent in the guest: copying files in and out, running commands, memory and CPU readings over time, and a network mode that blocks the host and the local network.
3. Windows 11 and Windows XP.
4. Android.
5. A launcher window that asks which system to start and remembers the last one, drag and drop of files and folders into the sandbox window, and macOS hosts.

## License

MIT or Apache-2.0, at your choice.

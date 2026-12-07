# Petribox app: design for step 2

Date: 7 December 2026. Builds on [the main design](2026-12-07-petribox-design.md), which still holds wherever this document is silent.

## Intent

Petribox works from the command line today. The owner wants an app anyone can use without reading a manual: open it, pick a system, and get a clean machine in a window, the way Microsoft's Windows Sandbox feels. Getting a system ready must be one click: Petribox downloads it from its official source and trims it on the user's PC. The app must stay light on the CPU and GPU, must not leak memory, and must keep everything that runs inside a sandbox away from the real PC.

## What the owner asked for

In their words, on 7 December 2026:

- "add fully easy to use gui ! with the options to automticlly download and debloat the OS make it super smart ! and super advanced !"
- Earlier the same day: it should look like Windows Sandbox and be very fast; opening the app asks which system to use and remembers the last one; files and folders can be dragged onto the sandbox window to copy them in; files opened inside a sandbox can never affect the real PC; security is rule number 1; light on CPU and GPU; no memory leaks; a user's own installer image, without debloating, as a default; updates from the GitHub repository; never break copyright.

Order: offered three orders, the owner said "you pick". The designer picked the app with Ubuntu fully working, drag and drop, and the network block, in one step. Windows 11, Windows XP, Android and the user's own image appear in the app as their own steps land (issues #4 to #7).

## Goals

1. `Petribox.exe`, a Windows app with no console window. It opens on a system picker with the last system selected. Enter or Start opens it.
2. A system that is not set up yet has a "Download and set up" button. It runs the same pipeline as `petri image build`, with stages, progress, elapsed time, and Cancel.
3. On first run the app makes the PC ready itself: QEMU download (asks first) and the Windows Hypervisor Platform feature (asks first; admin prompt; restart).
4. The sandbox runs inside the app's window: its screen, keyboard and mouse, plus a slim toolbar.
5. Dropping files or folders on the sandbox copies them into the guest's Desktop folder, one way only.
6. Closing the window asks "Close and delete everything in this sandbox?" for a throwaway sandbox, then discards it.
7. A new default network mode, `internet`: the guest reaches the internet and nothing on the user's PC or local network.
8. The toolbar shows the guest's live CPU and memory use, its network mode, and copy progress.
9. Settings: default hardware, network mode, theme (follows Windows), "open my last system right away" (off by default), "check for updates" (on).
10. `petri run` without `--headless` opens the same Petribox window. The app and the command line see and control the same sandboxes.
11. `petri copy <id> <path>...` copies files in from the command line, for scripts and AI agents.
12. When a newer release exists, the app shows a notice with a link to its release page.

## Non-goals for this step

- Windows, XP, Android, macOS and own-image pipelines. Their cards show "Coming soon" and link to the issue.
- Installing updates automatically (issue #9).
- Shared clipboard, audio, USB, shared folders, copying files out of the guest.
- Running commands through the agent, and the monitor reports (rest of issue #3).
- Changing the guest's screen resolution when the window is resized. The screen scales to fit; resizing is a stretch goal if QEMU's VNC server supports it for virtio-vga.
- Several sandboxes in one window. Each sandbox has its own window; the picker can open another.
- The warm spare from the main design.

## Anti-goals

- Any message, device or path that lets a guest read, write or ask for a host file, or reach the host clipboard.
- An app that redraws or uses the GPU while nothing changes on screen.
- Shipping or downloading OS images from anywhere but their publisher, or copying Microsoft's Windows Sandbox name, icon or artwork. "Looks like Windows Sandbox" means the same simplicity: a plain Windows 11 window with the machine in it.
- Network access the user cannot see. The mode is always shown in the toolbar.

## Approaches considered

The owner handed these choices to the designer.

GUI toolkit:

| Option | For | Against |
|---|---|---|
| egui with eframe (picked) | MIT or Apache-2.0 like Petribox; very active (0.38, December 2026); redraws only on input or request, so idle cost is near zero; draws the guest screen as a GPU texture with partial updates; file drop built in; runs on macOS for the later Mac host | Its own widgets, not native ones; the Windows 11 look is a custom theme |
| iced | MIT, Elm-style, used by a desktop environment | Last release a year ago; more work for the same result |
| Slint | Has a Windows 11 style | GPL-3.0 or a royalty-free license that is not open source; does not fit an MIT or Apache project |
| Tauri (web view) | Easy modern look in HTML and CSS | Web view memory; pushing 30 frames a second of guest screen into a web page is slow |
| WinUI 3 through `windows` | The exact native look | Windows only, so the Mac host would need a second app; large and fragile from Rust |

Guest screen:

| Option | For | Against |
|---|---|---|
| QEMU's VNC server on a Unix socket in the run folder (picked) | Standard protocol; incremental updates; a spike on this PC showed QEMU 11.1 serving RFB 3.8 over `-vnc unix:` with security type None | Petribox must include a small VNC client |
| QEMU's SDL window, as today | No new code | Cannot take dropped files; embedding another process's window is fragile |
| Polling QMP `screendump` | Already used for screenshots | Far too slow for a live screen |

Blocking the host and the LAN:

| Option | For | Against |
|---|---|---|
| Petribox's own user-mode network in the supervisor, connected with `-netdev stream` over a Unix socket (picked) | Full control over every connection; no admin rights; works with every program in the guest | The largest new piece of this step; new code that parses guest packets |
| QEMU's user network with `restrict=on` plus a filtering proxy through `guestfwd` | Little code | Programs that ignore proxy settings get no internet |
| A firewall inside the guest | Little code | Root in the guest can remove it, and test programs run as root |
| Windows Firewall rules for QEMU | Enforced by Windows | Needs admin rights; Windows exempts loopback traffic |

## Design

### Pieces

- `petribox-gui`, a new crate that builds `Petribox.exe` (Windows subsystem). It uses `petribox-core` and `petribox-engine-qemu` as libraries for setup and image builds, and talks to sandboxes through the existing control socket, exactly like `petri`.
- `petribox-proto`, a new crate with the agent messages shared by host and guest.
- `petribox-agent`, a new crate that builds a static Linux x86-64 binary. The Ubuntu image build installs it and runs it as the user `tester` (not root) from the desktop session.
- `petribox-core`'s supervisor gains: the VNC display socket, the agent protocol, the user-mode network, the owner process watch, and two control requests (copy in, guest stats).

### Starting a sandbox from the app

1. The app starts a detached supervisor, as `petri run --detach` does, with two new settings: the display is a VNC socket in the run folder instead of a QEMU window, and the app's process id is the owner.
2. The supervisor closes the sandbox when its owner process exits, crashed or not. A throwaway sandbox therefore never outlives its window.
3. The app connects its VNC client as soon as the socket exists, so the user watches the machine boot. An overlay shows "Starting, 6 s" until the guest reports ready.
4. `petri run` without `--headless` does the same, with the app as a viewer for that sandbox. Ctrl+C in the terminal or closing the window ends it.

### The window

Picker (home):

```
+--------------------------------------------------------------+
| [icon] Petribox                                    _  [ ]  X |
+--------------------------------------------------------------+
|  Pick a system                                    [Settings] |
|                                                              |
|  +----------------+  +----------------+  +----------------+  |
|  | Ubuntu 26.04   |  | Windows 11     |  | Windows XP     |  |
|  | Ready          |  | Coming soon    |  | Coming soon    |  |
|  | 2.1 GB, 690 MB |  |                |  | Your own media |  |
|  +----------------+  +----------------+  +----------------+  |
|  +----------------+  +----------------+                      |
|  | Android        |  | Your own image |                      |
|  | Coming soon    |  | Coming soon    |                      |
|  +----------------+  +----------------+                      |
|                                                              |
|  > Hardware: 4 CPUs, 4 GB, 1920x1080, host CPU name          |
|  > Network: Internet only                                    |
|                                          [ Start Ubuntu  ]   |
+--------------------------------------------------------------+
```

A card that is not set up shows "Download and set up (845 MB, about 7 minutes)". While it runs, the card shows the stage, a progress bar, elapsed time and Cancel. Hardware and Network open in place, with the same options as `petri run`.

Sandbox:

```
+--------------------------------------------------------------+
| [icon] Petribox - Ubuntu 26.04 (f1c16c1e)          _  [ ]  X |
+--------------------------------------------------------------+
| Copy in  Screenshot  Keys v  | CPU 12%  RAM 690 MB | Internet |
+--------------------------------------------------------------+
|                                                              |
|                  guest screen, scaled to fit                 |
|                                                              |
+--------------------------------------------------------------+
```

The look: native Windows 11 title bar with the Petribox icon, Segoe UI Variable, Petribox teal as the accent, light or dark following Windows. The toolbar is one 36 px row; the guest screen fills the rest.

### Guest screen, keyboard, mouse

- RFB 3.8 with security type None. The socket sits in the user-only run folder, like QMP.
- Encodings: Raw, CopyRect, DesktopSize, QEMU extended key events (scancodes, so any host keyboard layout works) and QEMU's pointer type change. 32-bit pixels uploaded to one GPU texture, changed rectangles only.
- The app requests incremental updates and repaints only when one arrives or the user acts.
- The screen scales to fit and keeps its aspect ratio; a toolbar toggle shows it at actual size.
- Keys go to the guest while its screen has focus. "Keys" sends what Windows keeps for itself: Ctrl+Alt+Del, the Windows key, Alt+Tab.
- Mouse positions are absolute; the image already has a USB tablet device.

### Drag and drop

- Drop files or folders anywhere on the sandbox view, or use Copy in.
- They land in `/home/tester/Desktop`. A name that exists gets " (2)", " (3)" and so on.
- Symbolic links and junctions inside dropped folders are skipped and listed afterwards, so a drop never pulls in content the user did not see.
- Before copying, the supervisor asks the agent for free space and refuses a drop that does not fit.
- The toolbar shows progress and Cancel. A cancelled file is removed in the guest.
- The supervisor reads the host files and sends them; the agent has no message that asks for a host file.

### Agent protocol

- Frames: a 4-byte big-endian length, then the payload. A frame is at most 1 MiB. Control messages are small serde-encoded structures; file data travels in chunk frames. The exact encoding is the builder's call.
- Guest to host: `Hello { version, facts }` (replaces the READY line), `Stats { cpu_percent, mem_used_kb, mem_total_kb, disk_free_kb }`, `Ok`, `Error { code }`.
- Host to guest: `StatsRequest`, `CopyBegin { name }`, `MakeDir { path }`, `FileBegin { path, size }`, `FileChunk`, `FileEnd { sha256 }`, `CopyCancel`.
- The agent accepts only relative paths made of normal components (no `..`, no root, no NUL, no Windows drive letters) and writes under the Desktop folder only. It writes each file to a temporary name and renames it after the checksum matches.
- The supervisor parses every guest frame strictly, caps guest text at 64 KiB per message, and filters anything shown to the user to printable text, as it does for the CPU name today.
- An image from step 1 still sends only the READY line. The supervisor keeps accepting it, and the app then disables copy-in and says "Rebuild the Ubuntu image to copy files in".

### Network modes

| Mode | Reaches | How |
|---|---|---|
| `internet` (new default) | Public internet addresses | Petribox's user-mode network |
| `none` | Nothing | No network card |
| `host` | Internet, this PC including `localhost`, the LAN | QEMU's user network, as in step 1 |

- The user-mode network runs in the supervisor and talks to QEMU through `-netdev stream` on a Unix socket in the run folder. It gives the guest DHCP, DNS (answered from the host's resolver), and TCP and UDP to public IPv4 addresses. It is IPv4 only in this step; the guest gets no IPv6 route.
- It refuses, at connect time and for every packet: 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/4, 240.0.0.0/4, 255.255.255.255, and every address of the host's own interfaces. Checking the address at connect time means a DNS name that resolves to a private address is refused too.
- Limits: 256 connections per sandbox, a bounded buffer per connection, idle timeouts. No `unsafe` code in it.
- The CLI takes `--net internet|none|host`; `--no-net` stays as `--net none`. A config file's `mode = "nat"` from step 1 now means `internet`, the safe reading; `host` must be written out. The app shows `host` with a warning that the sandbox can reach this PC.

### Settings

`settings.toml` in the data folder holds the last system, the last hardware and network per system, theme, "open my last system right away" and "check for updates". A file that cannot be read is renamed to `settings.toml.bad` and defaults are used.

### Getting a system ready

- Card states: not set up, setting up, ready, failed (with the build log's last lines and "Try again").
- Progress: bytes for the download, then named stages with elapsed time and the expected range, since the install stage has no percentage.
- Cancel and a failed build delete the partial files, in the app and in `petri image build` alike. This also fixes issue #15.
- Ready cards have a menu: Rebuild, Remove, Show build log.

### Updates

When the app opens, at most once a day, it asks `https://api.github.com/repos/KuchiSofts/petribox/releases/latest` for the newest version, with the user agent `Petribox/<version>` and nothing else. A newer version shows a notice that opens the release page in the browser. Nothing is downloaded or installed. Settings can turn this off, and the README's privacy section lists it.

### Security review of the new surfaces

1. VNC socket: user-only folder, no network port; same trust as QMP today.
2. Agent channel: guest-controlled bytes, strictly parsed, length-limited, never used as host paths; no host-file request exists.
3. User-mode network: new code fed by guest packets. Safe Rust only, fuzz targets for frame and packet parsing, resource limits, and the refused ranges above.
4. Copy-in: no link following on the host, path checks on both sides, guest writes confined to Desktop.
5. Clipboard stays unconnected.
6. Owner watch: a crashed app cannot leave a throwaway sandbox running.

### Budgets

Measured on the reference PC (Ryzen 9 7950X, Windows 11):

- App with an idle sandbox: under 1% of one CPU core, and no redraws while the guest screen does not change.
- App memory: under 200 MB with a 1920x1080 guest.
- Guest screen: at least 30 frames a second for a full-screen animation at 1920x1080.
- Copy-in: at least 30 MB/s.
- Leaks: 30 minutes with a busy guest screen and repeated drops; the app's private bytes grow by less than 1 MB per minute after warm-up.
- Start: the app adds under 300 ms to a sandbox start.

### Testing

- Unit tests: the VNC client against recorded byte streams; agent frames; path checks; the network policy's address ranges; settings load and recovery.
- UI tests with `egui_kittest`: picker states, the setup flow, the toolbar, simulated drops, the close confirmation.
- Fuzzing: agent frames, Ethernet, IPv4, TCP, UDP, DHCP and DNS parsing.
- Real VM, ignored by default like step 1's: the guest fetches a public HTTPS page in `internet` mode; a test server on host loopback and one on a LAN address are unreachable; `host` mode reaches loopback; a dropped folder appears on the guest's Desktop with matching checksums; closing the window removes the run folder; killing the app ends the sandbox.
- Budget checks scripted in `xtask`.

## Calls made after the builder check

The owner handed these choices to the designer ("you pick"). Each can be changed before planning.

1. Sandboxes that keep their data. The app can start a config file with `persist = true` (File, Open config). Closing its window shuts the guest down cleanly and keeps the disk, as `petri stop` does, and asks nothing. If the app crashes, the owner watch also shuts a kept sandbox down cleanly; it never discards a kept disk. Only throwaway sandboxes are discarded.
2. One owner, any number of viewers. Every sandbox gets a VNC socket, headless or not, so a window can be attached later. The owner is the process that started it: the app for the picker, the `petri` process for `petri run` in the foreground. `petri run --detach` has no owner, as today. The picker lists running sandboxes, including ones started by the command line or an agent, with "Open window". A viewer window that closes or crashes does not end a sandbox it does not own; closing it asks "Close the window only, or close the sandbox too?". QEMU's SDL window is removed.
3. Scope against the main design's step 2. This step delivers the app, copy-in, guest CPU and memory, and the network block. Running commands, the monitor report, `petri mcp`, the idle timeout and copy-out stay in a following step under issue #3. `petri copy <id> <path>...` replaces the planned `copy-in`, with the guest Desktop as the target; a `--to <guest folder>` option can come with that later step.
4. Packaging. Releases stay a zip with `Petribox.exe` and `petri.exe` side by side, built by the existing release workflow; no installer in this step. The supervisor stays in `petri.exe`. The app starts it as `petri.exe supervise` from its own folder with no console window, and shows a clear error if `petri.exe` is missing. The update check compares the crate version with the latest published release tag; drafts are not visible to it, so nothing is offered until the owner publishes a release.

## Left to the builder

- Exact layout, spacing and colors within the sketches above.
- The agent's wire encoding, and how the agent starts in the session.
- Whether the user-mode network uses `smoltcp` or its own small TCP/IP code.
- Texture upload details, and whether to show progress on the taskbar button.
- How the agent is cross-compiled for Linux from Windows.

## Risks

1. The user-mode network is the largest piece. If the first tasks show it cannot meet the budget or the security bar in this step, the owner decides between shipping the app with `host` as the default and a visible warning, or holding the app until the network is ready.
2. Raw VNC frames at 1920x1080 may not reach 30 frames a second. The fallback is a compressed encoding QEMU offers, such as ZRLE or Tight.
3. Building the static Linux agent on Windows needs a linker setup the project does not have yet. The first task proves it.

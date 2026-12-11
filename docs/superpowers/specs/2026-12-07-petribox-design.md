# petribox design

Date: 2026-12-07
Status: draft, waiting for the owner's approval

`petribox` and the command name `petri` are working names.

## Intent

A developer has built an app and wants to know whether it works on other operating systems: Windows 11, an old Windows such as XP, Ubuntu, Android, macOS. They want to catch bugs, memory leaks and heavy CPU use on each one, and they don't want to maintain a set of long-lived VMs to do it.

petribox opens a clean virtual machine of the chosen OS in a window, the way Windows Sandbox does for Windows. The developer, or an AI coding agent such as Claude Code, copies the app in, runs it, looks at the screen and reads CPU and memory numbers. Closing the sandbox deletes everything it wrote, unless that sandbox's config says to keep it.

## Decisions the owner made

- Written in Rust, kept as a source project in git.
- Works like Windows Sandbox, with a choice of guest OS.
- Closing a sandbox discards its data unless the user configured it to persist.
- Claude Code can control a sandbox to run tests.
- The purpose is testing a developer's own software: correctness, memory leaks, CPU load.
- "Fake hardware" is wanted so an app can be tested as if on other machines.
- No personal or private data may leak, in the repo or at run time.
- Priorities: fast start, small footprint, easy to use.
- Sandboxes have internet access by default.
- Every guest OS image is stripped down as far as it will go: no bundled apps, stores, updaters or background services that a test does not need.
- Commits carry the GitHub account `KuchiSofts` through its GitHub no-reply address.

Added by the owner on 7 December 2026, while step 1 was being built:

- Security comes first. Software that is installed or opened inside a sandbox must not be able to change, read or reach the real PC.
- Files and folders can be dragged onto a sandbox window, which copies them into the guest.
- Opening the app asks which OS to start and offers the last one used first.
- The project has a GitHub repository under the `KuchiSofts` account, with issues, pull requests and discussions, kept to a professional standard. Everything written there is in plain English.

Everything else in this document is the designer's proposal. The choices the owner is most likely to care about are listed under "Designer's calls" at the end.

## Goals

1. One command starts a clean guest desktop of the chosen OS. Later, one click.
2. Throwaway by default. Keeping data is opt-in per sandbox.
3. Guests on a Windows host: Ubuntu, Windows 11, Windows XP, Android. On a Mac host, later: macOS and the iOS Simulator.
4. A hardware profile per sandbox: CPU count, RAM, CPU name, screen size, and phone model for Android.
5. An agent can drive a sandbox end to end: start, stop, run commands, copy files, take screenshots, click, type, read metrics.
6. A monitor records CPU and memory per process and flags steady memory growth.
7. No personal data in the repository, and no host data inside a guest unless the config puts it there.
8. Nothing runs in the background when no sandbox is open.

## Non-goals for version 1

- Emulating a different chip (ARM, RISC-V, old Intel). Guests run on the real CPU at full speed, which is also what makes CPU and memory numbers meaningful.
- macOS or iOS guests on PC hardware. See constraints.
- Making a sandbox indistinguishable from a physical machine. The CPU name can be changed; software that looks harder will still see a VM.
- 3D acceleration in QEMU guests. Android gets the host GPU through Google's emulator.
- Live shared folders and a shared clipboard. Files move by explicit copy.
- A Linux host. The design leaves room for one.
- A promise of perfect containment. Since 7 December 2026 the owner requires that software in a sandbox cannot affect the host, and "Host protection" below says how. The wall is a hardware virtual machine. That is strong, and it cannot be proved flawless: a bug in QEMU or in the hypervisor could cross it. The user guide lists what is blocked and what is not, and claims nothing beyond that list.

## Anti-goals

The project has failed, even if everything else works, when any of these happen:

- A commit, log, test fixture or doc contains a real name, email address, user path, machine name or license key.
- A throwaway sandbox leaves guest data on the host after it closes.
- A guest can read host files or the clipboard without the config saying so.
- The tool contacts any server on its own. No telemetry and no update checks.

## Constraints

These come from web research done on 2026-12-07. Re-check a source before relying on it.

- The first host is Windows 11 Pro with Hyper-V on, so every engine has to sit on the Windows Hypervisor Platform (WHPX) or Hyper-V's own API.
- WHPX needs the optional Windows feature "Windows Hypervisor Platform". It is separate from Hyper-V, and turning it on takes admin rights and one reboot.
- QEMU with WHPX runs Ubuntu, Windows 11 and XP and is controlled over QMP. It cannot save or restore a running VM, because migration is blocked under WHPX ([source](https://gitlab.com/qemu-project/qemu/-/blob/master/target/i386/whpx/whpx-all.c)). It has no TPM emulation on Windows hosts, and OpenGL passthrough crashes.
- The Hyper-V HCS API, which Windows Sandbox uses, can restore saved state. It takes UEFI guests only, needs admin or Hyper-V Administrators rights, cannot set a CPU name, and its display channel is undocumented ([schema](https://learn.microsoft.com/en-us/virtualization/api/hcs/schemareference)).
- OpenVMM has no released binaries, calls its interface unstable, and restores a snapshot only once ([docs](https://openvmm.dev/guide/user_guide/openvmm/snapshots.html)).
- Android: Google's emulator is the only maintained option on Windows and supports WHPX ([docs](https://developer.android.com/studio/run/emulator-acceleration)). Its license must be accepted by the user and forbids redistribution ([terms](https://developer.android.com/studio/terms)). Android-x86 has had no release since 2021, BlissOS images are paused, and Cuttlefish needs a Linux host.
- QEMU's guest agent has no per-process metrics and no current build for XP ([reference](https://www.qemu.org/docs/master/interop/qemu-ga-ref.html)). Current Rust toolchains do not target XP (from memory, verify).
- Licenses: QEMU is GPLv2, so it is downloaded and run as a separate program, never bundled or linked. Windows installer ISOs and product keys come from the user. Android images come from Google after the user accepts Google's terms.
- macOS guests run only on Apple silicon Macs through Virtualization.framework, two at a time at most ([docs](https://developer.apple.com/documentation/virtualization)). macOS 26 was the last release for Intel-type chips.

## Approaches

1. One Rust core with a separate engine per OS family. QEMU for Ubuntu, Windows 11 and XP; Google's emulator for Android; Virtualization.framework on a Mac later. It covers every guest on the list and gives documented screenshots and input through QMP. Its weakness is start time: QEMU on Windows can only cold boot.
2. Hyper-V HCS first. It has the fastest start, through saved-state restore. It loses XP and CPU names, needs elevated rights, and makes agent control depend on an undocumented display channel.
3. OpenVMM. It is Rust and MIT-licensed and has snapshots, but the project says its interface is unstable and it publishes no binaries.
4. Writing a VM engine from scratch on WHPX. Rejected: device emulation, firmware and graphics are years of work.

Picked: approach 1, by the designer, because the owner left engine choice open and it is the only one that covers every guest and the agent-control goal. Approach 2 stays available as a "fast lane" engine for UEFI guests behind the same interface. Step 1 measures start time. If the median start for Ubuntu stays over 10 seconds, the owner decides whether to build the fast lane.

## Architecture

### Overview

```
Claude Code -- MCP over stdio --+
developer   -- petri command -----+
                                v
                  supervisor (one process per sandbox)
                  |- engine: QEMU | Android emulator | Mac framework (later)
                  |- control: screenshots, mouse, keyboard
                  |- agent link: run commands, copy files, per-process samples
                  '- run folder: throwaway disk, deleted on close
```

There is no daemon. Each sandbox has its own supervisor process, `petri supervise`, which lives exactly as long as the VM. `petri run` starts one and stays attached, so Ctrl+C in the terminal closes the sandbox. `petri run --detach` and the MCP server start one detached, so a sandbox survives an MCP reconnect. Other `petri` commands and the MCP server find running supervisors through the run folder and talk to them over a Unix domain socket inside it, which only the current user can open.

A detached sandbox closes itself after 30 minutes without a command from any client. The timeout is configurable, and 0 turns it off. It is built in step 2, when clients have commands to send. Sandboxes started through MCP open a window by default so the owner can watch the agent work; headless is opt-in.

### Workspace layout

A Cargo workspace, one job per crate:

- `petribox-core`: config, sandbox lifecycle, image store, the engine interface, run-folder cleanup.
- `petribox-engine-qemu`: builds the QEMU command line, speaks QMP.
- `petribox-engine-android`: drives Google's emulator.
- `petribox-proto`: message types shared by host and guest agent.
- `petribox-agent`: the guest agent binary.
- `petribox-monitor`: sample storage, the growth check, reports.
- `petribox-cli`: the `petri` binary, including `petri mcp`.
- `petribox-gui`: the launcher window (step 5).

The engine interface is a pair of traits: an engine launches a VM from a spec, and a running VM offers wait-until-ready, screenshot, pointer and key input, an optional agent channel, and shutdown. Each engine reports its capabilities (agent support, CPU name support, snapshot start) so the rest of the code never checks which engine it has.

### Sandbox lifecycle

1. Merge the config file and command-line flags into a VM spec.
2. Create a run folder with a lock file and a copy-on-write disk overlay on top of the read-only golden image.
3. Start the engine inside a Windows job object set to kill its processes when the supervisor exits.
4. Wait for the guest's ready signal and print the start time.
5. Copy files in, run the startup command, start the monitor.
6. Close on any of: guest shutdown, window closed, `petri stop`, Ctrl+C, the idle timeout, supervisor exit.
7. Stop the engine and delete the run folder.
8. On every start, delete run folders whose lock is no longer held. This covers crashes and power loss.

A persistent sandbox has `persist = true` and a name. Its overlay lives in a named folder outside the run folder and is reused on the next start. `petri reset <name>` deletes it.

### Config file

One TOML file per sandbox, playing the role of a Windows Sandbox `.wsb` file. Every field is optional except `os`.

```toml
os = "ubuntu"            # ubuntu | windows11 | windowsxp | android
persist = false

[hardware]
cpus = 4
memory = "4G"
cpu_name = "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"
display = "1920x1080"

[network]
mode = "nat"             # nat | none

[[copy_in]]
from = "./target/release/myapp"
to = "/home/tester/myapp"

[startup]
run = "/home/tester/myapp --smoke-test"

[monitor]
watch = ["myapp"]
interval_ms = 1000
report = "./petribox-report"
```

### Networking

Networking is on by default, as the owner decided and as in Windows Sandbox. It uses QEMU's user-mode networking, so the guest reaches the internet without any host setup or admin rights. `mode = "none"` or the `--no-net` flag turns it off.

With networking on, the guest can also reach the local network and services listening on the host. The user guide says this plainly. Step 1 checks whether the pinned QEMU can block the host's loopback address in this mode; if it can, that block is on by default and a config field lifts it for tests that need a server on the host. An internet-only mode that also filters local-network addresses is a possible later addition.

### Host protection

The owner's rule since 7 December 2026 is that security comes first: nothing that runs in a sandbox may change, read or reach the real PC. This section is the designer's reading of that rule.

What holds from step 1 on:

1. A guest is a full virtual machine under the host's hypervisor. It has no host folders, clipboard, microphone, camera, USB devices or printers.
2. Its disk is an overlay on a read-only image, and a throwaway sandbox deletes the overlay when it closes.
3. The control sockets live in a folder only the current user can open, and no guest device leads to them.
4. QEMU runs as the normal user, never with admin rights, and is killed with its supervisor.

What does not hold yet: with networking on, a program in a guest can open connections to services that listen on the host's loopback address and to other machines on the local network. Step 1 found that the user-mode networking of the pinned QEMU has no switch for either (`docs/engine-notes.md`).

Closing that gap is required before the first release. The default network mode then lets a guest reach the internet and nothing on the host or the local network, and a config field lifts the block for tests that need a server on the host. The likely way is a small network helper of our own that QEMU connects to over a socket in the run folder and that refuses loopback, private and link-local addresses. Its design is written and approved before it is built. Until it exists, the user guide says what a guest can reach, and `--no-net` cuts all of it.

Copying files in, including by dragging them onto the window, goes one way: from the host into the guest, as a copy. Nothing in a guest can ask for a host file.

### QEMU engine

- Ubuntu and Windows 11: `q35` machine, WHPX acceleration, UEFI firmware, virtio disk and network, a USB tablet for absolute pointer positions, and a virtio-serial port for the agent.
- Windows XP: `pc` machine, BIOS, IDE disk, an emulated network card XP has a driver for, standard VGA, USB tablet.
- The display is QEMU's own SDL window, or no display for headless agent runs. A custom viewer waits for the GUI step.
- QMP and the agent port are attached to Unix domain sockets in the run folder. See "Control-channel safety".
- The guest clock starts in UTC.

### Android engine

Wraps Google's emulator: creates a device from a named phone profile, starts it with WHPX and the host GPU, and discards state on exit. Control goes through adb and the emulator's gRPC interface. The tool downloads the emulator and system image from Google at setup time, after showing Google's license for the user to accept, and never mirrors them. Details get their own design pass at step 4.

### Mac engine (later)

Virtualization.framework through the `objc2-virtualization` crate, for macOS and Linux guests on Apple silicon. It supports saved-state restore from macOS 14, so fast start is available there. The iOS Simulator is driven through `xcrun simctl` and runs simulator builds of the developer's own app. The core stays host-neutral so this fits: no Windows-only types outside the engine crates and a small OS layer for pipes and job control.

### Start speed

1. Golden images are built once with autologin, the agent installed and unneeded services off.
2. Each run only creates a small overlay file, so there is no copying.
3. Linux guests can boot the kernel directly and skip firmware and bootloader.
4. Step 5 can add an opt-in warm spare: while the launcher is open, it keeps one hidden, paused sandbox of the last-used OS ready. This costs that VM's RAM while idle.
5. The HCS fast lane, if the step 1 measurement calls for it.

### Control: screen, mouse, keyboard

- Screenshot: QMP `screendump` as PNG.
- Mouse: QMP `input-send-event` with absolute coordinates.
- Keyboard: QMP key events. Typing text maps characters to keys for a US layout, which the golden images use.
- Android uses the adb and gRPC equivalents behind the same interface.

### Guest agent

A small Rust program inside the guest, talking to the supervisor over the virtio-serial port, so it works with networking off.

- Functions: hello with version and ready signal, run a command with streamed output and exit code, write and read files, list processes, sample per-process CPU time and memory.
- Builds: Linux x86-64 (static) and Windows 10/11 x86-64.
- It starts in the autologin user's desktop session so launched apps appear on screen. The test user can elevate without a prompt (passwordless sudo on Linux, UAC prompts off on Windows), because installers need it and the sandbox is disposable.
- Messages are length-prefixed and versioned. The encoding is the builder's choice.
- Windows XP has no agent in version 1. It gets screen and input control, and files go in on a generated ISO attached as a CD drive. An XP agent would be a separate small C program over the serial port.

### Monitor

- The agent samples each watched process on an interval: CPU time, resident memory (private bytes on Windows), thread count. It also samples system totals.
- The supervisor keeps samples in memory. It writes a report (JSON lines plus a short summary) only when the config or a flag names a report folder.
- CPU: average and peak per process, and a flag when the average stays above a threshold.
- Memory growth: after a warm-up, fit a line to a process's memory samples. Flag "steady growth" when the slope is above a threshold and the fit is tight over a minimum window. Defaults: 1 MB per minute, R² of 0.8, 5 minutes. All three are configurable.
- The growth flag is a hint about where to look. Confirming a leak takes a real tool (Valgrind, heap profilers), which the developer can run in the guest through the agent.
- Numbers are relative to the sandbox's assigned CPUs and are comparable only between runs on the same hardware profile.
- Android reads per-app numbers through adb.

### Hardware profiles

- `cpus`, `memory` and `display` map straight to engine settings. Defaults: 4 CPUs, 4 GB RAM, 1920x1080.
- `cpu_name` sets the CPU brand string the guest reads. Recent QEMU answers CPUID from its CPU model under WHPX, so this should work. It is the first thing step 1 checks, before any other code is written.
- If it does not work, the engine reports CPU names as unsupported and the tool says so when one is requested. Turning acceleration off and patching QEMU are both ruled out. The builder then stops and brings the options to the owner, because fake hardware is an owner decision.
- Named CPU models that hide newer instruction sets are offered where WHPX allows them.
- Changing the CPU vendor (AMD shown as Intel or the reverse) is marked experimental, because guests choose code paths by vendor and can crash.
- A few named presets ship with the tool, for example a 2-core 4 GB laptop.
- The name changes; the real speed does not. Capping CPU speed through the job object is a possible later addition.

### Images and setup

- Data lives in a per-user data folder, overridable with `PETRIBOX_HOME`: `engines/`, `images/`, `sandboxes/` for persistent disks, and `run/`.
- `petri setup` finds an installed QEMU or downloads a pinned build and checks its SHA-512 against a sum built into Petribox.
- Every image is stripped down. The rule is the same for each OS: keep the kernel, the real desktop shell, a terminal and a file manager, and remove or switch off everything else. Each build measures the image's size on disk and its idle memory use, stores both in the image's manifest, and warns when a budget is exceeded.
- `petri image build ubuntu` downloads the official Ubuntu cloud image for the current LTS, verifies its checksum, and boots it once with a cloud-init seed. The seed installs the Ubuntu desktop session without recommended packages, the agent and the `tester` autologin user. It removes snapd, the updater, crash reporting, printing, Bluetooth and the boot splash, masks timers and wait-online units, and turns desktop animations off. A second boot lets first-login setup finish, then the image is compacted and sealed as the golden image. Budgets: 5 GB on disk, 1 GB of memory in use when idle.
- Windows 11 (step 3): no bundled store apps, OneDrive, widgets, search indexing or telemetry, and Windows Update and Defender scanning are off. Windows XP (step 3): installed without optional components. Android (step 4): the plain AOSP system image without Google apps.
- `petri image build windows11 --iso <path>` runs an unattended install with a local `tester` account, virtio drivers and the agent. The TPM and Secure Boot checks are skipped with the documented setup registry values, because QEMU on Windows has no TPM.
- `petri image build windowsxp --iso <path> --key <key>` runs an unattended install. The key is used for that install and is never written to logs, config or the repo.
- `petri image build android` is covered under the Android engine.
- Rough sizes after stripping (estimates): Ubuntu 5 GB, Windows 11 12 GB, Android 6 GB, XP 1.5 GB.

### Command line and MCP

```
petri setup
petri image build <os> | list | remove <os>
petri run <os | config.toml> [--cpus N] [--memory SIZE] [--cpu-name TEXT] [--display WxH]
                           [--no-net] [--headless] [--detach]
petri list
petri exec <id> -- <command>
petri copy-in <id> <host-path> <guest-path>
petri copy-out <id> <guest-path> <host-path>
petri screenshot <id> <file.png>
petri metrics <id>
petri stop <id> | --all
petri reset <name>
petri mcp
```

Every command takes `--json`.

`petri mcp` is an MCP server on stdio built with the `rmcp` crate, pinned to one major version. Its tools mirror the commands: list images, start, stop, list, wait until ready, exec, copy in, copy out, screenshot, mouse, key, type, metrics, report. Screenshots come back as image content.

### Privacy rules

Repository:

- Commits use a repo-local identity and never the global one: the name `KuchiSofts` and the address `32385966+KuchiSofts@users.noreply.github.com`. No other name or address of the owner appears anywhere in the repo. The privacy check allows `users.noreply.github.com` and `example.com` addresses only.
- `.gitignore` covers images, run folders, reports, local config files and `.claude/settings.local.json`.
- Code, tests, fixtures and docs contain no absolute user paths, user names, machine names or keys. Tests use temp folders.
- A `privacy-check` command scans tracked files and staged changes for user-profile paths, email addresses outside an allowlist, and product-key patterns. It runs as a pre-commit hook and in the test suite.

Run time:

- Every guest uses the account `tester` and the host name `sandbox`. No host user name, machine name, serial number or hardware ID is passed in. The guest clock is UTC.
- A guest gets no host folders, clipboard, microphone, camera, USB devices or printers. Version 1 has no code for any of them.
- Files enter a guest only through `copy_in` entries or copy commands that name them.
- Through MCP, copy sources and destinations must be inside the folder the server was started in, or inside extra roots listed in config. Paths are resolved before the check so links cannot escape.
- No MCP tool runs a host command or reads a host file outside those roots.
- Logs hold no file contents and write the user's home folder as `~`.
- The tool makes network requests only during `setup` and `image build`, to fixed vendor addresses, with a generic client name.
- Closing a throwaway sandbox is a normal file delete. It does not shred disk blocks, and the host's page file is outside the tool's control. The docs say so.

### Control-channel safety

QMP can make QEMU read and write host files, so a guest must never be able to reach it. QMP, the agent port and the supervisor's own channel are Unix domain sockets inside the run folder, and the run folder's permissions are cut down to the current user when it is created. None of them listens on TCP, because a guest on user-mode networking can reach the host's loopback address. If a socket turns out not to work for some channel, the fallback has to block guest access to the host before it is accepted.

## Build order

Each step gets its own implementation plan. The first plan covers step 1 only.

1. Engine and Ubuntu. `setup`, `image build ubuntu`, `run`, `list`, `stop`, `reset`, `screenshot`, hardware flags, throwaway cleanup, persistent sandboxes, crash sweep, the privacy check and repo hygiene. A small unit in the image sends the ready signal until the agent exists. Done when: an Ubuntu desktop opens logged in as `tester`; closing it leaves no run folder; the guest shows the requested CPU count, RAM, screen size and CPU name; the start time is measured as defined below. Rough effort: 1 to 2 days of agent-driven work.
2. Agent, MCP, monitor and the idle timeout on Ubuntu. Done when Claude Code can start a sandbox, copy a program in, run it, take a screenshot, click, type and read a metrics report with a growth flag on a deliberately leaking test program. Rough effort: 2 to 3 days.
3. Windows 11 and XP. Rough effort: 2 to 3 days, most of it unattended-install trial runs.
4. Android. Rough effort: 1 to 2 days.
5. Launcher window with an OS picker and the warm spare, then the Mac engine. The Mac engine needs a Mac to build and test on.

The owner's additions of 7 December 2026 land in these steps, and each is designed in its step's plan:

- The network block of "Host protection" is the first part of step 2.
- Step 2's agent does the copying behind drag and drop. `petri run` with no OS named asks which one in a terminal, with the last one used first, and uses the last one when there is no terminal.
- Step 5's OS picker remembers the last choice. The sandbox window becomes our own in step 5, because QEMU's window cannot take dropped files; dropped files and folders are copied into the guest's desktop folder.
- The GitHub repository is created when step 1 has passed its review and the privacy check: readme, license, security policy, contributing guide, issue and pull request templates, CI and Discussions.

Start time is measured from the supervisor process starting to the guest's ready signal, which fires once the `tester` desktop session is up. The run uses a window, the default hardware profile and a golden image with the desktop already trimmed. One run is thrown away to warm the disk cache, then the median of 10 is recorded. If the median is over 10 seconds, the builder adds direct kernel boot and measures again. If it is still over, the builder reports the numbers and the owner decides whether the HCS fast lane is worth its costs (elevated rights, no CPU name, an undocumented display channel) before step 3.

## Testing

- Unit tests: config parsing and merging, QEMU command lines as snapshot tests, a QMP client against a fake server, agent protocol round trips over in-memory pipes, the growth check on synthetic series, cleanup and crash sweep on temp folders, path-root checks for MCP.
- Integration tests that boot a real VM need QEMU and a golden image, so they are marked ignored by default and run on the developer's machine.
- The privacy check runs with the unit tests.
- No hosted CI until the owner chooses where the repo lives.

## To verify in step 1

- First: `model-id` reaches the guest under WHPX on the QEMU version pinned.
- QEMU on Windows accepts Unix domain sockets for QMP and virtio-serial.
- Whether user-mode networking can block the host's loopback address.
- Pause and resume work under WHPX (needed for the warm spare).
- Which display device is fastest without OpenGL.
- Actual start times.

## Left to the builder

- Agent message encoding, error types, crate-internal structure.
- Async runtime and logging crates.
- How Ubuntu's desktop is trimmed for boot time.
- The exact pinned QEMU version and download source.
- Preset hardware profiles beyond the example.

## Designer's calls

The owner did not decide these. Overrule any of them.

1. Version 1 has no chip emulation; fake hardware means CPU count, RAM, CPU name and screen size.
2. macOS and iPhone testing exist only on a Mac host.
3. Windows XP has no monitor and no command execution in version 1.
4. With networking on, the host's loopback address is blocked when QEMU allows it, and a config field lifts the block.
5. No live shared folders or clipboard; files are copied in and out.
6. Test accounts can elevate without a prompt.
7. The memory-growth check is a hint with the defaults given above.
8. The 10-second start target and the way start time is measured.
9. The project license is MIT or Apache-2.0, the usual Rust pairing.
10. No daemon; the warm spare is opt-in and tied to the launcher.
11. Sandboxes started by an agent open a window by default and close after 30 idle minutes.
12. If the CPU name cannot be set at full speed, the feature is reported as unsupported; acceleration is never turned off for it.
13. The Ubuntu image keeps its real desktop (GNOME), because apps behave differently on other desktops. Everything around it is stripped.
14. The image budgets: 5 GB on disk and 1 GB of idle memory for Ubuntu. Going over is a warning with the measured numbers.

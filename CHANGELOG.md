# Changelog

All notable changes to Petribox are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.4] - 2026-12-15

### Changed

- Updates are faster: `petri update` and the app's Install button download
  only the programs that changed, all at the same time. If an update
  stops, the programs that finished downloading are not downloaded again
  the next time. Every program is still checked against the release's
  checksums and, with the GitHub CLI, its build attestation.
- Windows 11 sandboxes are ready in about 13 s instead of 22.5 s (median
  of five starts on a new image). The sign-in task now starts the guest agent directly
  instead of through Windows PowerShell, which was slow to start while the
  desktop signed in. The agent has no window and starts again on its own.
  Rebuild the Windows 11 image to get this.

### Fixed

- The advice to rebuild an image when its guest agent is missing or too
  old no longer names Ubuntu for a Windows sandbox.
- Releases are titled "Petribox 0.1.4", without the tag's "v".

## [0.1.3] - 2026-12-15

### Added

- New Windows 11 and Ubuntu images come with VLC Redesign 0.9.8 as the
  player for videos and music. The installer and the Ubuntu package are
  checked against SHA-256 sums pinned in Petribox before they are used.
  The player checks for no updates and fetches nothing on its own.
- Share a saved Ubuntu sandbox: **Share...** in the app or `petri export` saves it
  as one `.petribox` file, and **Open shared...** or `petri import` opens
  one on another PC. An opened file is checked before its disk is used: its
  checksum, and that the disk points at no file of this PC. See
  [docs/sharing.md](docs/sharing.md).

### Fixed

- Restarting a sandbox from inside now works: the sandbox comes back with
  its files, in about 30 seconds for Windows and 12 for Ubuntu. Before, a
  Windows sandbox stayed on "Display output is not active" (issue #67).
- The "Install your own system" dialog scrolls in a short window, so
  Start install no longer falls below the window edge (issue #56).
- A new Windows sandbox no longer gets busy about two minutes after it
  starts. The Windows Update orchestrator and its repair service woke up
  then and used one to two CPU cores for about a minute; they and their
  scheduled tasks are now turned off, along with Store and Edge updates.
  Rebuild the Windows 11 image to get this.
- Windows sandboxes no longer offer AVX through CPUID while it cannot be
  used. Programs that check only the AVX2 bit crashed at start; one of
  them was the VLC Redesign installer ("Runtime error 255").
- `petri exec` no longer gives up on a program that prints nothing for 30
  seconds: the sandbox's "still running" notes were never sent, so the
  command timed out and the program was ended.

### Changed

- The sandbox window's toolbar has Windows' own icons in front of each
  tool and one quiet button style, and its network badge uses the
  picker's names ("Internet only", "No network", "Host & LAN"). In a
  narrow window the tools show their icons alone, so a copy's progress
  no longer runs under the status badges.
- A cleaner system picker: each system has a round badge in its own color,
  the selected card is tinted, the card menu is quieter, and systems that
  are not there yet are one line of links under the cards instead of a row
  of empty cards. The arrow keys skip them.

## [0.1.2] - 2026-12-14

### Added

- The app installs updates itself: Install on the update banner, then
  Restart now. Setup and start wait while it runs, a check that answers late
  does not offer the same update again, and the banner says when only the
  checksums were checked.

### Changed

- `petri update` works without the GitHub CLI. Every file must still match
  the release checksums; the build attestation is checked when `gh` is
  installed and signed in, and the result says when it was not.

## [0.1.1] - 2026-12-14

### Added

- The install stage of a Windows build shows how far it is, in the app's
  progress bar and in `petri image build`: setup filling the disk, then
  each step of the first sign-in.
- A download that drops part way asks for the rest instead of starting
  over, up to five times, and the whole file is still checked.
- The Windows 11 image is trimmed to Super, and Super makes the desktop
  quicker: no animations or transparency, no background apps, no delay for
  sign-in apps, and the high performance power plan. Rebuild the image to
  get it.
- One click from choosing a system to using it: on a system that is not set
  up yet, the main button reads "Set up and start". It downloads and builds
  the system, then opens the sandbox by itself. The Windows 11 license is
  still shown first, and Enter never starts a download.

### Fixed

- The Windows trim lost policies: where it set several on one registry key,
  such as Edge's or activity history's, only the last one stayed, because
  `New-Item -Force` deletes a key that exists. Rebuild the image to get
  them all.
- The check that the Windows hypervisor works no longer leaves a paused
  QEMU running when Petribox closes during it.

## [0.1.0] - 2026-12-14

The first version: Ubuntu, Windows 11 and your own systems in throwaway sandboxes on Windows 11, from the Petribox app or the `petri` command line.

### Added

- Your own Windows 10 or 11 ISO installs by itself and is trimmed:
  `--kind windows --trim standard|super`, or Trim in the app's install
  dialog. Super also turns off telemetry, Copilot, Recall, Widgets and more,
  and keeps Defender on. The sandbox gets the Petribox agent.
- Your own Windows 7 media: `--kind windows-7`, or "Windows 7 or Vista" in the app,
  installs on an old PC's hardware with a network card and display Windows 7
  has drivers for. Not yet tested with real Windows 7 media.
- Your own Windows XP media: `--kind windows-xp`, or "Windows XP or older" in
  the app, installs on an old PC's hardware that XP has drivers for. Not yet
  tested with real XP media.
- Ubuntu sandboxes start about 2.5 s faster: a new image boots its kernel
  without a ramdisk (median 10.2 s, was 12.7 s). Rebuild the image to get it.
- `petri update` installs a newer release after asking. It downloads each
  program on its own, checks it against the release's `SHA256SUMS` and, with the
  GitHub CLI, its build attestation (required unless `--no-attestation`), then swaps the
  programs and puts the old ones back if anything fails. Releases now carry
  the four programs as separate files.
- The Petribox app (`Petribox.exe`). It checks the PC, installs QEMU and
  sets up a system after you click, shows each sandbox in its own window
  with CPU and memory use, and remembers the last system and hardware.
  Closing a throwaway sandbox's window deletes the sandbox after asking.
- `petri run` shows the sandbox in the Petribox window when `Petribox.exe`
  is next to `petri.exe`, and runs without a window otherwise.
- Copy in: drop files and folders on the window, or use
  `petri copy <id> <paths>`, to copy them onto the guest's Desktop. Links
  inside folders are skipped and listed. Copying shows progress and can be
  cancelled.
- A small agent inside the guest reports the ready desktop, CPU and memory
  use, and writes copied files. It accepts only plain relative paths under
  the Desktop.
- The `internet` network mode, now the default: the guest reaches public
  internet addresses and never this PC, `localhost`, the local network or
  any private address range. `--net none|internet|host` picks the mode;
  `host` is the old behavior. A config file's `mode = "nat"` now means
  `internet`.
- Once a day at most, the app asks GitHub whether a newer release is out
  and shows a link to it. `check_updates = false` in `settings.toml` turns
  this off.
- The release zip holds `Petribox.exe`, `petri.exe` and `petribox-agent`.

- Ubuntu 26.04 desktop sandboxes on Windows 11, run by QEMU on the Windows
  hypervisor (WHPX).
- `petri setup` checks that the PC can run virtual machines and installs
  QEMU 11.1.0 after asking. The installer is checked against a pinned
  SHA-512 sum and runs without an administrator prompt.
- `petri image build ubuntu` downloads the official Ubuntu cloud image,
  checks it against Ubuntu's SHA-256 list, installs a small desktop and
  removes packages a test machine does not need. `petri image list` and
  `petri image remove` manage the result.
- `petri run`, `petri list`, `petri stop`, `petri reset` and
  `petri screenshot`.
- Sandboxes are throwaway: every run starts from the clean image and its
  disk is deleted when the sandbox closes. A config file with
  `persist = true` keeps a named sandbox's disk until `petri reset`.
- Hardware options for each run: CPU count, memory, screen size, and the
  CPU name programs in the guest see. `--no-net` runs without a network.
- `--json` on every command, `--detach` and `--headless` for scripts and
  AI agents that drive the sandbox.
- The kernel of the image is started directly, which skips the firmware
  and boot menu and cuts the start time.
- Paths in output, logs and errors show `~` in place of the home folder.
- Run folders left by a crash are cleaned up by the next `petri` command.
- The data folder and each sandbox's run folder are created with access
  for the current user only.

[Unreleased]: https://github.com/KuchiSofts/petribox/compare/v0.1.4...HEAD
[0.1.4]: https://github.com/KuchiSofts/petribox/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/KuchiSofts/petribox/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/KuchiSofts/petribox/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/KuchiSofts/petribox/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/KuchiSofts/petribox/releases/tag/v0.1.0

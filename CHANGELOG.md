# Changelog

All notable changes to Petribox are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

The first version: Ubuntu sandboxes on Windows 11.

### Added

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

[Unreleased]: https://github.com/KuchiSofts/petribox/commits/main

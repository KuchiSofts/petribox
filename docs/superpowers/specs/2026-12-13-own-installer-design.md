# Your own installer image

Issue #6. Builds on the main design (`2026-12-07-petribox-design.md`, "Images") and on Windows 11 guests (`2026-12-11-windows11-guests-design.md`), which added CD drives and firmware boot.

## Why

Petribox builds Ubuntu and Windows 11 for the user. Some users need a system Petribox does not build: another Linux distribution, a licensed Windows edition, an older release their customers still run. They have the installer ISO. They want to install it once by hand, keep it exactly as they set it up, and then start throwaway copies of it like any other Petribox system.

## Goals

- `petri image build custom --iso <file>` starts the installer in a window with an empty disk. The user installs the system by hand. When the guest shuts down, the disk becomes the `custom` image.
- The image is kept exactly as installed: no trimming, no agent, no changed settings.
- `petri run custom` starts throwaway sandboxes from it, with the usual overlay disk, network modes and screenshots. A saved sandbox works too.
- The app shows a "Your own system" card that does the same, with a file picker for the ISO.
- `petri run` with no system named starts the default system, which a setting can set to `custom`.

## Non-goals

- More than one custom system. One is enough to start; names can come later.
- Unattended installs of an arbitrary ISO. Windows 11 already has one (#4).
- Copying, hosting or changing the ISO. It stays where the user keeps it and is opened read-only.
- The guest agent in a custom system. Without it there is no `petri exec`, `petri copy`, `petri copy-out`, `petri watch`, or memory and CPU figures. These commands say so plainly.
- TPM and Secure Boot. The Windows 11 installer stops without them unless the user bypasses its checks; docs/own-iso.md says how.

## Approaches

1. **The install is a sandbox run on an empty disk (chosen).** The supervisor already gives a run a folder, a display socket, a window, a job object that kills QEMU and a clean stop. An install needs all of that. It differs only in the disks: the empty image disk is written directly, and the ISO is a CD. When QEMU ends after the guest shuts down, the caller seals the image.
2. A separate install loop like `build_windows11`. It would need its own display and window plumbing, which the supervisor already has.
3. Import a disk the user installed elsewhere (VirtualBox, Hyper-V). Useful later, but formats differ and the drivers in such a disk may not match QEMU's devices.

## Design

### What the user says about the ISO

QEMU needs two facts it cannot read from the ISO reliably:

- The firmware, `uefi` (default) or `bios`. Old systems need BIOS.
- The kind of system, `windows` or `other` (default). Under WHPX, Windows guests need the CPU without VMX and XSAVE (see the Windows 11 design). A Linux guest without XSAVE loses AVX, and some current distributions require it, so this is not the default.

CLI: `petri image build custom --iso <file> [--kind windows|other] [--firmware uefi|bios] [--disk <size>]`. The disk size defaults to 64G (a sparse file, so it uses only what the guest writes).

### The install run

- The ISO must exist, be a file, and end in `.iso`. Its SHA-256 is computed before the run (so the manifest can say what the image was built from), with progress.
- The image folder gets a new qcow2 disk under the usual partial-image tracking. If the install ends any way other than a guest shutdown (window closed, Ctrl+C, crash), the partial image is removed.
- The run uses the `internet` network by default, so the installer can fetch updates but cannot reach the host or the LAN. `--net` works as for `petri run`.
- Installers restart the machine, so the run keeps going across guest restarts. The CD stays attached, and the firmware boots the disk first once it has a boot loader (QEMU boot order `c,d` with BIOS; with UEFI, the firmware's default order tries the disk before the CD once the disk is bootable).
- Under WHPX a guest reset can crash a Windows guest ("Unexpected VP exit code 4", see the Windows 11 design). For kind `windows` the run uses `-no-reboot`, and the supervisor tells a restart from a power-off by QMP's `SHUTDOWN` event (`reason` is `guest-reset` or `guest-shutdown`). On a restart it starts QEMU again with the same disks, and the window reconnects to the new display. Kind `other` restarts inside QEMU as usual.
- The install ends when the guest powers off. The window shows a line at the top: "Installing your own system. Shut the system down when it is ready; Petribox then saves it." Closing the window asks to cancel the install.

### The image

Manifest: `os = custom`, `release` = the ISO's file name (control characters removed, at most 64 characters), `source_url` = `file:` plus the file name only (never the full path, which may hold the user name), `source_sha256`, `firmware`, `disk_bytes`, `idle_used_kb = 0`, `agent = None`, and a new field `kind`.

### Firmware settings travel with the image

Firmware is one engine-wide setting today, and a UEFI run starts from a fresh copy of the firmware's settings file, so the boot entry an installer writes is lost. For a custom image the firmware comes from its manifest, and the install's UEFI settings file is sealed into the image folder (`vars.fd`, read-only). Each sandbox starts from a copy of it.

### Running without an agent

Today a sandbox is ready when the agent reports in. A system without an agent is ready when QEMU has started and its display answers. The status has no facts and no agent. Commands that need the agent return a new error `no_agent`: "This system has no Petribox agent, so <command> cannot reach it." The app's toolbar hides the CPU and memory figures.

### The default system

`settings.toml` gets `default_system` (default `ubuntu`). `petri run` with no argument uses it. The app's Settings page gets a "Default system" choice, and the picker selects it when there is no last-used system.

## Security

- The ISO is opened read-only (`media=cdrom,readonly=on`) and never copied or changed.
- The image folder keeps its single-user ACL; the image is read-only once sealed, as for the other systems.
- No host folder is shared during or after the install. The guest gets the same devices as other sandboxes.
- The path of the ISO is not stored or printed in full; only its file name, in the manifest and the build log.

## Testing

- Unit: argument parsing and checks (`--iso` missing, not a file, wrong extension); QEMU arguments for an install (empty disk written directly, CD read-only, boot order, CPU flags per kind); manifest from an install, including a hostile file name; readiness without an agent; `no_agent` errors; `default_system` resolution.
- On a real host: install a small Linux ISO by hand (Alpine, about 200 MB) with BIOS and with UEFI, seal it, start two sandboxes from it, check the overlay is discarded.

## Who builds what

- Claude: engine, supervisor, CLI and docs (`petribox-core`, `petribox-engine-qemu`, `petribox-cli`).
- Antigravity: the app (`petribox-gui`): the "Your own system" card, the display reconnect after a QEMU restart, the "Installing" line, and the "Default system" setting.

## Left to the builder

- Where the "Installing" line sits in the window.
- How the app's card looks, within the existing card design.

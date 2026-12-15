# Your own system from an ISO

`petri image build custom --iso <file>` installs a system from an installer ISO you already have, such as a Linux distribution or your own Windows media. You install it by hand in the Petribox window, the same way you would on a new PC. When you shut the system down from inside, Petribox keeps the disk as the `custom` image. Every sandbox started from it begins from that state and is thrown away when it closes, like any other sandbox.

Petribox changes nothing in the installed system: no debloat, no agent, no settings. The one exception is Windows 10 or 11 with `--trim`, below, which Petribox installs and trims for you.

## Build it

```
petri image build custom --iso D:\isos\alpine-3.21.iso
```

| Option | Default | What it does |
|---|---|---|
| `--iso <file>` | (needed) | The installer. Only a file whose name ends in `.iso` is taken. It is attached as a read-only CD. |
| `--kind windows\|windows-7\|windows-xp\|other` | `other` | `windows` gives the CPU setup Windows needs under WHPX, puts the disk on a controller Windows setup can see without extra drivers, and starts a new QEMU for each restart during setup. Not ready yet; see below. `windows-7` and `windows-xp` are for Windows 7 and for Windows XP or older; see below. |
| `--firmware uefi\|bios` | `uefi` | Use `bios` for older systems that cannot start under UEFI. `windows-7` and `windows-xp` always use `bios`. |
| `--disk <size>` | `64G` | The size of the new disk, from `512M` to `4096G`. The file grows only as the system writes to it. |
| `--net internet\|none\|host` | `internet` | The network during the install. `internet` reaches the internet but not your PC or your local network. |

The build needs the Petribox app next to `petri.exe`, because the installer is shown in its window.

What happens:

1. Petribox checks the ISO and works out its SHA-256.
2. An empty disk is made and the installer starts in a window.
3. You install the system. A restart during setup is fine for `--kind other`: the disk is tried before the CD, so the installed system starts once it is there.
4. When the system is set up the way you want, shut it down from inside (the system's own shut down or power off).
5. Petribox packs the disk into the image, with the UEFI settings the installer wrote, and says `Kept your own system`.

Closing the window, pressing Ctrl+C or running `petri stop` cancels the install. A cancelled or failed install keeps nothing. A Windows install that restarts more than 20 times is stopped and keeps nothing either.

There is one `custom` image at a time. To replace it, run `petri image remove custom` and build again.

## Trim your Windows 10 or 11

With `--trim`, Petribox installs your own Windows 10 or 11 ISO (x64) by itself, with no clicks, and trims it the way it trims the Windows 11 image. The test run took about 10 minutes on a desktop PC; allow up to an hour on a slower one. In the app: "Install from ISO...", "Windows 8 or later", then Super or Standard under Trim.

```
petri image build custom --iso D:\isos\win11.iso --kind windows --trim super
```

| Option | Default | What it does |
|---|---|---|
| `--trim standard\|super` | (off) | `standard` removes the store apps a sandbox does not need and turns off web search, OneDrive, consumer features and Windows Update. `super` also turns off telemetry services and tasks, Copilot, Recall, Widgets, Game DVR, the advertising ID, activity history, error reporting and location, turns off hibernation, removes Paint and Photos, and cleans up the component store. |
| `--edition pro\|education\|enterprise\|first` | `pro` | The edition to install when you give no product key. `first` is the ISO's first edition, for media that has only one. |
| `--language <tag>` | `en-US` | The ISO's language, such as `de-DE`. Setup stops if it does not match the ISO. |

Defender's real-time protection stays on at both levels.

Your product key, if you want to use one, is read from the `PETRIBOX_PRODUCT_KEY` environment variable, so it is not in the process list or your shell history. It picks the edition. It is written only to the setup stick, which is deleted when the build ends or before the next build if Petribox was killed. The trim deletes Windows setup's own copy of the answer file and runs `slmgr /cpky` and deletes the `BackupProductKeyDefault` value, which clears the key from the registry, where any program in the sandbox could read it; activation still works. It is never in the image's manifest or a log.

Without a key, Petribox uses the KMS client setup key Microsoft publishes for the edition you chose ([KMS client activation and product keys](https://learn.microsoft.com/windows-server/get-started/kms-client-activation-keys)). It installs Windows without activating it. Activate it with your own license. Windows Home has no such key, so it needs your own.

If setup writes nothing to the disk in its first 10 minutes, the build stops: setup is then showing an error or a question nobody can answer, usually because the edition, key or language does not match the ISO. LTSC, Server and single-edition media need your key or `--edition first`.

Windows installs with no network, so setup cannot ask for a Microsoft account. Like the Windows 11 image, it gets VLC Redesign as its media player, downloaded by Petribox and checked against a pinned SHA-256 (see [Windows 11 sandboxes](windows11.md#inside-the-sandbox)); if the player does not install, the build goes on without it and its log says why. The sandbox gets the Petribox agent, so copying files in and out and running programs work as in the Windows 11 image. Linux, Windows 7, Vista and XP media are not trimmed: their installers differ too much for one script.

Tested with the Windows 11 Enterprise evaluation ISO standing in for your own media (`--edition first`). Not yet tested with Home, Pro or Education media.

## Windows media by hand

`--kind windows` without `--trim` is not ready for use yet:

- Each restart during Windows setup starts a new QEMU. The Petribox window reconnects to it since #44, but a whole Windows setup by hand has not been tested through those restarts yet.
- Windows 11 setup checks for a TPM and Secure Boot, which this virtual machine does not have, and stops with "This PC can't run Windows 11". For Windows 11, use `petri image build windows11` (see [windows11.md](windows11.md)).

## Windows 7 media

`--kind windows-7` (in the app: "Windows 7 or Vista", which suits Vista too) uses the same old PC as Windows XP below, with an Intel e1000 network card and a standard VGA display, which Windows 7 has drivers for. It always starts from BIOS: 64-bit Windows 7 often stops at "Starting Windows" under this machine's UEFI.

```
petri image build custom --iso D:\isos\win7.iso --kind windows-7
```

QEMU 11.1 starts this hardware under WHPX with an empty disk and no errors. An install from real Windows 7 media has not been tested yet. Microsoft no longer offers Windows 7 downloads: you need your own media and key.

## Windows XP media

`--kind windows-xp` (in the app: "Windows XP or older") gives the system an old PC it has drivers for: an IDE disk and CD, an RTL8139 network card, a Cirrus display and USB 1.1 for the mouse. It has no virtio device, so XP setup does not stop at a missing disk driver and does not ask for drivers it cannot find. It always starts from BIOS.

```
petri image build custom --iso D:\isos\xp.iso --kind windows-xp
```

This is not tested with real XP media yet, and the same restart note as above applies. QEMU 11.1 starts this hardware under WHPX with an empty disk and no errors; whether XP setup finishes on it is still open (#5). Microsoft offers no XP download: you need your own media and key.

## Use it

```
petri run custom
```

A system installed without `--trim` has no Petribox agent, so Petribox cannot see when it is ready. The sandbox counts as started at once, and its screen shows when the system is up. For the same reason these commands do not work in a `custom` sandbox and say so:

- `petri copy` (in and out)
- `petri exec`
- memory and CPU figures from inside the guest

The window, the network modes, `petri screenshot` and `petri stop` work as for any other system.

## Make it the default

`petri run` with no system starts the default one. It is read from `settings.toml`, the app's settings file in the Petribox data folder:

```
default_system = "custom"
```

A missing or unknown value means `ubuntu`.

## What Petribox stores

The image's `manifest.json` records the ISO's file name and SHA-256, never the folder it was in. The ISO itself is not copied. The kept disk and the UEFI settings are read-only; each sandbox writes to its own copy.

## Licenses

You are responsible for the license of the system you install. For Windows, that means your own license key or media; Petribox builds Microsoft's evaluation image separately (see [windows11.md](windows11.md)).

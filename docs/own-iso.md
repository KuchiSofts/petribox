# Your own system from an ISO

`petri image build custom --iso <file>` installs a system from an installer ISO you already have, such as a Linux distribution or your own Windows media. You install it by hand in the Petribox window, the same way you would on a new PC. When you shut the system down from inside, Petribox keeps the disk as the `custom` image. Every sandbox started from it begins from that state and is thrown away when it closes, like any other sandbox.

Petribox changes nothing in the installed system: no debloat, no agent, no settings.

## Build it

```
petri image build custom --iso D:\isos\alpine-3.21.iso
```

| Option | Default | What it does |
|---|---|---|
| `--iso <file>` | (needed) | The installer. Only a file whose name ends in `.iso` is taken. It is attached as a read-only CD. |
| `--kind windows\|other` | `other` | `windows` gives the CPU setup Windows needs under WHPX, puts the disk on a controller Windows setup can see without extra drivers, and starts a new QEMU for each restart during setup. Not ready yet; see below. |
| `--firmware uefi\|bios` | `uefi` | Use `bios` for older systems that cannot start under UEFI. |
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

## Windows media

`--kind windows` is not ready for use yet:

- Each restart during Windows setup starts a new QEMU, and the Petribox window does not reconnect to it yet, so the screen stops at the first restart. The app update that fixes this is being worked on.
- Windows 11 setup checks for a TPM and Secure Boot, which this virtual machine does not have, and stops with "This PC can't run Windows 11". For Windows 11, use `petri image build windows11` (see [windows11.md](windows11.md)).

## Use it

```
petri run custom
```

Because the system has no Petribox agent, Petribox cannot see when it is ready. The sandbox counts as started at once, and its screen shows when the system is up. For the same reason these commands do not work in a `custom` sandbox and say so:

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

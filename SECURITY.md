# Security policy

Petribox exists to run software you do not trust, so security reports get
priority over everything else.

## Supported versions

| Version | Supported |
|---|---|
| 0.1.x | Yes |

Until 1.0, only the latest release receives fixes.

## Reporting a vulnerability

Please report security problems privately. Open the repository's
**Security** tab and choose **Report a vulnerability**. This uses GitHub's
private vulnerability reporting, so only the maintainers see the report.

Do not report security problems in public issues, pull requests or
discussions.

A useful report says which version and Windows build you used, what you
did, what happened, and what you expected. A proof of concept helps.
Remove personal paths and names from logs before you attach them.

You will get an answer within seven days. Once a fix is released, the
advisory is published with credit to you, unless you prefer not to be
named.

## What is in scope

- A way for software inside a sandbox to read, change or run anything on
  the host through Petribox's own code.
- The control channel between `petri` and a running sandbox, and the
  permissions of the data folder and the run folders.
- The guest agent channel: every message from the guest is untrusted.
- Petribox's user-mode network: a way for a guest on the default
  `internet` mode to reach this PC, `localhost`, the local network or a
  private address range.
- Copy-in: a way to make a copy follow a link on the host, write outside
  the guest's Desktop, or read a host file the user did not drop.
- The screen connection (VNC on a local socket) and the Petribox window.
- The update check: it must send nothing but `Petribox/<version>` and open
  only this repository's release pages.
- Downloads: checksum checks, HTTPS handling, and the QEMU installer step.
- Text from the guest that reaches the host's terminal or logs, such as
  escape sequences.
- Personal data (user names, home folder paths) leaking into output, logs
  or the repository.

## What belongs upstream

Bugs in QEMU, in the Windows hypervisor or in Ubuntu itself should go to
those projects: [QEMU](https://www.qemu.org/contribute/security-process/),
[Microsoft](https://msrc.microsoft.com/) and
[Ubuntu](https://ubuntu.com/security/disclosure-policy). If you are not
sure where a problem belongs, report it here and we will help route it.

## How a sandbox is isolated today

- The guest runs in a hardware-virtualized machine: QEMU on the Windows
  Hypervisor Platform.
- Each run writes to a throwaway overlay disk on top of a read-only image.
  The overlay is deleted when the sandbox closes.
- The data folder and each run folder are created with access for the
  current user only.
- There are no shared folders between the host and the guest. Files are
  copied in one way, by the host; the guest has no message that asks for
  a host file.
- The clipboard is not connected. Copy and paste keys are sent to the
  guest as keys; host clipboard content is never sent.
- The default `internet` network is written in safe Rust and refuses this
  PC's own addresses and every private, loopback, link-local, carrier,
  multicast and reserved IPv4 range, checked when a connection opens and
  for every packet. The guest gets no IPv6 route.
- Messages from the guest agent are length-checked before anything is
  allocated, parsed strictly, and filtered to printable text before they
  are shown.
- A sandbox's window, screen socket and agent socket live in its run
  folder; none of them is a network port.

The `host` network mode, which you must pick by name, lets the guest reach
this PC and your local network. Use it only for software you trust.

A virtual machine is a strong wall, but not a proof. A bug in QEMU or in
the hypervisor could let a program out. Keep Windows and QEMU up to date.

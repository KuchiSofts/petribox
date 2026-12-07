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
- There are no shared folders between the host and the guest.

Known gap: with networking on (the default), the guest can reach services
listening on the host's loopback address and on your local network.
Blocking that is planned. Until then, use `--no-net` when you test
something that must not reach your network.

A virtual machine is a strong wall, but not a proof. A bug in QEMU or in
the hypervisor could let a program out. Keep Windows and QEMU up to date.

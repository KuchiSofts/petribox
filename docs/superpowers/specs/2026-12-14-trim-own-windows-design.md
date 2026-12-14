# Trim your own Windows: design

Approved by the owner on 2026-12-14 (answer "a": the same kind of app, a clean
PC from a system you pick, not an agent control interface).

## Why

The owner wants to pick an operating system ISO, have Petribox install it with
no clicks, and get a much leaner system than the stock one ("super debloat").
Petribox already does this for the Windows 11 evaluation it downloads. The
user's own Windows 10 or 11 ISO gets no trim today and is installed by hand.

## Goals

- Your own Windows 10 or 11 ISO (x64) installs unattended and is trimmed,
  then kept as the `custom` image, the same slot as an untrimmed install.
- Two trim levels: `standard` (what the Windows 11 image gets today) and
  `super`, which also turns off telemetry services and tasks, Copilot,
  Recall, Widgets, Game DVR, the advertising ID, activity history, error
  reporting, location and hibernation, removes more store apps, and cleans
  up the component store.
- A sandbox from that image works like the Windows 11 image: virtio devices,
  the Petribox agent, copy in and out, exec.

## Non-goals

- No trim for Linux, Windows 7, Vista or XP ISOs. Their installers differ too
  much for one script to be reliable.
- No agent control interface for AI agents (owner chose "a").
- No reading of the ISO's edition list on the host: mounting an untrusted
  ISO on the host is a risk this project does not take.

## Anti-goals

- Defender's real-time protection is never turned off, at any level.
- No product key is ever stored in the manifest or a log, and the image's
  registry copy is cleared with `slmgr /cpky`.
- No download of any Windows ISO except Microsoft's own evaluation link.

## Approach

The Windows 11 build already installs from an answer file and trims at first
logon. It is generalised:

- The answer file takes the edition, an optional product key, the language
  and the trim level. The product key decides the edition when there is one.
  Without one, the user picks Pro, Education or Enterprise, and the answer
  file uses the KMS client setup key Microsoft publishes for that edition
  (learn.microsoft.com, "KMS client activation and product keys"). Windows
  then installs without activation; the user activates it with their own
  license. Home has no such key, so it needs the user's key. "First edition
  on the ISO" uses image index 1 and no key, which fits single-edition media
  such as the evaluation.
- The first-logon script takes `-Trim standard|super` and picks the virtio
  driver folder (`w10` or `w11`) from the running build.
- The key, the language and the edition are checked against strict patterns
  before they go into the XML.
- The build is the Windows 11 build with a different source and target: the
  user's ISO in place of the download, `images/custom` in place of
  `images/windows11`, and a manifest with `os = custom`, `kind = windows` and
  the agent's version.
- `image_boot` treats a custom Windows image that has the agent as a
  Petribox-built Windows: virtio disk and network, agent expected. One without
  the agent keeps today's SATA disk and no agent.

Alternatives considered: a new `GuestOs` for "your Windows" (cleaner at run
time, but a second image slot and card for the same user ISO, and every
`GuestOs` match grows); trimming after a hand install (the user would click
through setup, which the owner does not want).

## Left to the builder

- The exact super list, as long as it uses documented policies, services and
  scheduled tasks and keeps Defender, the Store and the runtimes it needs.
- How the app lays out the new choices in the existing install dialog.

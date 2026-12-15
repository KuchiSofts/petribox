# Windows 11 sandboxes

`petri image build windows11` builds a Windows 11 image on your PC. Petribox does not host or bundle any Microsoft file; everything is downloaded from its publisher while the image is built.

## What the build downloads

| File | From | Size | Check |
|---|---|---|---|
| Windows 11 Enterprise Evaluation, 26H2, en-US, x64 | Microsoft, through the Evaluation Center link `go.microsoft.com/fwlink/?LinkId=2382600` | 8.2 GB | SHA-256 published by Microsoft in support article KB5130867, pinned in Petribox |
| virtio-win 0.1.302 (drivers for QEMU's virtual hardware) | fedorapeople.org, the virtio-win project | 837 MB | SHA-256 pinned in Petribox |
| VLC Redesign 0.9.8 setup (media player) | github.com, the KuchiSofts/vlc-redesign release | 74 MB | SHA-256 pinned in Petribox, taken from the release's signed `SHA256SUMS.txt` |

The virtio-win project publishes no hash or signature for its ISO. The pinned hash was taken from a maintainer's download on 2026-12-12. A file that changes on the server is refused, but this check is weaker than a publisher's own hash.

When Microsoft replaces the evaluation build, its hash no longer matches and the build stops with "Microsoft published a new Windows 11 build; update Petribox". Petribox never scrapes Microsoft's pages at run time.

## The license

Windows 11 Enterprise Evaluation comes with Microsoft's license terms. The build shows a short notice and asks you to accept before it downloads anything; `--accept-license` accepts without asking, for scripts. The parts that matter most for a sandbox:

- The evaluation is for testing and demonstrations only. You may not use it for commercial, non-profit or revenue-generating work, or after its 90 days.
- One license covers one running copy. Petribox therefore runs one Windows 11 sandbox at a time; starting a second one fails until the first is closed.
- Microsoft collects data as its privacy statement describes.
- In the United States, disputes go to binding individual arbitration.

Read the full terms at <https://aka.ms/useterms>, or in a sandbox under Settings > System > About.

## How the image is built

1. A 64 GB virtual disk is created.
2. A small USB stick image, `PETRISETUP`, gets the answer file, two scripts and the guest agent.
3. QEMU starts with the Windows ISO, the virtio-win ISO and the stick, and no network, so setup cannot download updates or ask for an online account.
4. Windows installs itself. The answer file makes the local account `tester` (no password, signs in by itself) and the computer name `SANDBOX`. Setup restarts the machine about four times. Petribox runs QEMU with `-no-reboot` and starts a new QEMU on the same disk for each restart, because QEMU's WHPX support does not reset a Windows guest's processors properly and the guest crashes after a reset.
5. At the first sign-in, a script installs the virtio drivers and the guest agent, applies the trim below, waits 45 seconds, notes the idle memory use on the serial console and shuts down.
6. The disk is packed into the image.

On a Ryzen 9 7950X with an NVMe disk, a build after the downloads took about 14 minutes. The image was 10 GB, and an idle desktop used about 2.7 GB of the 4 GB of memory. A sandbox from it was ready in 30 seconds.

When the agent in a Windows sandbox stops, it is started again, and its exit code and message go to the sandbox's `serial.log`.

### Skipped setup checks

Windows 11 setup refuses a PC without a TPM 2.0 and Secure Boot. QEMU on a Windows host has no TPM. The answer file sets the registry values `BypassTPMCheck`, `BypassSecureBootCheck` and `BypassRAMCheck` under `HKLM\SYSTEM\Setup\LabConfig` while setup runs. These values are widely used, but Microsoft does not document them.

### The trim

Only documented policies, set under `HKLM\SOFTWARE\Policies\Microsoft`:

- telemetry at its lowest level (`AllowTelemetry=0`);
- no consumer apps, tips or suggestions;
- no web results or Cortana in search;
- no OneDrive sync and no widgets;
- Windows Update off: the policies, the update orchestrator and its repair service, and their scheduled tasks, so no update scan wakes up after a sandbox starts. Store apps and Edge do not update themselves either. Rebuild the image to update;
- Delivery Optimization off, and Defender sends no samples.

Search indexing is turned off, and inbox Store apps are removed except the Store, Calculator, Notepad, Terminal and Windows Security. Defender's real-time protection stays on.

The image gets the Super level of [your own Windows](own-iso.md#trim-your-windows-10-or-11) too: telemetry services and tasks, Copilot, Recall, Widgets, Game DVR, the advertising ID, activity history, error reporting and location are off, there is no hibernation file, Paint and Photos are removed and the component store is cleaned up. For a quick desktop over the sandbox screen it also turns off animations and transparency, lets no app run in the background, starts sign-in apps with no delay and uses the high performance power plan. Edge stays as the browser.

## Inside the sandbox

The guest agent starts at sign-in as `tester`, with the account's full administrator rights: Windows lets only an elevated program open the agent's virtio serial port. Programs started with `petri exec` therefore run elevated inside the guest, so an installer under test gets no UAC prompt that nobody could answer. This changes nothing outside the guest.

Copy in, `petri exec`, `petri watch` and `copy-out` work as they do for Ubuntu.

VLC Redesign is installed and opens videos, music and playlists (24 file types, such as `.mp4`, `.mkv` and `.mp3`). Setup installs it as SYSTEM before the `tester` account exists and imports its file types with `DISM /Import-DefaultAppAssociations`, so the account starts with them as its defaults. It runs with `/NOUPDATECHECK` and `/NOONLINESUBS`: the player checks for no updates and fetches no subtitles on its own. If its download or setup fails, the image is built without it and the build log says why. VLC Redesign is free software under the GPL, a separate project from Petribox.

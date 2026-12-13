# Updates from GitHub releases (issue #9)

Status: decided by Claude on 2026-12-13. The owner said "dont ask ! do what you choose you know better".

## What it is for

The app already shows a notice when a newer release is out (step 2, #28). People still have to download the zip, unpack it and copy the programs over their old ones by hand. This change adds `petri update`. It downloads a newer release, checks it, asks once, and puts the new programs in place.

## Goals

- `petri update --check` says whether a newer release is out.
- `petri update` installs it after the user answers yes. `--yes` skips the question.
- Every file is checked against the release's `SHA256SUMS` before it is used.
- The build attestation is checked with the GitHub CLI. Without it the update stops unless the user passes `--no-attestation`.
- A failed or cancelled update leaves the old programs working.

## Non-goals

- Updates in the background, or without a yes from the user.
- Going back to an older release (downgrade).
- The app's own "Install" button. That is app work for Antigravity. The app can call `petri update --yes` from its notice.
- Updating QEMU. `petri setup` owns QEMU.

## Anti-goals

- Running anything from the download before it is checked.
- Unpacking an archive. The updater never parses a zip, so it can't be tricked by one with a bad path inside it.
- Sending anything about the user or this PC. The only identifier is the user agent `petri/<version>`.

## Approaches

1. **Download the zip, unpack it, copy the files.** It needs a zip library or Windows' `tar.exe`, and it means parsing an untrusted archive.
2. **Download the four programs as separate release files.** The release workflow also uploads `Petribox.exe`, `petri.exe`, `petribox-agent` and `petribox-agent.exe`, all listed in `SHA256SUMS` and covered by the attestation. Nothing gets unpacked. **Chosen.**
3. **A separate updater program.** It is one more program to build, sign and ship, and the rename approach below makes it unnecessary.

## How it works

1. A development build (a program under cargo's `target` folder) refuses to update itself.
2. Leftover `*.old` files from the last update are removed.
3. `releases/latest` on the GitHub API gives the tag. Drafts, pre-releases and tags that are not plain `vX.Y.Z` are ignored. A tag that is not newer than this build ends the command.
4. `SHA256SUMS` comes from `https://github.com/KuchiSofts/petribox/releases/download/<tag>/`. All four program names must be in it with a 64-digit hex SHA-256.
5. Each program downloads into `.update-<tag>` next to `petri.exe`, through `download_verified`. HTTPS only, and the hash is checked before the file is kept.
6. `gh attestation verify <file> --repo KuchiSofts/petribox --signer-workflow KuchiSofts/petribox/.github/workflows/release.yml --source-ref refs/tags/<tag> --deny-self-hosted-runners` must pass for each file. If `gh` is missing, the update stops before the question; `--no-attestation` skips the check. The checksum list comes from the same release, so on its own it only proves the download is complete.
7. If a `.old` file from the last update cannot be removed (still running), the update stops before anything moves.
8. Swap: for each file, the current one is renamed to `<name>.old`, then the new one is renamed into place. Windows allows renaming a running program. If a step fails, the files already moved go back.
9. The staging folder is removed.

## Constraints

- Only the hard-coded repository. The tag is validated before it goes into a URL.
- No new dependencies.
- The install folder must be writable. If it is not, the command says so before anything is downloaded.

## Left to the builder

The wording of messages, the progress line, and the JSON shape of `--json`.

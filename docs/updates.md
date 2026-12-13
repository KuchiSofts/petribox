# Updating Petribox

`petri update` replaces Petribox's programs with those of a newer release from this repository.

```text
petri update --check     # say whether a newer release is out
petri update             # ask, download, check, then install it
petri update --yes       # install without asking (for scripts)
```

Close the Petribox app after an update and open it again. Running sandboxes keep running. You need the [GitHub CLI](https://cli.github.com/) for the attestation check (see below).

## What it does

1. It asks the GitHub API for the latest published release of `KuchiSofts/petribox`. Drafts, pre-releases and tags that are not plain `vX.Y.Z` are ignored. It never installs an older or equal version. The only thing the request says about you is the user agent `petri/<version>`.
2. It asks you before it downloads anything else. `--yes` answers for you; `--json` without `--yes` stops instead of asking.
3. It downloads the release's `SHA256SUMS` and the four programs (`Petribox.exe`, `petri.exe`, `petribox-agent`, `petribox-agent.exe`) over HTTPS into a `.update-<tag>` folder next to `petri.exe`. A file whose SHA-256 does not match the list is deleted and the update stops.
4. The [GitHub CLI](https://cli.github.com/) (`gh`) checks each program's build attestation: the file must have been built by this repository's release workflow, on a GitHub-hosted runner, from the tag being installed. If `gh` says no, the update stops. Without `gh` the update does not start; `--no-attestation` skips this check and keeps only the checksum check, which proves the download is complete but not who built it.
5. It renames each current program to `<name>.old` and moves the new one into its place. If any step fails, the old programs are put back. The `.old` files are removed the next time `petri update` runs.

Nothing is unpacked. The zip on the release page is for people who install by hand.

## When it refuses

- A `petri.exe` built from source (anywhere under a cargo `target` folder) does not update itself. Use git and cargo.
- If the folder with `petri.exe` is not writable, for example under `Program Files`, the update stops before anything changes. Run it from an account that can write there.
- A 404 from GitHub means no release is published yet.
- If a program set aside by the last update is still running (the Petribox app, or a sandbox started before that update), the update stops before anything changes. Close them and run it again.

## Checking a download by hand

```text
gh attestation verify petri.exe --repo KuchiSofts/petribox --signer-workflow KuchiSofts/petribox/.github/workflows/release.yml --source-ref refs/tags/<tag> --deny-self-hosted-runners
```

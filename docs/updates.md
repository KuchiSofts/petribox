# Updating Petribox

`petri update` replaces Petribox's programs with those of a newer release from this repository.

```text
petri update --check     # say whether a newer release is out
petri update             # ask, download, check, then install it
petri update --yes       # install without asking (for scripts)
```

In the app, a banner says when a newer release is out (the app checks once a day; Settings can turn that off). Click Install, then Restart now. While it installs, setting up or starting a system waits. From the terminal, close the Petribox app after an update and open it again. Running sandboxes keep running either way.

It works the same for the portable zip: the programs are replaced in the folder they run from.

## What it does

1. It asks the GitHub API for the latest published release of `KuchiSofts/petribox`. Drafts, pre-releases and tags that are not plain `vX.Y.Z` are ignored. It never installs an older or equal version. The only thing the request says about you is the user agent `petri/<version>`.
2. It asks you before it downloads anything else. `--yes` answers for you; `--json` without `--yes` stops instead of asking.
3. It downloads the release's `SHA256SUMS` and compares it with the four programs you have (`Petribox.exe`, `petri.exe`, `petribox-agent`, `petribox-agent.exe`). Only the programs that differ are downloaded, all at the same time, over HTTPS into a `.update-<tag>` folder next to `petri.exe`. A file whose SHA-256 does not match the list is deleted and the update stops. If the download stops part way (no network, Ctrl+C), the files that finished stay in the folder, and the next `petri update` downloads only the rest. Folders left by updates to other versions are removed.
4. The [GitHub CLI](https://cli.github.com/) (`gh`) checks the build attestation of all four programs, the new ones in the update folder and the unchanged ones where they are installed: the file must have been built by this repository's release workflow, on a GitHub-hosted runner, from the tag being installed. If `gh` says no, the update stops. Without `gh`, or with a `gh` that is not signed in, the update goes ahead with the checksum check only and says so; that proves each file is the one listed in the release, downloaded over HTTPS from this repository, but not which workflow built it. Install `gh` to have that checked too. `--no-attestation` skips the check even when `gh` is there.
5. It renames each program that changed to `<name>.old` and moves the new one into its place. Programs that did not change are left alone. If any step fails, the old programs are put back. The `.old` files are removed the next time `petri update` runs.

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

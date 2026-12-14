# Sharing a sandbox

A sandbox that keeps its files can be saved as one `.petribox` file. Another
PC with Petribox opens that file as a saved sandbox of its own, with
everything that was installed and saved in it.

## In the app

1. Under **Saved sandboxes**, click **Share...** next to the sandbox. It has
   to be closed first.
2. Pick where to save the file. Packing takes a minute or two for Ubuntu and
   longer for Windows.
3. On the other PC, click **Open shared...** and pick the file. It appears
   under **Saved sandboxes**.

## From a terminal

```
petri export my-tools my-tools.petribox
petri import my-tools.petribox --name my-tools
```

`petri import` takes the sandbox's name from the file name when `--name` is
not given. It never replaces a sandbox that exists.

## What goes into the file

Everything inside the sandbox: files, programs, browser history and saved
sign-ins. Share a file only with people who may see all of that.

A Windows 11 sandbox also holds a copy of Windows 11 Enterprise Evaluation.
Microsoft licenses it for your own testing, so keep those files on your own
PCs.

Only sandboxes of the systems Petribox builds (Ubuntu and Windows 11) can be
shared. The PC that opens the file needs that system set up first.

## How an opened file is checked

A shared file comes from someone else, so Petribox checks all of it before
the disk is used:

- The header must be a Petribox header of a format this version reads.
- The disk must have exactly the length and the SHA-256 checksum the header
  gives. A file that was cut short, padded or changed is refused.
- The disk must be a qcow2 disk that points at no other file. A disk with a
  backing file or an external data file could read a file of this PC, so it
  is refused.
- qemu-img then checks the disk's own structure.

If any check fails, nothing is kept. The sandbox runs like any other: it
cannot see this PC's files, and its network is the same `internet` mode that
blocks this PC and the local network.

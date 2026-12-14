# Sharing a sandbox

An Ubuntu sandbox that keeps its files can be saved as one `.petribox` file.
Another PC with Petribox opens that file as a saved sandbox of its own, with
everything that was installed and saved in it.

## In the app

1. Under **Saved sandboxes**, click **Share...** next to the sandbox. It has
   to be closed first.
2. Pick where to save the file. Packing takes a minute or two.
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

Only Ubuntu sandboxes can be shared. A Windows sandbox holds a copy of
Windows, and its license does not allow giving copies to others. The PC that
opens the file needs Ubuntu set up first.

## How an opened file is checked

A shared file comes from someone else, so Petribox checks all of it before
the disk is used:

- The header must be a Petribox header of a format this version reads.
- The disk must have exactly the length and the SHA-256 checksum the header
  gives, so a file damaged on its way is refused. The file is not signed:
  open files only from people you trust, as with any program they send.
- The disk must be a qcow2 disk that points at no other file. A disk with a
  backing file or an external data file could read a file of this PC, so it
  is refused.
- The disk may be no larger than this PC's own Ubuntu image (20 GiB), so a
  sandbox cannot fill this PC's drive.
- qemu-img then checks the disk's own structure.

If any check fails, nothing is kept, and a sandbox that exists is never
replaced. The sandbox runs like any other: it
cannot see this PC's files, and its network is the same `internet` mode that
blocks this PC and the local network.

# Guest control: run commands, watch a process, copy files out

Issue #3. Approved by the owner's standing instruction of 2026-12-11 ("go and fix all ... keep building by the roadmap"); the design choices below are Claude's.

## Why

Developers, scripts and AI agents test software in a sandbox. Copying a program in already works. To test it they also need to start it, read what it prints and its exit code, see whether it leaks memory or spins the CPU, and get its output files back. Today that takes a person at the sandbox window.

## Goals

- `petri exec <id> -- <program> [args...]` runs a program in the guest as the desktop user, prints its output as it comes, and exits with the program's exit code.
- `petri watch <id> <pid>` records a guest process's CPU and memory every second (or `--every`), for `--for` seconds or until it ends, as a table or JSON lines.
- `petri copy-out <id> <guest path> <new host folder>` copies a file or folder from the guest's home folder to a new folder on this PC.
- All three work with `--json` for scripts.

## Non-goals

- An interactive shell or a terminal (no input to the program; stdin is empty).
- Running as root. The desktop user has sudo in the guest, so a command can use it.
- Copying out of anywhere but the guest user's home folder.

## Security

The guest is untrusted. Everything it sends is data, never instructions.

- The protocol keeps its rule: the host asks, the guest answers. No guest message makes the host start a program, open a path the guest chose, or connect anywhere.
- Program output is capped per message (64 KB, the existing text limit) and per run (16 MB by default; past that the host stops reading and ends the program). `petri exec` removes terminal control sequences (escape codes, other C0 and C1 controls except tab and line end) before it prints, so a guest cannot set the clipboard, the window title or anything else through the terminal. `--json` carries the text as JSON strings.
- Copy out writes only into a folder that does not exist yet, which `petri` creates. Every name the guest sends goes through the same checks as copy in (`check_relative`: no absolute paths, no `..`, no Windows device names, no reserved characters, at most 255 bytes per part). A file larger than announced, or more data in total than the size limit (default 1 GB, `--max`), is an error and the folder is deleted. Each file gets the Windows "downloaded from the internet" mark (`Zone.Identifier`, ZoneId=3), so Windows warns before it runs or opens one. `petri` never opens or runs what it copied.
- A program the host asks the guest to run gets an overall time limit (default 10 minutes, `--timeout`), after which the agent ends it and its whole process group.

## Approaches

1. **New agent messages over the existing port (chosen).** The agent already holds the port and runs as the desktop user. Adding three requests to its protocol keeps one channel, one set of limits and one security model.
2. SSH into the guest. Needs a network path from host to guest, an SSH server and keys in the image; the network design forbids host-to-guest connections, and the image removes `openssh-server` on purpose.
3. QEMU guest agent (`qemu-ga`). A second channel with its own JSON protocol and file access that is far wider than needed (any path, as root).

## Protocol (agent version 2)

Host to guest:

- `Run { argv, cwd, timeout_s }` starts `argv` (at least one item) in `cwd` (default: the home folder). The agent answers `RunStarted { pid }` or `Error`.
- While it runs the agent sends `Output { err, text }` messages (text is UTF-8, invalid bytes replaced) and ends with `Exited { code, signal, timed_out }`.
- `RunCancel` ends the program and its process group; the agent still sends `Exited`.
- `ProcStats { pid }` answers `Proc { pid, alive, cpu_percent, rss_kb }`.
- `FetchBegin { path }` (relative to the home folder) starts sending: `FetchItem { path, dir, size }` per entry, file data in `Chunk` frames, `FileEnd { sha256 }` per file, then `Ok`. `FetchCancel` stops it.

The agent says its version in `Hello`. A host talking to a version 1 agent answers these commands with "this image was built before commands were supported; rebuild it with `petri image remove ubuntu` and `petri image build ubuntu`".

## Host side

- `AgentHandle` gets `run`, `proc_stats` and `fetch`. Each takes the agent like `copy_in` does, so calls take turns.
- The supervisor answers new control requests `Run`, `ProcStats` and `CopyOut` on worker threads, as it does `CopyIn`, streaming output lines back to the caller.
- The app (Antigravity) can later show a "Run" box and a process graph on the same requests.

## Order of work

1. Protocol messages and their limits.
2. Agent: runner (process, pipes, timeout, process group), process stats, fetch.
3. Host agent link: run, proc_stats, fetch, with a fake guest in tests.
4. Supervisor and control requests.
5. CLI: `exec`, `watch`, `copy-out`; escape-code filter; Zone.Identifier.
6. Real check on a rebuilt image; docs, wiki, measurements.

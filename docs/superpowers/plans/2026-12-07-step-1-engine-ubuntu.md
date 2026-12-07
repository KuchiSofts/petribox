# Step 1: engine and Ubuntu sandbox implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `petri run ubuntu` opens a stripped-down Ubuntu desktop in a window within seconds, with chosen CPU count, RAM, CPU name and screen size, and deletes everything the guest wrote when it closes.

**Architecture:** A Cargo workspace. `petribox-core` owns config, folders, the supervisor and the engine interface. `petribox-engine-qemu` drives QEMU 11.1 with WHPX as a separate program over Unix domain sockets. `petribox-cli` is the `petri` binary. One supervisor process per sandbox, no daemon.

**Tech Stack:** Rust 1.100 (edition 2024), QEMU 11.1.0 for Windows, clap, serde, toml, serde_json, thiserror, ureq, sha2, uds_windows, fatfs, the `windows` crate, regex, tempfile and assert_cmd for tests.

**Spec:** `docs/superpowers/specs/2026-12-07-petribox-design.md`. Read it before starting. This plan covers build step 1 only.

## Global Constraints

- Commits use the repo-local identity `KuchiSofts <32385966+KuchiSofts@users.noreply.github.com>`. Never the global identity, never any other name or address. No pushes.
- Tracked files contain no user-profile paths, user names, machine names, product keys, or email addresses outside `users.noreply.github.com` and `example.com`. Write sample paths in tests by building them from parts, so the source never holds one.
- Guest account `tester`, guest host name `sandbox`, guest clock UTC.
- Default hardware: 4 CPUs (or fewer if the host has fewer), 4096 MiB RAM, 1920x1080.
- Networking default is `nat`. `--no-net` or `mode = "none"` turns it off.
- No control channel listens on TCP. QMP, the guest port and the supervisor's channel are Unix domain sockets inside the run folder.
- Network requests happen only in `petri setup` and `petri image build`, to the fixed addresses in this plan, with the client name `petri`.
- QEMU is a separate downloaded program (GPLv2). Minimum version 11.1.0. Never link or bundle it.
- Acceleration is never switched off, for any feature.
- Paths shown to the user or written to logs replace the home folder with `~`. Logs hold no file contents.
- Every command accepts `--json`. On failure with `--json`, print `{"error":{"code":"...","message":"..."}}` and exit 1.
- License `MIT OR Apache-2.0`. No `authors` field in any `Cargo.toml`.
- Only `ubuntu` is runnable in this plan. Other OS names parse and report "not supported yet".

## Not in this plan

- Guest agent, command execution, file copy, MCP server, monitor, idle timeout: step 2.
- Windows, Android, launcher window, Mac: steps 3 to 5.
- `copy_in`, `startup` and `monitor` config sections: rejected as unknown fields until step 2.

## Review Focus

1. The supervisor is killed without warning (Task Manager, crash, power loss). QEMU must stop too, and the next `petri` command must delete the leftover run folder. Tests: Task 4 `job_kills_child_when_dropped`, Task 5 `sweep_removes_only_unlocked`, Task 14 `hard_kill_leaves_nothing`.
2. A download is cut off or the wrong bytes arrive, or an image build fails halfway. Nothing half-written may be used later. Tests: Task 6 `wrong_digest_leaves_no_file` and `cut_off_download_leaves_no_file`, Task 13 `dropped_guard_removes_partial_image`.
3. The profile path has spaces, commas or non-ASCII letters, or is very long. QEMU options must still parse and a too-long socket path must give a clear message. Tests: Task 5 `socket_path_limit`, Task 9 `commas_and_spaces_survive`.
4. A socket file is left behind by a dead sandbox. `petri list` and `petri stop` must answer within about a second. Tests: Task 11 `dead_socket_answers_fast`, Task 12 `list_skips_dead_folder`.
5. A prerequisite is missing: no QEMU, the Windows feature is off, no image, an OS that is not built yet. Each message names the next command to run. Tests: Task 7 `setup_reports_missing_qemu`, Task 12 `run_without_engine_points_to_setup` and `other_os_says_not_yet`.

## File map

```
Cargo.toml, rust-toolchain.toml, .cargo/config.toml, .gitignore, .githooks/pre-commit
LICENSE-MIT, LICENSE-APACHE, README.md
docs/engine-notes.md            results of checks against the real QEMU
docs/measurements.md            start-time and image-size numbers
xtask/src/main.rs               dev commands: privacy-check, bench-start
xtask/src/privacy.rs            the privacy scanner
crates/petribox-core/src/
  lib.rs, error.rs
  spec.rs                       GuestOs, Hardware, VmSpec, NetworkMode
  config.rs                     TOML file + flags -> VmSpec
  os/mod.rs, os/windows.rs, os/other.rs   job object, detached spawn, permissions, sockets
  paths.rs                      DataPaths, redact_home
  rundir.rs                     RunDir, sweep
  fetch.rs                      verified downloads
  engine.rs                     Engine and Vm traits, GuestFacts
  images.rs                     ImageManifest, list, remove
  control.rs                    Request, Status, request()
  supervisor.rs                 supervise()
crates/petribox-core/tests/supervisor.rs      supervisor tests with a fake engine
crates/petribox-engine-qemu/src/
  lib.rs                        QemuEngine, QemuVm
  locate.rs                     find QEMU, version, WHPX check, pinned install
  qmp.rs                        QmpClient
  args.rs                       build_args, Tuning
  ready.rs                      READY and IDLE line parsing
  seed.rs                       cloud-init seed disk
  image_ubuntu.rs               the Ubuntu image build
crates/petribox-engine-qemu/assets/ubuntu-user-data.yaml
crates/petribox-cli/src/main.rs, src/output.rs, src/cmd/{setup,image,run,list,stop,reset,screenshot,supervise}.rs
crates/petribox-cli/tests/cli.rs     command tests without a VM
crates/petribox-cli/tests/real_vm.rs ignored tests that boot a real VM
```

---

### Task 1: Engine probe on the real machine

The spec makes this the first check. It needs the owner for one admin command, one reboot and one UAC prompt. Nothing is committed in this task; the notes file is committed in Task 2.

**Files:**
- Create: `docs/engine-notes.md`

**Interfaces:**
- Produces: `docs/engine-notes.md` with a "Chosen flags" section (`accel`, `cpu_base`, `firmware`) that Task 9 copies into `Tuning::default()`.

- [ ] **Step 1: Owner turns on Windows Hypervisor Platform and reboots**

It was off when this plan was written. In an elevated PowerShell:

```powershell
Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All -NoRestart
Restart-Computer
```

After the reboot, verify in a normal PowerShell:

```powershell
(Get-CimInstance Win32_OptionalFeature -Filter "Name='HypervisorPlatform'").InstallState
```

Expected: `1`

- [ ] **Step 2: Download and verify the pinned QEMU, then install it**

```powershell
$petri = "$env:LOCALAPPDATA\petribox"; $q = "$petri\engines\qemu-11.1.0"; $w = "$petri\probe"
New-Item -ItemType Directory -Force $w | Out-Null
curl.exe -L -A petri -o "$w\qemu-setup.exe" https://qemu.weilnetz.de/w64/2026/qemu-w64-setup-20260811.exe
(Get-FileHash "$w\qemu-setup.exe" -Algorithm SHA512).Hash.ToLower()
```

Expected: `5bcf9eed634e8575a37b74f445af41a2fe4106da512d0c30c368301d4c105037fdfab40a5287367a28a957624cddebbc8c07e16c88ab6634f554cdf3d16bf543`. Stop if it differs.

```powershell
Start-Process "$w\qemu-setup.exe" -ArgumentList '/S', "/D=$q" -Verb RunAs -Wait
& "$q\qemu-system-x86_64.exe" --version
```

The owner accepts the UAC prompt. Expected: the first line starts with `QEMU emulator version 11.1.0`.

- [ ] **Step 3: Download and verify the Ubuntu cloud image**

```powershell
$u = 'https://cloud-images.ubuntu.com/releases/26.04/release'
curl.exe -L -A petri -o "$w\ubuntu.img" "$u/ubuntu-26.04-server-cloudimg-amd64.img"
curl.exe -L -A petri -o "$w\SHA256SUMS" "$u/SHA256SUMS"
(Get-FileHash "$w\ubuntu.img" -Algorithm SHA256).Hash.ToLower()
Select-String -Path "$w\SHA256SUMS" -Pattern 'ubuntu-26.04-server-cloudimg-amd64.img$'
```

Expected: the two hashes match.

- [ ] **Step 4: Define the probe function**

```powershell
function Probe($name, $accel, $cpu, [bool]$uefi) {
  $d = "$w\$name"; New-Item -ItemType Directory -Force $d | Out-Null
  & "$q\qemu-img.exe" create -f qcow2 -b "$w\ubuntu.img" -F qcow2 "$d\disk.qcow2" | Out-Null
  $a = @('-nodefaults','-machine','q35','-accel',$accel,'-cpu',$cpu,'-smp','4','-m','4096M',
         '-drive',"if=virtio,format=qcow2,file=$d\disk.qcow2",'-display','none',
         '-serial',"file:$d\serial.log",'-qmp',"unix:$d\qmp.sock,server=on,wait=off",
         '-device','virtio-serial-pci',
         '-chardev',"socket,id=agent0,path=$d\agent.sock,server=on,wait=off",
         '-device','virtserialport,chardev=agent0,name=petribox.agent')
  if ($uefi) {
    Copy-Item "$q\share\edk2-i386-vars.fd" "$d\vars.fd"
    $a += @('-drive',"if=pflash,format=raw,unit=0,readonly=on,file=$q\share\edk2-x86_64-code.fd",
            '-drive',"if=pflash,format=raw,unit=1,file=$d\vars.fd")
  }
  $line = ($a | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } }) -join ' '
  $p = Start-Process "$q\qemu-system-x86_64.exe" -ArgumentList $line -PassThru -WindowStyle Hidden -RedirectStandardError "$d\qemu.err"
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.Elapsed.TotalSeconds -lt 180 -and -not $p.HasExited -and
         -not (Select-String -Path "$d\serial.log" -Pattern 'login:' -Quiet -ErrorAction SilentlyContinue)) { Start-Sleep -Milliseconds 500 }
  "{0}: exited={1} seconds={2:n1} sockets={3}" -f $name, $p.HasExited, $sw.Elapsed.TotalSeconds,
    ((Test-Path "$d\qmp.sock") -and (Test-Path "$d\agent.sock"))
  Select-String -Path "$d\serial.log" -Pattern 'smpboot: CPU0:|Brought up .* CPUs' -ErrorAction SilentlyContinue | ForEach-Object { $_.Line.Trim() }
  if ($p.HasExited) { Get-Content "$d\qemu.err" -TotalCount 5 } else { Stop-Process -Id $p.Id -Force }
}
$model = 'Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz'
```

- [ ] **Step 5: Run the first candidate**

```powershell
Probe 'uefi-host' 'whpx' "host,model-id=$model" $true
```

Pass means all of: `exited=False`, `sockets=True`, `seconds` under 120, a line containing `smpboot: CPU0: Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz`, and a line containing `Brought up 1 node, 4 CPUs`.

- [ ] **Step 6: If it did not pass, walk the fallbacks one change at a time**

Change one thing per run and keep the first combination that passes:

1. CPU base: `max`, then `EPYC-v4`, then `qemu64` in place of `host`.
2. Accelerator: `whpx,kernel-irqchip=off`.
3. Firmware: `$false` (BIOS).

Stop and report to the owner, without writing further code, if either of these holds after all fallbacks:

- No combination shows the requested model name. The spec says the owner then chooses what happens to the CPU name feature.
- `sockets=False` on every run. The control channel design then needs a new decision.

- [ ] **Step 7: Time the other firmware and check the loopback option**

```powershell
Probe 'bios' '<chosen accel>' "<chosen base>,model-id=$model" $false
& "$q\qemu-system-x86_64.exe" -h | Select-String -Context 0,14 '^-netdev user'
```

Record both `seconds` values. In the help text, look for a `-netdev user` option whose name contains `loopback`.

- [ ] **Step 8: Write `docs/engine-notes.md`**

Sections, with real values and no machine or user names:

```markdown
# Engine notes

QEMU 11.1.0, installer qemu-w64-setup-20260811.exe, checked 2026-12-XX.

## Chosen flags
- accel: ...
- cpu_base: ...
- firmware: uefi | bios
- display_device: virtio-vga (revisited in Task 14)

## Checks
- CPU name reaches the guest: pass, with the serial log line
- Unix domain sockets for QMP and the guest port: pass
- Seconds to login prompt, stock cloud image: UEFI ..., BIOS ...
- `-netdev user` can block host loopback: yes (option name) | no
- Pause and resume: filled in by Task 8
```

Choose the faster firmware if both passed. Move `ubuntu.img` to `%LOCALAPPDATA%\petribox\images\ubuntu\download\ubuntu-26.04-server-cloudimg-amd64.img`, where Task 13 finds it and skips the download, then delete the probe folder.

---

### Task 2: Repository foundation and privacy check

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `.cargo/config.toml`, `.gitignore`, `.githooks/pre-commit`, `LICENSE-MIT`, `LICENSE-APACHE`, `README.md`, `xtask/Cargo.toml`, `xtask/src/main.rs`, `xtask/src/privacy.rs`

**Interfaces:**
- Produces: `cargo xtask privacy-check [--staged]`, exit 0 when clean and 1 with one `path:line: rule` line per finding. It never prints the matched text.
- Produces in `xtask/src/privacy.rs`:
  - `pub enum Rule { WindowsProfilePath, UnixHomePath, Email, ProductKey, DenyListed }`
  - `pub struct Finding { pub path: String, pub line: usize, pub rule: Rule }`
  - `pub fn scan_text(path: &str, text: &str, deny: &[String]) -> Vec<Finding>`
  - `pub fn deny_list(env: &dyn Fn(&str) -> Option<String>, extra: Option<&str>) -> Vec<String>`

- [ ] **Step 1: Create the repository with the right identity**

```bash
git init -b main
git config --local user.name "KuchiSofts"
git config --local user.email "32385966+KuchiSofts@users.noreply.github.com"
git config --local core.hooksPath .githooks
```

- [ ] **Step 2: Write the workspace files**

- `Cargo.toml`: workspace with `resolver = "3"`, members `crates/*` and `xtask`, and `[workspace.package]` holding `version = "0.1.0"`, `edition = "2024"`, `license = "MIT OR Apache-2.0"`.
- `rust-toolchain.toml`: `channel = "1.100.0"`.
- `.cargo/config.toml`: alias `xtask = "run -q -p xtask --"`.
- `.gitignore`: `/target`, `*.qcow2`, `*.img`, `*.iso`, `*.partial`, `/petribox-report*`, `*.local.toml`, `.env`, `.claude/settings.local.json`, `.privacy-denylist`.
- `.githooks/pre-commit`: a `#!/bin/sh` script whose only command is `exec cargo run -q -p xtask -- privacy-check --staged`.
- `LICENSE-MIT` with the line `Copyright (c) 2026 KuchiSofts`, and the standard `LICENSE-APACHE` text.
- `README.md`: the name, one sentence from the spec's intent, and "Early development. See docs/superpowers/specs."

- [ ] **Step 3: Write the failing scanner tests in `xtask/src/privacy.rs`**

Inputs are built from parts so this file passes its own check.

```rust
fn rules(text: &str) -> Vec<Rule> { scan_text("f", text, &["WORKSTATION7".into()]).into_iter().map(|f| f.rule).collect() }

#[test] fn finds_profile_paths() {
    let bs = '\\';
    assert_eq!(rules(&format!("C:{bs}Users{bs}alice{bs}x")), [Rule::WindowsProfilePath]);
    assert_eq!(rules(&format!("c:/users/{}/x", "alice")), [Rule::WindowsProfilePath]);
    assert_eq!(rules(&format!("/{}/alice/x", "home")), [Rule::UnixHomePath]);
    assert_eq!(rules(&format!("/{}/alice/x", "Users")), [Rule::UnixHomePath]);
}
#[test] fn allows_generic_names() {
    for name in ["tester", "user", "username", "name", "public", "default"] {
        assert!(rules(&format!("/{}/{name}/x C:{}Users{}{name}", "home", '\\', '\\')).is_empty(), "{name}");
    }
}
#[test] fn finds_emails_outside_allowlist() {
    assert_eq!(rules(&format!("alice{}mail.test", '@')), [Rule::Email]);
    assert!(rules(&format!("1+bob{}users.noreply.github.com a{}example.com", '@', '@')).is_empty());
}
#[test] fn finds_product_keys() {
    assert_eq!(rules(&["ABCDE", "12345", "FGHIJ", "67890", "KLMNO"].join("-")), [Rule::ProductKey]);
}
#[test] fn finds_deny_listed_words_in_any_case() { assert_eq!(rules("built on workstation7 today"), [Rule::DenyListed]); }
#[test] fn allow_marker_skips_the_line() { assert!(rules(&format!("alice{}mail.test  privacy-check: allow", '@')).is_empty()); }
#[test] fn reports_line_numbers() { assert_eq!(scan_text("f", &format!("ok\n/{}/alice", "home"), &[])[0].line, 2); }
#[test] fn deny_list_from_env_and_file() {
    let env = |k: &str| match k { "USERNAME" => Some("Alice".into()), "COMPUTERNAME" => Some("PC".into()), _ => None };
    assert_eq!(deny_list(&env, Some("Real Name\n\n")), ["Alice", "Real Name"]); // entries under 3 characters are dropped
}
```

- [ ] **Step 4: Run the tests and see them fail**

Run: `cargo test -p xtask`
Expected: FAIL, `scan_text` not found.

- [ ] **Step 5: Implement the scanner and the command**

- `scan_text`: one pass per line with the `regex` crate; skip lines containing `privacy-check: allow`.
- `deny_list`: `USERNAME`, `COMPUTERNAME` and `USERDOMAIN` from the environment, plus non-empty lines of the optional `.privacy-denylist` file.
- `privacy-check`: scans `git ls-files`. With `--staged` it scans the staged content of `git diff --cached --name-only --diff-filter=ACM` through `git show :<path>`. Files containing a NUL byte are skipped.

- [ ] **Step 6: Run the tests and the command**

Run: `cargo test -p xtask` then `cargo xtask privacy-check`
Expected: tests PASS; the command exits 0.

- [ ] **Step 7: Commit, then verify the identity**

```bash
git add -A
git commit -m "chore: workspace, licenses, privacy check, design docs and engine notes"
git log -1 --format="%an <%ae>"
```

Expected: `KuchiSofts <32385966+KuchiSofts@users.noreply.github.com>`

---

### Task 3: Spec, config and errors

**Files:**
- Create: `crates/petribox-core/Cargo.toml`, `crates/petribox-core/src/lib.rs`, `src/error.rs`, `src/spec.rs`, `src/config.rs`

**Interfaces:**
- Produces in `error.rs` (messages are exact):

```rust
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config: {field}: {reason}")] Config { field: String, reason: String },
    #[error("{0} is not supported yet")] Unsupported(String),
    #[error("QEMU was not found. Run `petri setup`.")] MissingEngine,
    #[error("No {0} image yet. Run `petri image build {0}`.")] MissingImage(GuestOs),
    #[error("{0} is in use")] Busy(String),
    #[error("no sandbox with id {0}")] NoSuchSandbox(String),
    #[error("timed out: {0}")] Timeout(String),
    #[error("checksum mismatch for {0}")] Checksum(String),
    #[error("path too long for a control socket ({0} bytes, limit 100). Set PETRIBOX_HOME to a shorter folder.")] PathTooLong(usize),
    #[error("engine: {0}")] Engine(String),
    #[error("{context}: {source}")] Io { context: String, #[source] source: std::io::Error },
}
impl Error { pub fn code(&self) -> &'static str } // snake_case of the variant name: "config", "missing_engine", ...
pub type Result<T> = std::result::Result<T, Error>;
```

- Produces in `spec.rs`, all with `Serialize`, `Deserialize`, `Clone`, `Debug`, `PartialEq`, and `Copy` on the two enums:

```rust
pub enum GuestOs { Ubuntu, Windows11, WindowsXp, Android }   // text forms: ubuntu, windows11, windowsxp, android (Display, FromStr, serde)
pub enum NetworkMode { Nat, None }                           // text forms: nat, none
pub struct Hardware { pub cpus: u32, pub memory_mib: u64, pub cpu_name: Option<String>, pub display: (u32, u32) }
pub struct VmSpec { pub os: GuestOs, pub persist: Option<String>, pub hardware: Hardware, pub network: NetworkMode, pub headless: bool }
```

- Produces in `config.rs`:

```rust
#[derive(Default)] pub struct Overrides { pub cpus: Option<u32>, pub memory: Option<String>, pub cpu_name: Option<String>, pub display: Option<String>, pub no_net: bool, pub headless: bool }
pub fn resolve(target: &str, overrides: &Overrides, host_cpus: u32) -> Result<VmSpec>      // target: an OS name, or a path ending in .toml
pub fn resolve_str(toml_text: &str, overrides: &Overrides, host_cpus: u32) -> Result<VmSpec>
pub fn parse_memory(s: &str) -> Result<u64>          // "512M" -> 512, "4G" -> 4096
pub fn parse_display(s: &str) -> Result<(u32, u32)>  // "1920x1080"
```

- [ ] **Step 1: Write the failing tests in `config.rs`**

```rust
fn ov() -> Overrides { Overrides::default() }

#[test] fn defaults_for_an_os_name() {
    let s = resolve("ubuntu", &ov(), 16).unwrap();
    assert_eq!(s.os, GuestOs::Ubuntu);
    assert_eq!((s.hardware.cpus, s.hardware.memory_mib, s.hardware.display), (4, 4096, (1920, 1080)));
    assert_eq!(s.network, NetworkMode::Nat);
    assert!(s.persist.is_none() && !s.headless && s.hardware.cpu_name.is_none());
}
#[test] fn default_cpus_capped_by_host() { assert_eq!(resolve("ubuntu", &ov(), 2).unwrap().hardware.cpus, 2); }
#[test] fn flags_beat_the_file() {
    let file = "os = \"ubuntu\"\n[hardware]\ncpus = 2\nmemory = \"2G\"\n[network]\nmode = \"none\"";
    let s = resolve_str(file, &Overrides { cpus: Some(6), ..ov() }, 16).unwrap();
    assert_eq!((s.hardware.cpus, s.hardware.memory_mib, s.network), (6, 2048, NetworkMode::None));
}
#[test] fn persist_needs_a_name() {
    let s = resolve_str("os = \"ubuntu\"\npersist = true\nname = \"box-1\"", &ov(), 16).unwrap();
    assert_eq!(s.persist.as_deref(), Some("box-1"));
}
#[test] fn bad_values_name_their_field() {
    for (toml, field) in [
        ("os = \"ubuntu\"\n[hardware]\ncpus = 0", "hardware.cpus"),
        ("os = \"ubuntu\"\n[hardware]\ncpus = 99", "hardware.cpus"),
        ("os = \"ubuntu\"\n[hardware]\nmemory = \"4 gigs\"", "hardware.memory"),
        ("os = \"ubuntu\"\n[hardware]\nmemory = \"128M\"", "hardware.memory"),
        ("os = \"ubuntu\"\n[hardware]\ndisplay = \"big\"", "hardware.display"),
        ("os = \"ubuntu\"\npersist = true", "name"),
        ("os = \"ubuntu\"\npersist = true\nname = \"My Box\"", "name"),
        ("os = \"beos\"", "os"),
    ] {
        let err = resolve_str(toml, &ov(), 16).unwrap_err();
        assert!(matches!(&err, Error::Config { field: f, .. } if f == field), "{toml}: {err}");
    }
}
#[test] fn step_two_sections_are_unknown_fields() {
    let err = resolve_str("os = \"ubuntu\"\n[startup]\nrun = \"x\"", &ov(), 16).unwrap_err();
    assert!(err.to_string().contains("startup"));
}
#[test] fn cpu_name_fits_the_brand_string() {
    let ok = Overrides { cpu_name: Some("x".repeat(47)), ..ov() };
    assert!(resolve("ubuntu", &ok, 16).is_ok());
    for bad in ["x".repeat(48), "caf\u{e9}".to_string()] {
        let o = Overrides { cpu_name: Some(bad), ..ov() };
        assert!(matches!(resolve("ubuntu", &o, 16), Err(Error::Config { field, .. }) if field == "hardware.cpu_name"));
    }
}
#[test] fn other_systems_are_not_built_yet() {
    assert!(matches!(resolve("windows11", &ov(), 16), Err(Error::Unsupported(s)) if s == "windows11"));
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-core config`
Expected: FAIL, `resolve` not found.

- [ ] **Step 3: Implement**

Rules the tests do not spell out: memory accepts `<digits>M` or `<digits>G` with a 512 MiB minimum; display accepts 640x480 up to 7680x4320; a sandbox name matches `[a-z0-9-]{1,32}`; the file structs use `deny_unknown_fields`.

- [ ] **Step 4: Run and see them pass**

Run: `cargo test -p petribox-core config`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat(core): sandbox spec, config parsing and errors"
```

---

### Task 4: OS helpers

**Files:**
- Create: `crates/petribox-core/src/os/mod.rs`, `os/windows.rs`, `os/other.rs`

**Interfaces:**
- Produces in `petribox_core::os`:

```rust
pub struct KillOnDropJob { /* job object handle */ }
impl KillOnDropJob { pub fn new() -> Result<Self>; pub fn assign(&self, child: &std::process::Child) -> Result<()>; }
pub fn spawn_detached(cmd: &mut std::process::Command) -> Result<std::process::Child>   // no console, own process group; keeps any stdio the caller piped
pub fn own_process_group(cmd: &mut std::process::Command)                               // Ctrl+C in the console does not reach the child
pub fn restrict_to_current_user(dir: &Path) -> Result<()>
pub fn run_elevated(exe: &Path, args: &[String]) -> Result<i32>                         // UAC prompt, waits, returns the exit code
pub fn windows_feature_enabled(name: &str) -> Option<bool>
pub fn host_cpus() -> u32
pub use /* uds_windows on Windows, std::os::unix::net elsewhere */ {UnixListener, UnixStream};
pub fn connect_retry(path: &Path, timeout: Duration) -> Result<UnixStream>              // retries every 50 ms until the socket accepts
```

`os/other.rs` gives the same names for non-Windows hosts. Functions with no meaning there return `Error::Unsupported("this host")`.

- [ ] **Step 1: Write the failing tests in `os/windows.rs`**

```rust
#[test] fn job_kills_child_when_dropped() {
    let mut child = Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();
    let job = KillOnDropJob::new().unwrap();
    job.assign(&child).unwrap();
    drop(job);
    let t = Instant::now();
    while child.try_wait().unwrap().is_none() { assert!(t.elapsed() < Duration::from_secs(2)); sleep(Duration::from_millis(50)); }
}
#[test] fn detached_child_reports_its_exit_code() {
    let mut c = spawn_detached(Command::new("cmd").args(["/c", "exit 7"])).unwrap();
    assert_eq!(c.wait().unwrap().code(), Some(7));
}
#[test] fn restricted_folder_has_one_entry() {
    let dir = tempfile::tempdir().unwrap();
    restrict_to_current_user(dir.path()).unwrap();
    let out = Command::new("icacls").arg(dir.path()).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains(":(")).count(), 1);
}
#[test] fn connect_retry_waits_for_a_late_listener() {
    let dir = tempfile::tempdir().unwrap(); let path = dir.path().join("a.sock"); let p2 = path.clone();
    let t = thread::spawn(move || { sleep(Duration::from_millis(200)); let l = UnixListener::bind(&p2).unwrap(); l.accept().unwrap(); });
    assert!(connect_retry(&path, Duration::from_secs(2)).is_ok());
    t.join().unwrap();
}
#[test] fn connect_retry_gives_up() {
    let dir = tempfile::tempdir().unwrap(); let t = Instant::now();
    assert!(matches!(connect_retry(&dir.path().join("none.sock"), Duration::from_millis(300)), Err(Error::Timeout(_))));
    assert!(t.elapsed() < Duration::from_secs(1));
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-core os::`
Expected: FAIL, names not found.

- [ ] **Step 3: Implement**

- Job object: `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` through the `windows` crate.
- `spawn_detached`: creation flags `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`.
- `restrict_to_current_user`: read the current SID from `whoami /user /fo csv /nh`, then `icacls <dir> /inheritance:r /grant:r "*<sid>:(OI)(CI)F"`.
- `run_elevated`: PowerShell `Start-Process -Verb RunAs -Wait -PassThru` and return its `ExitCode`.
- `windows_feature_enabled`: PowerShell `Get-CimInstance Win32_OptionalFeature`, `InstallState` 1 means enabled.

- [ ] **Step 4: Run and see them pass**

Run: `cargo test -p petribox-core os::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat(core): job object, detached spawn, folder permissions, sockets"
```

---

### Task 5: Data folders and run folders

**Files:**
- Create: `crates/petribox-core/src/paths.rs`, `src/rundir.rs`

**Interfaces:**
- Consumes: `os::restrict_to_current_user`.
- Produces:

```rust
#[derive(Clone, Debug)] pub struct DataPaths { pub root: PathBuf }
impl DataPaths {
    pub fn resolve(env: &dyn Fn(&str) -> Option<String>) -> Result<DataPaths>   // PETRIBOX_HOME, else <local app data>/petribox
    pub fn engines(&self) -> PathBuf;    // root/engines
    pub fn images(&self) -> PathBuf;     // root/images
    pub fn image_dir(&self, os: GuestOs) -> PathBuf;     // root/images/<os>
    pub fn golden_disk(&self, os: GuestOs) -> PathBuf;   // root/images/<os>/disk.qcow2
    pub fn sandboxes(&self) -> PathBuf;  // root/sandboxes
    pub fn sandbox_dir(&self, name: &str) -> PathBuf;
    pub fn run(&self) -> PathBuf;        // root/run
}
pub fn redact_home(path: &Path, home: &Path) -> String

pub struct RunDir { pub id: String, pub path: PathBuf, /* held lock file */ }
impl RunDir {
    pub fn create(paths: &DataPaths) -> Result<RunDir>    // 8 lowercase hex id, folder restricted to the current user, `lock` file held exclusively
    pub fn socket(&self, name: &str) -> Result<PathBuf>   // <path>/<name>.sock, Err(PathTooLong) above 100 bytes
    pub fn remove(self) -> Result<()>                     // releases the lock, deletes the folder, retries for up to 5 s
}
pub const LOCKLESS_GRACE: Duration = Duration::from_secs(60);
pub fn sweep(paths: &DataPaths, lockless_grace: Duration) -> Result<Vec<String>>   // ids of deleted folders
pub fn list_ids(paths: &DataPaths) -> Result<Vec<String>>
```

- [ ] **Step 1: Write the failing tests**

```rust
fn paths() -> (tempfile::TempDir, DataPaths) { let d = tempfile::tempdir().unwrap(); let p = DataPaths { root: d.path().into() }; (d, p) }

#[test] fn petribox_home_wins() {
    let p = DataPaths::resolve(&|k| (k == "PETRIBOX_HOME").then(|| "X:/data".to_string())).unwrap();
    assert_eq!(p.root, PathBuf::from("X:/data"));
}
#[test] fn create_makes_a_locked_folder() {
    let (_d, p) = paths(); let r = RunDir::create(&p).unwrap();
    assert!(r.id.len() == 8 && r.id.chars().all(|c| c.is_ascii_hexdigit()));
    let f = File::options().write(true).open(r.path.join("lock")).unwrap();
    assert!(f.try_lock().is_err());
    #[cfg(windows)] {
        let out = Command::new("icacls").arg(&r.path).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains(":(")).count(), 1);
    }
}
#[test] fn sweep_removes_only_unlocked() {
    let (_d, p) = paths(); let live = RunDir::create(&p).unwrap();
    let dead = p.run().join("deadbeef"); fs::create_dir_all(&dead).unwrap(); fs::write(dead.join("lock"), "").unwrap();
    assert_eq!(sweep(&p, LOCKLESS_GRACE).unwrap(), ["deadbeef"]);
    assert!(live.path.exists() && !dead.exists());
}
#[test] fn folder_without_lock_goes_after_the_grace_period() {
    let (_d, p) = paths(); fs::create_dir_all(p.run().join("cafe0001")).unwrap();
    assert!(sweep(&p, LOCKLESS_GRACE).unwrap().is_empty());
    assert_eq!(sweep(&p, Duration::ZERO).unwrap(), ["cafe0001"]);
}
#[test] fn remove_deletes_the_folder() { let (_d, p) = paths(); let r = RunDir::create(&p).unwrap(); let path = r.path.clone(); r.remove().unwrap(); assert!(!path.exists()); }
#[test] fn socket_path_limit() {
    let d = tempfile::tempdir().unwrap();
    for root in [d.path().join("x".repeat(120)), d.path().join("\u{e9}".repeat(60))] {
        let r = RunDir::create(&DataPaths { root }).unwrap();
        assert!(matches!(r.socket("qmp"), Err(Error::PathTooLong(_))));
    }
    let (_d2, p) = paths();
    assert!(RunDir::create(&p).unwrap().socket("qmp").unwrap().ends_with("qmp.sock"));
}
#[test] fn home_is_redacted() {
    let home = Path::new("H:/people/me");
    assert_eq!(redact_home(&home.join("a"), home), format!("~{}a", std::path::MAIN_SEPARATOR));
    assert_eq!(redact_home(Path::new("Z:/else"), home), "Z:/else");
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-core rundir paths`
Expected: FAIL, names not found.

- [ ] **Step 3: Implement**

Use `std::fs::File::try_lock` for the lock. `sweep` deletes a folder when its `lock` file can be locked, or when it has no `lock` file and is older than the grace period. The socket limit counts UTF-8 bytes.

- [ ] **Step 4: Run and see them pass**

Run: `cargo test -p petribox-core`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat(core): data folders, locked run folders and crash sweep"
```

---

### Task 6: Verified downloads

**Files:**
- Create: `crates/petribox-core/src/fetch.rs`

**Interfaces:**
- Produces:

```rust
pub enum Digest { Sha256(String), Sha512(String) }      // lowercase hex
pub fn download_verified(url: &str, digest: &Digest, dest: &Path, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<()>
pub fn fetch_text(url: &str) -> Result<String>          // for small files such as SHA256SUMS; 1 MiB limit
pub fn parse_sums(text: &str, file_name: &str) -> Option<String>   // accepts "<hex>  name" and "<hex> *name"
pub fn sha256_file(path: &Path) -> Result<String>       // lowercase hex
pub fn sha512_file(path: &Path) -> Result<String>
```

`download_verified` writes to `<dest>.partial`, checks the digest, then renames. If `dest` already exists with the right digest it makes no request. Every request sends `User-Agent: petri`.

- [ ] **Step 1: Write the failing tests**

A helper `serve(body: Vec<u8>, declared_len: usize) -> (String, Arc<AtomicUsize>)` starts a `TcpListener` on `127.0.0.1:0` in a thread, answers every request with `Content-Length: declared_len` followed by `body`, counts requests, and returns the URL.

```rust
const BODY: &[u8] = b"hello petri";
fn good() -> Digest { use sha2::Digest as _; Digest::Sha256(sha2::Sha256::digest(BODY).iter().map(|b| format!("{b:02x}")).collect()) }

#[test] fn downloads_and_verifies() {
    let (url, _) = serve(BODY.to_vec(), BODY.len()); let d = tempfile::tempdir().unwrap(); let dest = d.path().join("f");
    download_verified(&url, &good(), &dest, &mut |_, _| {}).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), BODY);
    assert_eq!(Digest::Sha256(sha256_file(&dest).unwrap()), good());   // Digest derives PartialEq and Debug
}
#[test] fn wrong_digest_leaves_no_file() {
    let (url, _) = serve(BODY.to_vec(), BODY.len()); let d = tempfile::tempdir().unwrap(); let dest = d.path().join("f");
    let err = download_verified(&url, &Digest::Sha256("0".repeat(64)), &dest, &mut |_, _| {}).unwrap_err();
    assert!(matches!(err, Error::Checksum(_)));
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
}
#[test] fn cut_off_download_leaves_no_file() {
    let (url, _) = serve(BODY.to_vec(), BODY.len() + 100); let d = tempfile::tempdir().unwrap();
    assert!(download_verified(&url, &good(), &d.path().join("f"), &mut |_, _| {}).is_err());
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
}
#[test] fn valid_existing_file_needs_no_request() {
    let (url, hits) = serve(BODY.to_vec(), BODY.len()); let d = tempfile::tempdir().unwrap(); let dest = d.path().join("f");
    fs::write(&dest, BODY).unwrap();
    download_verified(&url, &good(), &dest, &mut |_, _| {}).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}
#[test] fn reads_both_sums_formats() {
    let text = format!("{a}  one.img\n{b} *two.img\n", a = "a".repeat(64), b = "b".repeat(64));
    assert_eq!(parse_sums(&text, "two.img"), Some("b".repeat(64)));
    assert_eq!(parse_sums(&text, "one.img"), Some("a".repeat(64)));
    assert_eq!(parse_sums(&text, "three.img"), None);
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-core fetch`
Expected: FAIL, names not found.

- [ ] **Step 3: Implement with `ureq` and `sha2`**

- [ ] **Step 4: Run and see them pass**

Run: `cargo test -p petribox-core fetch`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat(core): downloads verified by checksum"
```

---

### Task 7: Find QEMU and `petri setup`

**Files:**
- Create: `crates/petribox-engine-qemu/Cargo.toml`, `src/lib.rs`, `src/locate.rs`, `crates/petribox-cli/Cargo.toml` (binary named `petri`), `src/main.rs`, `src/output.rs`, `src/cmd/setup.rs`, `crates/petribox-cli/tests/cli.rs`

**Interfaces:**
- Consumes: `DataPaths`, `fetch::download_verified`, `os::run_elevated`, `os::windows_feature_enabled`.
- Produces in `petribox_engine_qemu::locate`:

```rust
pub const MIN_VERSION: (u32, u32, u32) = (11, 1, 0);
pub mod pin {
    pub const VERSION: &str = "11.1.0";
    pub const URL: &str = "https://qemu.weilnetz.de/w64/2026/qemu-w64-setup-20260811.exe";
    pub const SHA512: &str = "5bcf9eed634e8575a37b74f445af41a2fe4106da512d0c30c368301d4c105037fdfab40a5287367a28a957624cddebbc8c07e16c88ab6634f554cdf3d16bf543";
}
#[derive(Clone, Debug)] pub struct QemuInstall { pub dir: PathBuf, pub version: (u32, u32, u32) }
impl QemuInstall {
    pub fn system(&self) -> PathBuf;                  // dir/qemu-system-x86_64.exe
    pub fn img(&self) -> PathBuf;                     // dir/qemu-img.exe
    pub fn firmware_code(&self) -> PathBuf;           // dir/share/edk2-x86_64-code.fd
    pub fn firmware_vars_template(&self) -> PathBuf;  // dir/share/edk2-i386-vars.fd
}
pub fn parse_version(output: &str) -> Option<(u32, u32, u32)>
pub fn find_with(paths: &DataPaths, env: &dyn Fn(&str) -> Option<String>, version_of: &dyn Fn(&Path) -> Option<(u32, u32, u32)>) -> Result<QemuInstall>
pub fn find(paths: &DataPaths) -> Result<QemuInstall>
pub enum Whpx { Ok, FeatureOff, Failed(String) }
pub fn check_whpx(q: &QemuInstall) -> Whpx
pub fn install_pinned(paths: &DataPaths, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<QemuInstall>
```

- Produces in the CLI: `petri setup [--yes] [--json]`. JSON shape: `{"qemu": {"dir": "...", "version": "11.1.0"} | null, "whpx": "ok" | "feature_off" | "failed" | null, "ok": bool, "next": ["..."]}`. Exit 0 only when `ok` is true. The `next` entries are exact: "Run `petri setup --yes` to download QEMU 11.1.0 (196 MB) and install it." and "Run `petri setup --yes` to turn on the Windows Hypervisor Platform feature, then reboot."
- Produces in `output.rs`: `pub fn fail(json: bool, err: &petribox_core::Error) -> !`, which prints the message (or the JSON error object) and exits 1.

- [ ] **Step 1: Write the failing tests**

In `locate.rs`:

```rust
fn fake(dir: &Path) { fs::create_dir_all(dir).unwrap(); fs::write(dir.join("qemu-system-x86_64.exe"), "").unwrap(); }

#[test] fn parses_version() {
    assert_eq!(parse_version("QEMU emulator version 11.1.0 (v11.1.0-12345-gabcdef)\nCopyright"), Some((11, 1, 0)));
    assert_eq!(parse_version("nonsense"), None);
}
#[test] fn search_order() {
    let d = tempfile::tempdir().unwrap(); let paths = DataPaths { root: d.path().join("home") };
    let (a, b) = (d.path().join("a"), paths.engines().join("qemu-11.1.0")); fake(&a); fake(&b);
    let new = |_: &Path| Some((11, 1, 0));
    let with_env = |k: &str| (k == "PETRIBOX_QEMU_DIR").then(|| a.to_string_lossy().into_owned());
    assert_eq!(find_with(&paths, &with_env, &new).unwrap().dir, a);
    assert_eq!(find_with(&paths, &|_| None, &new).unwrap().dir, b);
}
#[test] fn too_old_counts_as_missing() {
    let d = tempfile::tempdir().unwrap(); let paths = DataPaths { root: d.path().into() }; fake(&paths.engines().join("qemu-10.2.0"));
    assert!(matches!(find_with(&paths, &|_| None, &|_| Some((10, 2, 0))), Err(Error::MissingEngine)));
}
```

In `tests/cli.rs`:

```rust
fn petri(home: &Path) -> assert_cmd::Command {
    let mut c = assert_cmd::Command::cargo_bin("petri").unwrap();
    c.env("PETRIBOX_HOME", home).env("PETRIBOX_QEMU_DIR", home.join("none")).env("ProgramFiles", home.join("none")).env("PATH", "");
    c
}
#[test] fn setup_reports_missing_qemu() {
    let d = tempfile::tempdir().unwrap();
    let out = petri(d.path()).args(["setup", "--json"]).assert().code(1).get_output().stdout.clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert!(v["qemu"].is_null() && v["ok"] == false);
    assert!(v["next"][0].as_str().unwrap().contains("petri setup --yes"));
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-engine-qemu locate` and `cargo test -p petribox-cli`
Expected: FAIL, names not found.

- [ ] **Step 3: Implement**

- Search order: `PETRIBOX_QEMU_DIR`, the highest `engines/qemu-*` folder, each `PATH` entry, `%ProgramFiles%\qemu`. A candidate counts when its version is at least `MIN_VERSION`.
- `check_whpx`: start `qemu-system-x86_64 -accel whpx -machine none -display none -S`. Still running after 3 seconds means `Ok`; kill it. If it exited, return `FeatureOff` when `windows_feature_enabled("HypervisorPlatform")` is `Some(false)`, otherwise `Failed` with the first line of stderr.
- `install_pinned`: `download_verified` with `Digest::Sha512` into `engines/`, then `run_elevated(installer, ["/S", "/D=<engines>/qemu-11.1.0"])`, then delete the installer.
- `petri setup`: without `--yes` it only reports when stdin is not a terminal, and asks before each action when it is. With `--yes` it installs QEMU if missing and enables the Windows feature if off (`run_elevated` on `dism.exe /online /enable-feature /featurename:HypervisorPlatform /all /norestart`), then says a reboot is needed.

- [ ] **Step 4: Run the tests, then run the command on the real machine**

Run: `cargo test -p petribox-engine-qemu locate`, `cargo test -p petribox-cli`, then `cargo run -p petribox-cli -- setup --json`
Expected: tests PASS; the real run prints `"version":"11.1.0"`, `"whpx":"ok"`, `"ok":true` (Task 1 installed it).

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat: locate QEMU, check WHPX, petri setup"
```

---

### Task 8: QMP client

**Files:**
- Create: `crates/petribox-engine-qemu/src/qmp.rs`
- Modify: `docs/engine-notes.md` (pause and resume line)

**Interfaces:**
- Consumes: `os::{UnixListener, UnixStream, connect_retry}`.
- Produces:

```rust
pub struct QmpClient<S: Read + Write> { /* ... */ }
impl<S: Read + Write> QmpClient<S> {
    pub fn handshake(stream: S) -> Result<Self>       // reads the greeting, sends qmp_capabilities, waits for its reply
    pub fn execute(&mut self, command: &str, arguments: Option<serde_json::Value>) -> Result<serde_json::Value>
}
```

`execute` skips lines that carry an `event` key, returns the `return` value, and maps an `error` reply to `Error::Engine(<desc>)`. A closed stream is `Error::Engine("QMP connection closed")`.

- [ ] **Step 1: Write the failing tests**

A helper `server(script: Vec<&'static str>) -> (PathBuf, JoinHandle<Vec<String>>)` binds a `UnixListener` in a temp folder, accepts one client, writes the greeting `{"QMP": {"version": {}, "capabilities": []}}`, then for each line it receives writes the next entry of `script`, and returns the lines it received.

```rust
#[test] fn handshake_then_command() {
    let (path, h) = server(vec![r#"{"return": {}}"#, r#"{"return": {"status": "running", "running": true}}"#]);
    let mut c = QmpClient::handshake(connect_retry(&path, Duration::from_secs(2)).unwrap()).unwrap();
    assert_eq!(c.execute("query-status", None).unwrap()["status"], "running");
    drop(c);
    let got = h.join().unwrap();
    assert!(got[0].contains("qmp_capabilities") && got[1].contains("query-status"));
}
#[test] fn events_are_skipped() {
    let reply = "{\"event\": \"RESUME\", \"timestamp\": {}}\n{\"return\": {\"ok\": 1}}";
    let (path, _h) = server(vec![r#"{"return": {}}"#, reply]);
    let mut c = QmpClient::handshake(connect_retry(&path, Duration::from_secs(2)).unwrap()).unwrap();
    assert_eq!(c.execute("cont", None).unwrap()["ok"], 1);
}
#[test] fn error_reply_becomes_engine_error() {
    let (path, _h) = server(vec![r#"{"return": {}}"#, r#"{"error": {"class": "GenericError", "desc": "nope"}}"#]);
    let mut c = QmpClient::handshake(connect_retry(&path, Duration::from_secs(2)).unwrap()).unwrap();
    assert!(matches!(c.execute("x", None), Err(Error::Engine(d)) if d == "nope"));
}
#[test] fn closed_stream_is_an_error_not_a_hang() {
    let (path, _h) = server(vec![r#"{"return": {}}"#]);   // server stops answering and closes
    let mut c = QmpClient::handshake(connect_retry(&path, Duration::from_secs(2)).unwrap()).unwrap();
    assert!(c.execute("query-status", None).is_err());
}
#[test] #[ignore = "needs QEMU"] fn real_qemu_pause_and_resume() {
    // start: qemu-system-x86_64 -nodefaults -machine q35 -accel whpx -display none -qmp unix:<tmp>/qmp.sock,server=on,wait=off
    // assert query-status == "running"; execute "stop" -> "paused"; execute "cont" -> "running"; execute "quit"; the process exits within 5 s
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-engine-qemu qmp`
Expected: FAIL, `QmpClient` not found.

- [ ] **Step 3: Implement**

Line-delimited JSON. Set a 5 second read timeout on the stream in callers that connect to a real socket.

- [ ] **Step 4: Run the tests, then the real one**

Run: `cargo test -p petribox-engine-qemu qmp`, then `cargo test -p petribox-engine-qemu qmp -- --ignored`
Expected: PASS for both. Write "Pause and resume: pass" (or the failure text) into `docs/engine-notes.md`. A failure here does not block this plan; pause is only needed for the warm spare in step 5.

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat(qemu): QMP client over a Unix domain socket"
```

---

### Task 9: QEMU command line

**Files:**
- Create: `crates/petribox-engine-qemu/src/args.rs`

**Interfaces:**
- Consumes: `QemuInstall`, `VmSpec`.
- Produces:

```rust
#[derive(Clone, Copy, PartialEq, Debug)] pub enum Firmware { Uefi, Bios }
#[derive(Clone, Debug)] pub struct Tuning { pub accel: String, pub cpu_base: String, pub firmware: Firmware, pub display_device: String }
impl Default for Tuning   // the "Chosen flags" from docs/engine-notes.md
pub struct VmFiles<'a> { pub disk: &'a Path, pub seed: Option<&'a Path>, pub vars: Option<&'a Path>, pub qmp_sock: &'a Path, pub agent_sock: &'a Path, pub serial_log: &'a Path }
pub fn escape_opt(value: &str) -> String    // doubles every comma
pub fn build_args(q: &QemuInstall, spec: &VmSpec, files: &VmFiles, tuning: &Tuning, title: &str) -> Vec<String>
```

Reference output for the default spec with `Tuning { accel: "whpx", cpu_base: "host", firmware: Uefi, display_device: "virtio-vga" }`, one argument per line, placeholders in angle brackets:

```
-name <title>
-nodefaults
-machine q35
-accel whpx
-cpu host
-smp 4
-m 4096M
-rtc base=utc
-drive if=pflash,format=raw,unit=0,readonly=on,file=<firmware_code>
-drive if=pflash,format=raw,unit=1,file=<vars>
-drive if=virtio,format=qcow2,discard=unmap,file=<disk>
-netdev user,id=n0
-device virtio-net-pci,netdev=n0
-device virtio-vga,xres=1920,yres=1080
-display sdl
-device qemu-xhci
-device usb-tablet
-device virtio-serial-pci
-chardev socket,id=agent0,path=<agent_sock>,server=on,wait=off
-device virtserialport,chardev=agent0,name=petribox.agent
-qmp unix:<qmp_sock>,server=on,wait=off
-serial file:<serial_log>
```

Variations: `cpu_name` appends `,model-id=<escaped name>` to `-cpu`. `NetworkMode::None` replaces the two network arguments with `-nic none`. `headless` uses `-display none`. `Firmware::Bios` drops both pflash drives. A seed adds `-drive if=virtio,format=raw,readonly=on,file=<seed>` after the main disk. Every path and the title go through `escape_opt`.

- [ ] **Step 1: Write the failing tests**

```rust
fn spec() -> VmSpec { petribox_core::config::resolve("ubuntu", &Default::default(), 16).unwrap() }
fn q() -> QemuInstall { QemuInstall { dir: "Q".into(), version: (11, 1, 0) } }
fn tuning() -> Tuning { Tuning { accel: "whpx".into(), cpu_base: "host".into(), firmware: Firmware::Uefi, display_device: "virtio-vga".into() } }
fn args(spec: &VmSpec, t: &Tuning) -> Vec<String> {
    let f = VmFiles { disk: Path::new("R/disk.qcow2"), seed: None, vars: Some(Path::new("R/vars.fd")),
                      qmp_sock: Path::new("R/qmp.sock"), agent_sock: Path::new("R/agent.sock"), serial_log: Path::new("R/serial.log") };
    build_args(&q(), spec, &f, t, "petribox ubuntu 3fa9c2d1")
}
fn has(a: &[String], flag: &str, value: &str) -> bool { a.windows(2).any(|w| w[0] == flag && w[1] == value) }

#[test] fn default_matches_the_reference() {
    let a = args(&spec(), &tuning());
    assert_eq!(a.len(), 43);
    assert_eq!(&a[..8], ["-name", "petribox ubuntu 3fa9c2d1", "-nodefaults", "-machine", "q35", "-accel", "whpx", "-cpu"]);
    for (f, v) in [("-cpu", "host"), ("-smp", "4"), ("-m", "4096M"), ("-rtc", "base=utc"), ("-display", "sdl"),
                   ("-device", "virtio-vga,xres=1920,yres=1080"), ("-device", "usb-tablet"), ("-netdev", "user,id=n0"),
                   ("-drive", "if=virtio,format=qcow2,discard=unmap,file=R/disk.qcow2"),
                   ("-chardev", "socket,id=agent0,path=R/agent.sock,server=on,wait=off"),
                   ("-device", "virtserialport,chardev=agent0,name=petribox.agent"),
                   ("-qmp", "unix:R/qmp.sock,server=on,wait=off"), ("-serial", "file:R/serial.log")] {
        assert!(has(&a, f, v), "{f} {v}");
    }
}
#[test] fn hardware_and_switches() {
    let mut s = spec();
    s.hardware = Hardware { cpus: 2, memory_mib: 2048, cpu_name: Some("Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz".into()), display: (1280, 720) };
    s.network = NetworkMode::None; s.headless = true;
    let a = args(&s, &Tuning { firmware: Firmware::Bios, ..tuning() });
    assert!(has(&a, "-cpu", "host,model-id=Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"));
    assert!(has(&a, "-smp", "2") && has(&a, "-m", "2048M") && has(&a, "-nic", "none") && has(&a, "-display", "none"));
    assert!(has(&a, "-device", "virtio-vga,xres=1280,yres=720"));
    assert!(!a.iter().any(|x| x.contains("pflash") || x.contains("netdev")));
}
#[test] fn commas_and_spaces_survive() {
    let mut s = spec(); s.hardware.cpu_name = Some("Fast, Cheap CPU".into());
    let f = VmFiles { disk: Path::new("My Files, old/disk.qcow2"), seed: Some(Path::new("R/seed.img")), vars: Some(Path::new("R/vars.fd")),
                      qmp_sock: Path::new("R/qmp.sock"), agent_sock: Path::new("R/agent.sock"), serial_log: Path::new("R/serial.log") };
    let a = build_args(&q(), &s, &f, &tuning(), "t");
    assert!(has(&a, "-cpu", "host,model-id=Fast,, Cheap CPU"));
    assert!(has(&a, "-drive", "if=virtio,format=qcow2,discard=unmap,file=My Files,, old/disk.qcow2"));
    assert!(has(&a, "-drive", "if=virtio,format=raw,readonly=on,file=R/seed.img"));
}
#[test] fn no_tcp_anywhere() {
    for a in args(&spec(), &tuning()) { for bad in ["tcp", "telnet", "127.0.0.1", "localhost", "hostfwd"] { assert!(!a.contains(bad), "{a}"); } }
}
#[test] fn default_tuning_matches_engine_notes() {
    let notes = include_str!("../../../docs/engine-notes.md");
    let value = |key: &str| notes.lines().find_map(|l| l.strip_prefix(&format!("- {key}: "))).unwrap().split_whitespace().next().unwrap().to_string();
    let t = Tuning::default();
    assert_eq!((t.accel, t.cpu_base, t.display_device), (value("accel"), value("cpu_base"), value("display_device")));
    assert_eq!(t.firmware, if value("firmware") == "uefi" { Firmware::Uefi } else { Firmware::Bios });
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-engine-qemu args`
Expected: FAIL, `build_args` not found.

- [ ] **Step 3: Implement**

Paths are written with `Path::display`. If Task 1 found a loopback-blocking option for `-netdev user`, add it to the `user,id=n0` value and to the reference test.

- [ ] **Step 4: Run and see them pass**

Run: `cargo test -p petribox-engine-qemu args`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat(qemu): command line builder"
```

---

### Task 10: Engine interface and QEMU launch

**Files:**
- Create: `crates/petribox-core/src/engine.rs`, `crates/petribox-engine-qemu/src/ready.rs`
- Modify: `crates/petribox-engine-qemu/src/lib.rs`

**Interfaces:**
- Consumes: `RunDir`, `VmSpec`, `QmpClient`, `build_args`, `KillOnDropJob`, `own_process_group`, `connect_retry`.
- Produces in `petribox_core::engine`:

```rust
#[derive(Clone, Copy, Debug)] pub struct Capabilities { pub cpu_name: bool, pub agent: bool, pub snapshot_start: bool }
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuestFacts { pub cpus: u32, pub mem_total_kb: u64, pub mem_used_kb: u64, pub nics: u32, pub cpu_name: String }
#[derive(Clone, Copy, Debug, PartialEq)] pub enum ShutdownMode { Kill, Graceful { wait: Duration } }
pub trait Engine: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    fn create_overlay(&self, backing: &Path, overlay: &Path) -> Result<()>;
    fn launch(&self, spec: &VmSpec, run: &RunDir, disk: &Path) -> Result<Box<dyn Vm>>;
}
pub trait Vm: Send {
    fn pid(&self) -> u32;
    fn poll_ready(&mut self) -> Result<Option<GuestFacts>>;     // returns within about 100 ms
    fn try_wait_exit(&mut self) -> Result<Option<i32>>;
    fn screenshot(&mut self, dest: &Path) -> Result<()>;        // PNG
    fn shutdown(&mut self, mode: ShutdownMode) -> Result<()>;   // returns once the process is gone
}
```

- Produces in `petribox_engine_qemu`:

```rust
pub fn parse_ready(line: &str) -> Option<GuestFacts>    // ready.rs
pub fn parse_idle(line: &str) -> Option<u64>            // ready.rs
pub struct QemuEngine { pub install: QemuInstall, pub tuning: Tuning }
impl Engine for QemuEngine   // capabilities: cpu_name true, agent false, snapshot_start false
```

The guest line formats are exact. `cpu=` is last and takes the rest of the line:

```
READY cpus=4 mem_kb=4005432 used_kb=612344 nics=1 cpu=Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz
IDLE used_kb=700000
```

- [ ] **Step 1: Write the failing tests in `ready.rs`**

```rust
#[test] fn parses_ready() {
    let f = parse_ready("READY cpus=4 mem_kb=4005432 used_kb=612344 nics=1 cpu=Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz").unwrap();
    assert_eq!((f.cpus, f.mem_total_kb, f.mem_used_kb, f.nics), (4, 4005432, 612344, 1));
    assert_eq!(f.cpu_name, "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz");
}
#[test] fn cpu_name_may_contain_equals_and_spaces() { assert_eq!(parse_ready("READY cpus=1 mem_kb=1 used_kb=1 nics=0 cpu=a = b").unwrap().cpu_name, "a = b"); }
#[test] fn rejects_other_lines() { for l in ["", "hello", "READY cpus=x", "READY cpus=1"] { assert!(parse_ready(l).is_none(), "{l}"); } }
#[test] fn parses_idle() { assert_eq!(parse_idle("IDLE used_kb=700000"), Some(700000)); assert_eq!(parse_idle("READY"), None); }
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-engine-qemu ready`
Expected: FAIL, names not found.

- [ ] **Step 3: Implement the parsers, the traits and `QemuEngine`**

- `create_overlay`: `qemu-img create -f qcow2 -b <backing> -F qcow2 <overlay>`.
- `launch`: copy the vars template into the run folder when the firmware is UEFI; build the arguments with the sockets `qmp` and `agent` from `RunDir::socket`; start QEMU with `own_process_group`, stdout and stderr to `qemu.log` in the run folder, inside a `KillOnDropJob`; `connect_retry` both sockets with a 15 second limit; QMP handshake. If QEMU exits first, return `Error::Engine` with the first line of `qemu.log`.
- `poll_ready`: read from the guest port with a 100 ms timeout and return the first line that `parse_ready` accepts.
- `screenshot`: QMP `screendump` with `{"filename": <dest>, "format": "png"}`.
- `shutdown(Kill)`: QMP `quit`, wait up to 5 seconds, then kill the process. `shutdown(Graceful { wait })`: QMP `system_powerdown`, wait up to `wait` for exit, then do the `Kill` steps.

The window title is `petribox <os> <id>`.

- [ ] **Step 4: Run and see them pass**

Run: `cargo test -p petribox-engine-qemu`
Expected: PASS. The launch path is exercised against a real VM in Task 14.

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat: engine interface and QEMU launch"
```

---

### Task 11: Supervisor and control channel

**Files:**
- Create: `crates/petribox-core/src/control.rs`, `src/supervisor.rs`, `src/images.rs` (only `sandbox.json` helpers here; the rest in Task 13), `crates/petribox-core/tests/supervisor.rs`

**Interfaces:**
- Consumes: `Engine`, `Vm`, `RunDir`, `sweep`, `DataPaths`, `os::{UnixListener, connect_retry}`.
- Produces:

```rust
// control.rs
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)] pub enum State { Starting, Ready, Unresponsive, Closing }
#[derive(Serialize, Deserialize, Debug)] #[serde(tag = "cmd")] pub enum Request { Status, Stop { force: bool }, Screenshot { path: PathBuf } }
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Status { pub id: String, pub os: GuestOs, pub state: State, pub persist: Option<String>,
                    pub pid: u32 /* the VM process */, pub supervisor_pid: u32, pub headless: bool,
                    pub start_ms: Option<u64>, pub facts: Option<GuestFacts>, pub uptime_s: u64 }
pub fn request(run_dir: &Path, req: &Request, timeout: Duration) -> Result<Status>   // one JSON line each way over <run_dir>/ctl.sock

// supervisor.rs
pub const READY_TIMEOUT: Duration = Duration::from_secs(180);
pub const GRACEFUL_WAIT: Duration = Duration::from_secs(90);
pub struct Supervise<'a> { pub paths: &'a DataPaths, pub engine: &'a dyn Engine, pub spec: VmSpec, pub started: Instant,
                           pub ready_timeout: Duration, pub stop: Arc<AtomicBool> }
pub fn supervise(job: Supervise, on_change: &mut dyn FnMut(&Status)) -> Result<Status>
```

Behaviour of `supervise`, in order:

1. `sweep`. Fail with `MissingImage` if the golden disk is absent.
2. `RunDir::create`. For a persistent sandbox, lock `sandboxes/<name>/lock` or fail with `Busy(<name>)`, and write `sandboxes/<name>/sandbox.json` holding the OS.
3. Disk: `run/<id>/disk.qcow2` for a throwaway sandbox, `sandboxes/<name>/disk.qcow2` for a persistent one. Call `create_overlay` when the file does not exist.
4. Start the control listener, then `launch`. Call `on_change` with `Starting`.
5. Loop about every 100 ms: `poll_ready` (first facts set `Ready` and `start_ms` measured from `started`), `try_wait_exit`, pending requests, the `stop` flag. After `ready_timeout` with no facts the state becomes `Unresponsive` and the VM keeps running.
6. Leave the loop on VM exit, a `Stop` request or the flag. Set `Closing`. Shut down with `Kill` for a throwaway sandbox or when `force` is set, otherwise `Graceful { wait: GRACEFUL_WAIT }`.
7. Remove the run folder. On any error after step 2, also remove it before returning the error.

Once the listener is up, the supervisor writes only to `supervisor.log` in the run folder, with paths passed through `redact_home`.

- [ ] **Step 1: Write the failing tests in `tests/supervisor.rs`**

A `FakeEngine { ready_after: Option<Duration>, exit_after: Option<Duration>, fail_launch: bool, shutdowns: Arc<Mutex<Vec<ShutdownMode>>> }` implements `Engine`; its `create_overlay` writes an empty file and its VM follows the two timers. `setup()` returns a temp `DataPaths` with an empty file at `golden_disk(Ubuntu)`. `job(&paths, &engine, spec)` fills `Supervise` with `ready_timeout` 300 ms and a fresh flag. `spec()` is `resolve("ubuntu", &Default::default(), 16)`. `run_ids(&paths)` lists `paths.run()`. `wait_for_state(&paths, state)` polls `run_ids` and `request(Status)` until a sandbox reports that state, and returns its id.

```rust
#[test] fn throwaway_run_leaves_nothing() {
    let (paths, eng) = (setup(), FakeEngine::ready_then_exit(50, 300));
    let mut seen = vec![];
    supervise(job(&paths, &eng, spec()), &mut |s| seen.push(s.state)).unwrap();
    assert!(run_ids(&paths).is_empty());
    assert_eq!(seen, [State::Starting, State::Ready, State::Closing]);
}
#[test] fn persistent_disk_survives() {
    let (paths, eng) = (setup(), FakeEngine::ready_then_exit(50, 300));
    supervise(job(&paths, &eng, VmSpec { persist: Some("box-1".into()), ..spec() }), &mut |_| {}).unwrap();
    assert!(paths.sandbox_dir("box-1").join("disk.qcow2").exists() && paths.sandbox_dir("box-1").join("sandbox.json").exists());
    assert!(run_ids(&paths).is_empty());
}
#[test] fn stop_request_closes_a_throwaway_with_kill() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let p2 = paths.clone();
    let t = thread::spawn(move || { let id = wait_for_state(&p2, State::Ready); request(&p2.run().join(id), &Request::Stop { force: false }, Duration::from_secs(1)).unwrap(); });
    supervise(job(&paths, &eng, spec()), &mut |_| {}).unwrap(); t.join().unwrap();
    assert_eq!(*eng.shutdowns.lock().unwrap(), [ShutdownMode::Kill]);
}
#[test] fn persistent_stop_is_graceful_unless_forced() { /* same with persist: expect [Graceful { wait: GRACEFUL_WAIT }]; with force: true expect [Kill] */ }
#[test] fn same_name_twice_is_busy() { /* first runs in a thread until stopped; second returns Err(Error::Busy(n)) with n == "box-1" */ }
#[test] fn stop_flag_closes() { /* set job.stop after Ready; supervise returns Ok */ }
#[test] fn missing_image_is_reported() {
    let paths = setup(); fs::remove_file(paths.golden_disk(GuestOs::Ubuntu)).unwrap();
    assert!(matches!(supervise(job(&paths, &FakeEngine::ready_forever(50), spec()), &mut |_| {}), Err(Error::MissingImage(GuestOs::Ubuntu))));
}
#[test] fn failed_launch_cleans_up() {
    let paths = setup();
    assert!(matches!(supervise(job(&paths, &FakeEngine::failing(), spec()), &mut |_| {}), Err(Error::Engine(_))));
    assert!(run_ids(&paths).is_empty());
}
#[test] fn silent_guest_becomes_unresponsive_and_can_be_stopped() { /* ready_after None: Status shows Unresponsive after 300 ms; Stop returns Ok */ }
#[test] fn screenshot_request_reaches_the_vm() { /* fake writes "png" to the path; request(Screenshot { path }) then the file exists */ }
#[test] fn dead_socket_answers_fast() {
    let paths = setup(); let dir = paths.run().join("aaaa0000"); fs::create_dir_all(&dir).unwrap(); fs::write(dir.join("ctl.sock"), "").unwrap();
    let t = Instant::now();
    assert!(request(&dir, &Request::Status, Duration::from_secs(1)).is_err());
    assert!(t.elapsed() < Duration::from_millis(1500));
}
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-core --test supervisor`
Expected: FAIL, names not found.

- [ ] **Step 3: Implement `control.rs` and `supervisor.rs`**

The listener runs on its own thread and hands requests to the loop through a channel; each connection carries one request and one reply. A failed request is answered with `{"error": {"code", "message"}}`, which `request` turns back into an `Error`.

- [ ] **Step 4: Run and see them pass**

Run: `cargo test -p petribox-core`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat(core): supervisor lifecycle and control channel"
```

---

### Task 12: Commands: run, list, stop, reset, screenshot

**Files:**
- Create: `crates/petribox-cli/src/cmd/run.rs`, `list.rs`, `stop.rs`, `reset.rs`, `screenshot.rs`, `supervise.rs`
- Modify: `crates/petribox-cli/src/main.rs`, `tests/cli.rs`

**Interfaces:**
- Consumes: `config::resolve`, `supervise`, `request`, `list_ids`, `sweep`, `locate::find`, `QemuEngine`, `spawn_detached`.
- Produces these commands, each with `--json`:

```
petri run <os | file.toml> [--cpus N] [--memory SIZE] [--cpu-name TEXT] [--display WxH] [--no-net] [--headless] [--detach]
petri list
petri stop <id> [--force]  |  petri stop --all [--force]
petri reset <name>
petri screenshot <id> <file.png>
petri supervise              (hidden; reads a VmSpec as JSON on stdin)
```

Text output of an attached run (exact wording, values filled in):

```
Starting ubuntu sandbox 3fa9c2d1 ...
Ready in 8.4 s. 4 CPUs, 3911 MB, Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz
Close the window or press Ctrl+C to end. Everything inside is deleted.
```

For a persistent sandbox the last line is `Close the window or press Ctrl+C to end. Data is kept in sandbox 'box-1'.` With `--json`, `run` prints the final `Status` of the attached run, or the `Status` at `Ready` for `--detach`.

- [ ] **Step 1: Write the failing tests in `tests/cli.rs`**

```rust
#[test] fn run_without_engine_points_to_setup() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path()).args(["run", "ubuntu"]).assert().code(1).stderr(predicates::str::contains("petri setup"));
}
#[test] fn other_os_says_not_yet() {
    let d = tempfile::tempdir().unwrap();
    let out = petri(d.path()).args(["run", "windows11", "--json"]).assert().code(1).get_output().stdout.clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["error"]["code"], "unsupported");
    assert_eq!(v["error"]["message"], "windows11 is not supported yet");
}
#[test] fn bad_config_names_the_field() {
    let d = tempfile::tempdir().unwrap(); let f = d.path().join("t.toml"); std::fs::write(&f, "os = \"ubuntu\"\n[hardware]\ncpus = 0").unwrap();
    petri(d.path()).arg("run").arg(&f).assert().code(1).stderr(predicates::str::contains("hardware.cpus"));
}
#[test] fn list_is_empty_json_array() { let d = tempfile::tempdir().unwrap(); petri(d.path()).args(["list", "--json"]).assert().success().stdout("[]\n"); }
#[test] fn list_skips_dead_folder() {
    let d = tempfile::tempdir().unwrap(); let dead = d.path().join("run").join("aaaa0000");
    std::fs::create_dir_all(&dead).unwrap(); std::fs::write(dead.join("lock"), "").unwrap(); std::fs::write(dead.join("ctl.sock"), "").unwrap();
    petri(d.path()).args(["list", "--json"]).timeout(std::time::Duration::from_secs(5)).assert().success().stdout("[]\n");
    assert!(!dead.exists());
}
#[test] fn stop_unknown_id() { let d = tempfile::tempdir().unwrap(); petri(d.path()).args(["stop", "nope1234"]).assert().code(1).stderr(predicates::str::contains("no sandbox with id nope1234")); }
#[test] fn reset_unknown_name() { let d = tempfile::tempdir().unwrap(); petri(d.path()).args(["reset", "ghost"]).assert().code(1); }
```

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-cli`
Expected: FAIL, unknown subcommands.

- [ ] **Step 3: Implement**

- Order of checks in `run`: resolve the config, then `locate::find`, then the supervisor reports a missing image. A requested CPU name with `capabilities().cpu_name` false fails with `Unsupported("a CPU name on this engine")`.
- Attached `run` calls `supervise` in this process with `started` taken at the top of `main`, and a Ctrl+C handler (`ctrlc` crate) that sets the stop flag.
- `--detach` starts `petri supervise` through `spawn_detached` with stdin, stdout and stderr piped, writes the spec to its stdin, reads the first stdout line (`{"id":"..."}`, printed by `supervise` once the control socket is up), then polls `request(Status)` until the state is not `Starting` or the child exits. If the child exits first, its stderr is the error message.
- `list` runs `sweep`, then asks every run folder for `Status` with a 1 second timeout and leaves out the ones that do not answer. Text output is a table with the columns `ID`, `OS`, `STATE`, `UPTIME`, `KEPT`.
- `stop` and `screenshot` map a missing folder to `NoSuchSandbox`.
- `reset` fails with `Busy` while the sandbox runs, with `NoSuchSandbox` when the name does not exist, and otherwise deletes `sandboxes/<name>`.

- [ ] **Step 4: Run and see them pass**

Run: `cargo test -p petribox-cli`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "feat(cli): run, list, stop, reset, screenshot"
```

---

### Task 13: Ubuntu image build

**Files:**
- Create: `crates/petribox-engine-qemu/src/seed.rs`, `src/image_ubuntu.rs`, `assets/ubuntu-user-data.yaml`, `crates/petribox-cli/src/cmd/image.rs`
- Modify: `crates/petribox-core/src/images.rs`, `crates/petribox-cli/src/main.rs`

**Interfaces:**
- Consumes: `fetch::*`, `QemuInstall`, `build_args`, `QmpClient`, `parse_ready`, `parse_idle`, `DataPaths`.
- Produces:

```rust
// petribox_core::images
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ImageManifest { pub os: GuestOs, pub release: String, pub source_url: String, pub source_sha256: String,
                           pub built_utc: String, pub firmware: String, pub disk_bytes: u64, pub idle_used_kb: u64 }
pub fn load_manifest(paths: &DataPaths, os: GuestOs) -> Result<Option<ImageManifest>>   // images/<os>/manifest.json
pub fn list_images(paths: &DataPaths) -> Result<Vec<ImageManifest>>
pub fn remove_image(paths: &DataPaths, os: GuestOs) -> Result<()>     // Busy(<names>) while a persistent sandbox of that OS exists
pub struct PartialImage { /* files to delete on drop */ }
impl PartialImage { pub fn new(dir: &Path) -> Self; pub fn track(&mut self, file: &Path); pub fn commit(self, manifest: &ImageManifest) -> Result<()>; }

// petribox_engine_qemu
pub fn write_seed(path: &Path, user_data: &str, meta_data: &str) -> Result<()>    // 1 MiB FAT volume labelled CIDATA
pub const UBUNTU_RELEASE: &str = "26.04";
pub const UBUNTU_BASE_URL: &str = "https://cloud-images.ubuntu.com/releases/26.04/release";
pub const UBUNTU_FILE: &str = "ubuntu-26.04-server-cloudimg-amd64.img";
pub const UBUNTU_DISK_BUDGET: u64 = 5 * 1024 * 1024 * 1024;
pub const UBUNTU_IDLE_BUDGET_KB: u64 = 1024 * 1024;
pub enum BuildStage { Download(u64, Option<u64>), Install { elapsed_s: u64, last_line: String }, Settle, Seal }
pub fn build_ubuntu(q: &QemuInstall, tuning: &Tuning, paths: &DataPaths, progress: &mut dyn FnMut(BuildStage)) -> Result<ImageManifest>
```

- Produces commands: `petri image build ubuntu`, `petri image list`, `petri image remove <os>`.

`assets/ubuntu-user-data.yaml`, exact starting content:

```yaml
#cloud-config
hostname: sandbox
timezone: Etc/UTC
ssh_pwauth: false
apt:
  conf: |
    APT::Install-Recommends "false";
    APT::Install-Suggests "false";
users:
  - name: tester
    gecos: tester
    shell: /bin/bash
    groups: [adm, sudo]
    sudo: "ALL=(ALL) NOPASSWD:ALL"
    lock_passwd: false
    plain_text_passwd: tester
bootcmd:
  - |
    for p in snapd lxd-agent-loader ubuntu-pro-client unattended-upgrades update-notifier-common apport popularity-contest multipath-tools open-iscsi modemmanager packagekit fwupd plymouth open-vm-tools landscape-common; do
      apt-get purge -y "$p" || true
    done
    apt-get autoremove --purge -y || true
package_update: true
packages:
  - gdm3
  - ubuntu-session
  - gnome-terminal
  - nautilus
  - xwayland
  - yaru-theme-gtk
  - yaru-theme-icon
  - fonts-ubuntu
  - dconf-cli
write_files:
  - path: /etc/skel/.config/gnome-initial-setup-done
    content: "yes\n"
  - path: /etc/udev/rules.d/99-petribox.rules
    content: |
      SUBSYSTEM=="virtio-ports", ATTR{name}=="petribox.agent", MODE="0660", GROUP="tester"
  - path: /usr/local/bin/petribox-ready
    permissions: "0755"
    content: |
      #!/bin/sh
      port=/dev/virtio-ports/petribox.agent
      used() { awk '/^MemTotal:/{t=$2} /^MemAvailable:/{a=$2} END{print t-a}' /proc/meminfo; }
      total=$(awk '/^MemTotal:/{print $2}' /proc/meminfo)
      nics=$(ls /sys/class/net | grep -vc '^lo$')
      cpu=$(awk -F': ' '/^model name/{print $2; exit}' /proc/cpuinfo)
      printf 'READY cpus=%s mem_kb=%s used_kb=%s nics=%s cpu=%s\n' "$(nproc)" "$total" "$(used)" "$nics" "$cpu" > "$port"
      if [ -e /etc/petri/seal-pending ]; then
        sleep 45
        printf 'IDLE used_kb=%s\n' "$(used)" > "$port"
        sudo rm -f /etc/petri/seal-pending
        sudo fstrim -av
        sudo systemctl poweroff
      fi
  - path: /etc/xdg/autostart/petribox-ready.desktop
    content: |
      [Desktop Entry]
      Type=Application
      Name=petri ready signal
      Exec=/usr/local/bin/petribox-ready
      NoDisplay=true
  - path: /etc/petri/seal-pending
    content: "1\n"
  - path: /etc/dconf/profile/user
    content: |
      user-db:user
      system-db:local
  - path: /etc/dconf/db/local.d/00-petri
    content: |
      [org/gnome/desktop/interface]
      enable-animations=false
      [org/gnome/desktop/session]
      idle-delay=uint32 0
      [org/gnome/desktop/screensaver]
      lock-enabled=false
      [org/gnome/desktop/lockdown]
      disable-lock-screen=true
  - path: /etc/default/grub.d/99-petribox.cfg
    content: |
      GRUB_TIMEOUT=0
      GRUB_TIMEOUT_STYLE=hidden
      GRUB_CMDLINE_LINUX_DEFAULT="quiet console=tty1 console=ttyS0"
  - path: /etc/gdm3/custom.conf
    defer: true
    content: |
      [daemon]
      AutomaticLoginEnable=true
      AutomaticLogin=tester
runcmd:
  - systemctl mask systemd-networkd-wait-online.service NetworkManager-wait-online.service apt-daily.timer apt-daily-upgrade.timer man-db.timer motd-news.timer e2scrub_all.timer fstrim.timer
  - systemctl set-default graphical.target
  - dconf update
  - update-grub
  - apt-get clean
  - rm -rf /var/lib/apt/lists/*
  - journalctl --vacuum-size=1M
  - touch /etc/cloud/cloud-init.disabled
power_state:
  mode: poweroff
  timeout: 300
```

The meta-data file is `instance-id: petribox-ubuntu-26.04` and `local-hostname: sandbox`.

Build sequence in `build_ubuntu`:

1. `fetch_text(UBUNTU_BASE_URL/SHA256SUMS)`, `parse_sums` for `UBUNTU_FILE`, `download_verified` into `images/ubuntu/download/`.
2. Copy the download to `images/ubuntu/disk.partial.qcow2` and `qemu-img resize` it to 20G. Track it and every later temporary file in a `PartialImage`.
3. `write_seed` into the same folder.
4. Install boot: headless, networking on, the seed attached, serial log to a file. Report the last serial line through `BuildStage::Install` every few seconds. Wait for QEMU to exit, 45 minute limit.
5. Settle boot: headless, no seed. Read the guest port until an `IDLE` line arrives, then wait for QEMU to exit, 10 minute limit.
6. Seal: `qemu-img convert -O qcow2 disk.partial.qcow2 disk.qcow2`, make it read-only, measure its size, write the manifest through `PartialImage::commit`.
7. Any error: the dropped `PartialImage` deletes everything except the download cache. The error names the serial log copy kept at `images/ubuntu/last-build.log`.

`petri image build ubuntu` refuses when a manifest already exists and says to run `petri image remove ubuntu` first. After a build it prints the size and idle memory, and a warning line for each budget exceeded.

- [ ] **Step 1: Write the failing tests**

```rust
// seed.rs
#[test] fn seed_is_a_cidata_fat_volume() {
    let d = tempfile::tempdir().unwrap(); let p = d.path().join("seed.img");
    write_seed(&p, "#cloud-config\n", "instance-id: x\n").unwrap();
    let fs = fatfs::FileSystem::new(std::fs::File::open(&p).unwrap(), fatfs::FsOptions::new()).unwrap();
    assert_eq!(fs.volume_label().trim(), "CIDATA");
    let mut s = String::new(); fs.root_dir().open_file("user-data").unwrap().read_to_string(&mut s).unwrap();
    assert_eq!(s, "#cloud-config\n");
    assert!(fs.root_dir().open_file("meta-data").is_ok());
}
// image_ubuntu.rs
#[test] fn user_data_follows_the_design() {
    let y: serde_yaml::Value = serde_yaml::from_str(include_str!("../assets/ubuntu-user-data.yaml")).unwrap();
    assert_eq!(y["hostname"], "sandbox"); assert_eq!(y["timezone"], "Etc/UTC"); assert_eq!(y["users"][0]["name"], "tester");
    let text = include_str!("../assets/ubuntu-user-data.yaml");
    assert!(text.starts_with("#cloud-config\n") && text.contains("APT::Install-Recommends \"false\""));
    let pkgs: Vec<&str> = y["packages"].as_sequence().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(!pkgs.contains(&"snapd") && pkgs.contains(&"ubuntu-session"));
    assert!(y["bootcmd"][0].as_str().unwrap().contains("snapd"));
    assert!(text.contains("name=petribox.agent") || text.contains("ATTR{name}==\"petribox.agent\""));
}
// images.rs
#[test] fn dropped_guard_removes_partial_image() {
    let d = tempfile::tempdir().unwrap(); let f = d.path().join("disk.partial.qcow2"); fs::write(&f, "x").unwrap();
    { let mut g = PartialImage::new(d.path()); g.track(&f); }
    assert!(!f.exists() && !d.path().join("manifest.json").exists());
}
#[test] fn committed_guard_writes_the_manifest() { /* commit(&m) then load_manifest(...) == Some(m) and tracked temporaries are gone */ }
#[test] fn remove_refuses_while_a_persistent_sandbox_uses_it() {
    /* sandboxes/box-1/sandbox.json says ubuntu: remove_image -> Err(Busy(s)) with s containing "box-1"; after deleting the sandbox it succeeds */
}
```

Add a CLI test: `petri image list --json` on an empty home prints `[]`.

- [ ] **Step 2: Run and see them fail**

Run: `cargo test -p petribox-engine-qemu seed image_ubuntu`, `cargo test -p petribox-core images`
Expected: FAIL, names not found.

- [ ] **Step 3: Implement**

`write_seed` uses the `fatfs` crate: `format_volume` with the label `CIDATA`, then the two files. `serde_yaml` is a dev-dependency only.

- [ ] **Step 4: Run and see them pass**

Run: `cargo test --workspace`
Expected: PASS

- [ ] **Step 5: Build the real image**

Run: `cargo run --release -p petribox-cli -- image build ubuntu`
Expected: about 10 to 20 minutes, ending with the size and idle memory lines. Then `cargo run --release -p petribox-cli -- image list --json` shows one entry with `"os":"ubuntu"`.

If the install boot fails or the desktop does not come up, read `images/ubuntu/last-build.log`, change only `assets/ubuntu-user-data.yaml` (package names are the likely cause), rebuild, and record what changed and why in `docs/engine-notes.md`. Keep the rule from the spec: the real desktop shell, a terminal and a file manager stay, everything else goes.

- [ ] **Step 6: Commit**

```bash
git add -A && git commit -m "feat: stripped-down Ubuntu image build"
```

---

### Task 14: Acceptance on a real VM, start time, user guide

**Files:**
- Create: `crates/petribox-cli/tests/real_vm.rs`, `docs/measurements.md`
- Modify: `xtask/src/main.rs` (add `bench-start`), `README.md`, `crates/petribox-engine-qemu/src/args.rs` and `docs/engine-notes.md` if tuning changes

**Interfaces:**
- Consumes: the `petri` binary and its `--json` output.
- Produces: `cargo xtask bench-start [--runs 10]`, which prints and returns the median, minimum and maximum `start_ms`.

- [ ] **Step 1: Write the real-VM tests, all `#[ignore = "needs QEMU and the ubuntu image"]`**

They use the real data folder and the release binary. A helper `start(args) -> Status` runs `petri run ubuntu --detach --headless --json <args>`; `stop(id)` runs `petri stop <id>`.

```rust
#[test] fn default_sandbox_matches_the_defaults() {
    let s = start(&[]);
    let f = s.facts.unwrap();
    assert_eq!(s.state, State::Ready);
    assert_eq!((f.cpus, f.nics), (4, 1));
    assert!((3_600_000..=4_194_304).contains(&f.mem_total_kb));
    let png = tmp().join("shot.png"); petri(&["screenshot", &s.id, png.to_str().unwrap()]);
    assert_eq!(png_size(&png), (1920, 1080));           // width and height from the PNG header
    stop(&s.id);
    assert!(!run_dir(&s.id).exists());
}
#[test] fn hardware_flags_reach_the_guest() {
    let s = start(&["--cpus", "2", "--memory", "2G", "--display", "1280x720", "--no-net", "--cpu-name", "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"]);
    let f = s.facts.unwrap();
    assert_eq!((f.cpus, f.nics, f.cpu_name.as_str()), (2, 0, "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"));
    assert!((1_700_000..=2_097_152).contains(&f.mem_total_kb));
    /* screenshot is 1280x720 */
    stop(&s.id);
}
#[test] fn golden_image_is_never_written() {
    let before = sha256_file(&golden()).unwrap();
    let s = start(&[]); stop(&s.id);
    assert_eq!(sha256_file(&golden()).unwrap(), before);
}
#[test] fn hard_kill_leaves_nothing() {
    let s = start(&[]);
    Command::new("taskkill").args(["/F", "/PID", &s.supervisor_pid.to_string()]).status().unwrap();
    wait_until(Duration::from_secs(5), || !process_exists(s.pid));       // QEMU went with it
    assert_eq!(petri_json(&["list"]), serde_json::json!([]));
    assert!(!run_dir(&s.id).exists());
}
#[test] fn persistent_sandbox_keeps_its_disk_and_reset_removes_it() { /* run a config with persist + name, stop --force, disk exists; petri reset; folder gone */ }
```

- [ ] **Step 2: Run them**

Run: `cargo build --release && cargo test -p petribox-cli --test real_vm -- --ignored --test-threads 1`
Expected: PASS. Fix what fails before going on. Use `petri screenshot` to look at the guest when the desktop does not come up.

- [ ] **Step 3: Look at one windowed sandbox**

Run: `cargo run --release -p petribox-cli -- run ubuntu`
Expected: a window titled `petribox ubuntu <id>` showing the Ubuntu desktop logged in as `tester`, the three text lines from Task 12, and the run folder gone after the window is closed. The owner confirms the picture; a screenshot taken from a second terminal goes into the report to the owner, not into the repo.

- [ ] **Step 4: Implement `bench-start` and measure**

One run is thrown away, then each run is `petri run ubuntu --detach --json` (with a window), read `start_ms`, `petri stop`. Run: `cargo xtask bench-start --runs 10`.

Then try the alternatives and keep the fastest that still passes Step 2: display devices `VGA` and `bochs-display` in place of `virtio-vga`, and the other firmware. Each needs `Tuning::default()` changed and, for firmware, the image rebuilt. Update `docs/engine-notes.md` and the Task 9 tests when a default changes.

- [ ] **Step 5: Write `docs/measurements.md`**

Numbers only, no machine or user names: QEMU version, Ubuntu release, the chosen tuning, median, minimum and maximum start in seconds, image size on disk, idle memory, and whether each budget and the 10 second target were met.

- [ ] **Step 6: Decide what the measurement means**

- Median at or under 10 seconds: Task 15 is skipped.
- Median over 10 seconds: do Task 15, then measure again.
- Still over after Task 15: stop and report the numbers to the owner, who decides on the Hyper-V fast lane.

- [ ] **Step 7: Write the user guide in `README.md`**

Sections: what it is, requirements (Windows 11, the Windows Hypervisor Platform feature, about 6 GB of disk), quick start (`petri setup`, `petri image build ubuntu`, `petri run ubuntu`), the config file with the fields this step supports, and a "What a sandbox can reach" section stating plainly: networking is on by default; with it on the guest can reach the internet, the local network and services on this PC; `--no-net` turns it off; closing a sandbox is a normal file delete and does not shred disk blocks.

- [ ] **Step 8: Run everything, then commit**

Run: `cargo fmt --check && cargo clippy --workspace -- -D warnings && cargo test --workspace && cargo xtask privacy-check`
Expected: all pass.

```bash
git add -A && git commit -m "test: real-VM acceptance, start-time measurement, user guide"
```

---

### Task 15: Direct kernel boot (only if Task 14 Step 6 calls for it)

**Files:**
- Modify: `crates/petribox-engine-qemu/assets/ubuntu-user-data.yaml`, `src/image_ubuntu.rs`, `src/args.rs`, `crates/petribox-core/src/images.rs`

**Interfaces:**
- Changes: `ImageManifest` gains `pub kernel: Option<String>` and `pub initrd: Option<String>` (file names inside the image folder) and `pub root: Option<String>`. `VmFiles` gains `pub kernel: Option<(&'a Path, &'a Path, &'a str)>` (kernel, initrd, command line).

- [ ] **Step 1: Write the failing test in `args.rs`**

```rust
#[test] fn direct_kernel_boot_skips_firmware() {
    /* VmFiles with kernel: Some((K/vmlinuz, K/initrd.img, "root=LABEL=cloudimg-rootfs ro quiet console=ttyS0")) */
    assert!(has(&a, "-kernel", "K/vmlinuz") && has(&a, "-initrd", "K/initrd.img"));
    assert!(has(&a, "-append", "root=LABEL=cloudimg-rootfs ro quiet console=ttyS0"));
    assert!(!a.iter().any(|x| x.contains("pflash")));
}
```

- [ ] **Step 2: Run and see it fail**

Run: `cargo test -p petribox-engine-qemu args`
Expected: FAIL, no field `kernel`.

- [ ] **Step 3: Implement**

- During the install boot, attach a second writable 128 MiB FAT disk labelled `PETRIEXPORT` (made with `fatfs`). Add a `runcmd` entry that mounts it by label and copies `/boot/vmlinuz` and `/boot/initrd.img` onto it.
- After the settle boot, read both files off that disk with `fatfs` into the image folder and record them in the manifest with `root = "LABEL=cloudimg-rootfs"`.
- `launch` passes them through `VmFiles::kernel` when the manifest has them. With a kernel present, `build_args` leaves out the pflash drives whatever the firmware setting.

- [ ] **Step 4: Run the tests, rebuild the image, rerun Task 14 Steps 2, 4 and 5**

Expected: tests PASS and a new row in `docs/measurements.md`.

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "perf: boot the Ubuntu kernel directly"
```

# Your own installer image: implementation plan

> For agentic workers: use superpowers:executing-plans. Steps use checkbox syntax.

**Goal:** `petri image build custom --iso <file>` installs any ISO by hand in a window and keeps the result as the `custom` image; `petri run custom` starts throwaway copies of it.

**Architecture:** The install is a supervised run in a new install mode: an empty disk written directly, the ISO as a read-only CD. The CLI seals the disk into an image when the guest powers off. Sandboxes from a custom image take their firmware, firmware settings and CPU flags from the image, and are ready without an agent.

**Tech stack:** Rust workspace (`petribox-core`, `petribox-engine-qemu`, `petribox-cli`), QEMU with WHPX, QMP.

**Spec:** `docs/superpowers/specs/2026-12-13-own-installer-design.md`

## Global constraints

- Security first: the ISO is opened read-only and never copied; its full path is never stored or printed (file name only).
- Commits as `KuchiSofts <32385966+KuchiSofts@users.noreply.github.com>`; `cargo xtask privacy-check` before every commit.
- Gates: `cargo fmt --all --check`, `cargo clippy -q --workspace --all-targets -- -D warnings`, musl clippy for the agent, `cargo test -q --workspace`.
- Plain English in docs and messages; scanner at 0 hits.
- The app (`petribox-gui`) is Antigravity's; this plan stops at the engine, supervisor and CLI.

## Review focus

- An install that ends any way but a guest power-off (window closed, Ctrl+C, QEMU crash, host shutdown) leaves no image and no partial files.
- A hostile ISO file name (control characters, 300 characters, a path separator) in the manifest and in printed output.
- A guest restart during a Windows install (kind `windows`) is not taken as the end of the install.
- `petri exec`, `copy`, `copy-out`, `watch` on a custom sandbox fail with `no_agent`, never hang.
- Old manifests without `kind` or `vars.fd` still load and run as before.

---

### Task 1: Types

**Files:** `petribox-core/src/{spec.rs,images.rs,error.rs,config.rs}`, `petribox-cli/src/cmd/image.rs` (error text only).

- `GuestOs::Custom` (`"custom"`), in `ALL`.
- `pub enum SystemKind { Windows, Other }`, serde lowercase, `FromStr`.
- `ImageManifest.kind: Option<SystemKind>` with `#[serde(default)]`.
- `Error::NoAgent(String)`, code `no_agent`, added to `CODES`. Text: "This system has no Petribox agent, so {0} cannot reach it."
- `config::resolve("custom")` resolves like Windows 11.
- Tests: `custom_round_trips_as_text`, `an_old_manifest_has_no_kind`, `no_agent_keeps_its_code_over_the_control_channel`, `custom_resolves_with_the_usual_hardware`.

### Task 2: A run takes its settings from the image

**Files:** `petribox-engine-qemu/src/{vm.rs,args.rs}`.

- `launch` loads the manifest for every run. `firmware` from the manifest (`"bios"` gives `Firmware::Bios`) overrides `Tuning.firmware`; `kind == Some(Windows)` hides VMX and XSAVE under WHPX, like Windows 11.
- A UEFI run copies `images/<os>/vars.fd` when it exists, else the firmware's template.
- Tests: `a_bios_image_boots_without_uefi`, `a_windows_kind_hides_vmx_and_xsave`, `an_image_with_its_own_firmware_settings_starts_from_them`.

### Task 3: Ready without an agent

**Files:** `petribox-core/src/{engine.rs,supervisor.rs}`, `petribox-engine-qemu/src/vm.rs`.

- `Vm::reports_ready(&self) -> bool` (default `true`); `QemuVm` returns `false` for an `os = custom` image.
- The supervisor enters `Ready` right after launch for such a VM (no facts, no agent) and answers Stats, CopyIn, Run, ProcStats and CopyOut with `NoAgent(<command>)`.
- Tests (fake engine in `tests/supervisor.rs`): `a_vm_without_an_agent_is_ready_at_once`, `agent_requests_to_a_vm_without_one_say_no_agent`.

### Task 4: Restart or power-off

**Files:** `petribox-engine-qemu/src/{qmp.rs,vm.rs}`.

- `QmpClient` keeps the last `SHUTDOWN` event's `reason` instead of dropping events; `QemuVm::ended_by_reset(&mut self) -> bool` reads pending events after QEMU exits (`guest-reset` means a restart).
- Tests: `a_shutdown_event_reason_is_kept` (scripted QMP stream), `commands_still_skip_events`.

### Task 5: Install mode in the supervisor

**Files:** `petribox-core/src/{engine.rs,supervisor.rs,control.rs}`, `petribox-engine-qemu/src/vm.rs`.

- `pub struct Install { pub iso: PathBuf, pub disk: PathBuf, pub kind: SystemKind, pub firmware: String, pub vars: PathBuf }` in core; `Supervise.install: Option<Install>`.
- `Engine::launch_install(&self, spec, run, install) -> Result<Box<dyn Vm>>`: the disk written directly, the ISO as CD, boot order disk then CD, `-no-reboot` for kind `windows`, the given `vars` file kept (not a fresh copy).
- The supervisor skips the image check and overlay for an install, is ready without an agent, and starts QEMU again when it ended by a guest reset (kind `windows`). The final `Status` gets `powered_off: bool` (true only after a guest power-off).
- Tests: `an_install_runs_on_the_given_disk`, `an_install_restarts_after_a_guest_reset`, `closing_an_install_is_not_a_power_off`.

### Task 6: `petri image build custom`

**Files:** `petribox-cli/src/cmd/{image.rs,run.rs}`, `petribox-engine-qemu/src/image_custom.rs` (new: `prepare`, `seal_custom`).

- Flags: `--iso <file>` (required for custom, refused for others), `--kind windows|other`, `--firmware uefi|bios`, `--disk <size>` (default 64G), `--net`.
- Checks: file exists, is a file, ends in `.iso` (any case). SHA-256 with a progress line. Release text: file name through `for_terminal`, at most 64 characters.
- Runs the install attached with the window (same viewer path as `petri run`), then seals on `powered_off`: `qemu-img convert`, `vars.fd` read-only beside the disk, manifest with `kind`, `PartialImage::commit`. Anything else drops the partial image and says "The install was not saved."
- Tests: `custom_needs_an_iso`, `only_custom_takes_an_iso`, `a_file_that_is_not_an_iso_is_refused`, `the_release_is_a_clean_file_name`, `the_manifest_never_holds_the_iso_path`.

### Task 7: The default system

**Files:** `petribox-core/src/config.rs`, `petribox-cli/src/cmd/run.rs`.

- `config::default_system(paths) -> GuestOs` reads `default_system` from `settings.toml` (the app's file); missing or unknown gives `ubuntu`.
- `petri run` with no target uses it.
- Tests: `the_default_system_is_ubuntu_without_a_setting`, `the_default_system_comes_from_settings`, `an_unknown_default_falls_back_to_ubuntu`.

### Task 8: Docs and the real-host check

- `docs/own-iso.md`: how to install, kind and firmware, no agent, Windows 11 TPM/Secure Boot checks.
- Install a small Linux ISO by hand with BIOS and with UEFI, seal, start two sandboxes, check the overlay is gone after each.
- COLLAB.md: the app's part for Antigravity (card, reconnect, Installing line, default system).

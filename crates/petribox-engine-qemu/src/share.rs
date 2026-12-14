//! The qemu-img steps of sharing a sandbox (see `petribox_core::share`).

use crate::locate::QemuInstall;
use crate::vm::qemu_img;
use petribox_core::Result;
use std::ffi::OsStr;
use std::path::Path;

/// Writes `to`: the disk `from` with everything under it merged in, so it
/// has no backing file, compressed.
pub fn flatten_disk(q: &QemuInstall, from: &Path, to: &Path) -> Result<()> {
    let args = ["convert", "-q", "-c", "-f", "qcow2", "-O", "qcow2"].map(OsStr::new);
    let args = [&args[..], &[from.as_os_str(), to.as_os_str()]].concat();
    qemu_img(q, &args, "qemu-img could not pack the sandbox's disk")
}

/// qemu-img's own check of a qcow2 disk. Run only on a disk whose header
/// was checked to point at no other file.
pub fn check_disk(q: &QemuInstall, disk: &Path) -> Result<()> {
    let args = ["check", "-q", "-f", "qcow2"].map(OsStr::new);
    let args = [&args[..], &[disk.as_os_str()]].concat();
    qemu_img(
        q,
        &args,
        "The shared disk is damaged: qemu-img found errors in it",
    )
}

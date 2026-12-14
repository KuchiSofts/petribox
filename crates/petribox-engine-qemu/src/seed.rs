//! The small disk that carries first-boot settings into a cloud image.

use petribox_core::{Error, Result};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

/// The size of the seed disk: the settings are a few KiB and the guest
/// agent under 1 MiB.
const SEED_BYTES: u64 = 8 * 1024 * 1024;
/// cloud-init takes its settings from a volume with this label. A FAT label
/// is 11 bytes, padded with spaces.
const LABEL: [u8; 11] = *b"CIDATA     ";

/// The size of the USB stick Windows setup reads its answer file from. It
/// holds that file, the first-logon script, the guest agent and the
/// installer of VLC Redesign (about 71 MiB).
const SETUP_BYTES: u64 = 128 * 1024 * 1024;
const SETUP_LABEL: [u8; 11] = *b"PETRISETUP ";

fn write_volume(
    path: &Path,
    bytes: u64,
    label: [u8; 11],
    files: &[(&str, &[u8])],
) -> io::Result<()> {
    let file = blank_volume(path, bytes, label)?;
    let volume = fatfs::FileSystem::new(&file, fatfs::FsOptions::new())?;
    for (name, bytes) in files {
        let mut entry = volume.root_dir().create_file(name)?;
        entry.write_all(bytes)?;
        entry.flush()?;
    }
    volume.unmount()
}

/// The size of the disk the guest copies its kernel and ramdisk onto.
/// Together they are about 60 MB.
const EXPORT_BYTES: u64 = 128 * 1024 * 1024;
const EXPORT_LABEL: [u8; 11] = *b"PETRIEXPORT";

fn blank_volume(path: &Path, bytes: u64, label: [u8; 11]) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.set_len(bytes)?;
    fatfs::format_volume(&file, fatfs::FormatVolumeOptions::new().volume_label(label))?;
    Ok(file)
}

/// Writes an empty 128 MiB FAT volume labelled `PETRIEXPORT`, which a guest
/// that is being built copies files onto.
pub fn write_export_disk(path: &Path) -> Result<()> {
    let written = blank_volume(path, EXPORT_BYTES, EXPORT_LABEL);
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written
        .map(drop)
        .map_err(|e| Error::io("making the disk the new system copies its kernel onto", e))
}

fn copy_out(volume: &Path, name: &str, to: &Path) -> io::Result<()> {
    let image = File::options().read(true).write(true).open(volume)?;
    let volume = fatfs::FileSystem::new(image, fatfs::FsOptions::new())?;
    let mut file = volume.root_dir().open_file(name)?;
    let mut out = File::create(to)?;
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        out.write_all(&buffer[..read])?;
    }
    out.sync_all()
}

/// Copies the file `name` from the top folder of the FAT volume in
/// `volume` to `to`. On failure nothing is left at `to`.
pub fn copy_from_volume(volume: &Path, name: &str, to: &Path) -> Result<()> {
    let copied = copy_out(volume, name, to);
    if copied.is_err() {
        let _ = std::fs::remove_file(to);
    }
    copied.map_err(|e| Error::io(format!("copying {name} from the new system"), e))
}

/// Writes an 8 MiB FAT volume labelled `CIDATA` that holds the two files
/// cloud-init reads on a system's first boot, and any `files` the first
/// boot installs.
pub fn write_seed(
    path: &Path,
    user_data: &str,
    meta_data: &str,
    files: &[(&str, &[u8])],
) -> Result<()> {
    let settings = [
        ("user-data", user_data.as_bytes()),
        ("meta-data", meta_data.as_bytes()),
    ];
    let all = [&settings[..], files].concat();
    let written = write_volume(path, SEED_BYTES, LABEL, &all);
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written.map_err(|e| Error::io("writing the first-boot settings", e))
}

/// Writes the 32 MiB FAT volume labelled `PETRISETUP` that a Windows
/// install reads its answer file, scripts and agent from.
pub fn write_setup_stick(path: &Path, files: &[(&str, &[u8])]) -> Result<()> {
    let written = write_volume(path, SETUP_BYTES, SETUP_LABEL, files);
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written.map_err(|e| Error::io("writing the Windows setup files", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn open(path: &Path) -> fatfs::FileSystem<std::fs::File> {
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        fatfs::FileSystem::new(file, fatfs::FsOptions::new()).unwrap()
    }

    fn read(fs: &fatfs::FileSystem<std::fs::File>, name: &str) -> String {
        let mut text = String::new();
        fs.root_dir()
            .open_file(name)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        text
    }

    #[test]
    fn the_export_disk_is_an_empty_fat_volume_labelled_petriexport() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("export.img");
        write_export_disk(&p).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 128 * 1024 * 1024);
        let fs = open(&p);
        assert_eq!(fs.volume_label().trim(), "PETRIEXPORT");
        assert_eq!(fs.root_dir().iter().count(), 0);
    }

    #[test]
    fn a_file_is_copied_off_a_volume_whole() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("export.img");
        write_export_disk(&p).unwrap();
        let body: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        {
            let fs = open(&p);
            let mut file = fs.root_dir().create_file("vmlinuz").unwrap();
            file.write_all(&body).unwrap();
        }
        let out = d.path().join("vmlinuz");
        copy_from_volume(&p, "vmlinuz", &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), body);
    }

    #[test]
    fn a_file_missing_from_the_volume_is_an_error_and_leaves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("export.img");
        write_export_disk(&p).unwrap();
        let out = d.path().join("initrd.img");
        let error = copy_from_volume(&p, "initrd.img", &out).unwrap_err();
        assert!(error.to_string().contains("initrd.img"), "{error}");
        assert!(!out.exists());
    }

    #[test]
    fn seed_is_a_cidata_fat_volume() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("seed.img");
        write_seed(&p, "#cloud-config\n", "instance-id: x\n", &[]).unwrap();
        let fs = open(&p);
        assert_eq!(fs.volume_label().trim(), "CIDATA");
        assert_eq!(read(&fs, "user-data"), "#cloud-config\n");
        assert_eq!(read(&fs, "meta-data"), "instance-id: x\n");
    }

    #[test]
    fn the_seed_has_a_fixed_size_and_replaces_an_older_one() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("seed.img");
        std::fs::write(&p, vec![7u8; 3 * SEED_BYTES as usize]).unwrap();
        write_seed(&p, "second", "m", &[]).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), SEED_BYTES);
        assert_eq!(read(&open(&p), "user-data"), "second");
    }

    #[test]
    fn the_real_user_data_fits() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("seed.img");
        let user_data = include_str!("../assets/ubuntu-user-data.yaml");
        write_seed(&p, user_data, "instance-id: x\n", &[]).unwrap();
        assert_eq!(read(&open(&p), "user-data"), user_data);
        // The udev rule names group `tester`, so cloud-init must defer it until
        // after user creation, and the desktop dismisses GNOME's startup overview.
        assert!(user_data.contains("99-petribox.rules\n    defer: true"));
        assert!(user_data.contains("org.gnome.Shell OverviewActive '<false>'"));
    }

    #[test]
    fn the_seed_carries_the_agent() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("seed.img");
        let agent: Vec<u8> = (0..3_000_000u32).map(|n| (n % 253) as u8).collect();
        write_seed(&p, "u", "m", &[("petribox-agent", &agent)]).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 8 * 1024 * 1024);
        let fs = open(&p);
        let mut back = Vec::new();
        fs.root_dir()
            .open_file("petribox-agent")
            .unwrap()
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, agent);
        assert_eq!(read(&fs, "user-data"), "u");
    }

    #[test]
    fn the_setup_stick_is_a_petrisetup_fat_volume_with_its_files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("setup.img");
        let agent: Vec<u8> = (0..5_000_000u32).map(|n| (n % 241) as u8).collect();
        let files: [(&str, &[u8]); 2] = [
            ("Autounattend.xml", b"<unattend/>"),
            ("petribox-agent.exe", &agent),
        ];
        write_setup_stick(&p, &files).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), SETUP_BYTES);
        let fs = open(&p);
        assert_eq!(fs.volume_label().trim(), "PETRISETUP");
        assert_eq!(read(&fs, "Autounattend.xml"), "<unattend/>");
        let mut back = Vec::new();
        fs.root_dir()
            .open_file("petribox-agent.exe")
            .unwrap()
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, agent);
    }

    #[test]
    fn a_setup_stick_that_fails_leaves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("setup.img");
        let huge = vec![1u8; SETUP_BYTES as usize + 1024 * 1024];
        assert!(write_setup_stick(&p, &[("big", &huge)]).is_err());
        assert!(!p.exists());
    }

    #[test]
    fn settings_that_do_not_fit_are_an_error() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("seed.img");
        let huge = "x".repeat(2 * SEED_BYTES as usize);
        assert!(write_seed(&p, &huge, "m", &[]).is_err());
    }

    #[test]
    fn the_setup_stick_holds_the_media_player_installer() {
        // The answer file, the scripts and the agent take a few MiB.
        let room = crate::apps::vlc::WINDOWS_BYTES + 16 * 1024 * 1024;
        assert!(SETUP_BYTES >= room, "{SETUP_BYTES} < {room}");
    }
}

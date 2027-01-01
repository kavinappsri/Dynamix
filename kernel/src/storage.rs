use alloc::sync::Arc;

use dx_kcore::runtime::clock;
use dx_kcore::runtime::klog::Level;
use dx_platform::device::class::block;
use filesystem::fat32::Fat32;
use filesystem::probe::Format;
use filesystem::ramfs::RamFs;
use filesystem::vfs::{FileSystem, FsError, NodeKind, Vfs};
use filesystem::volume::Volumes;

use crate::output::status;

pub static VOLUMES: Volumes = Volumes::new();
pub static VFS: Vfs = Vfs::new();

pub fn mount_root() {
    let result = VFS.mount("/", "ramfs", Arc::new(RamFs::new()));
    if let Err(error) = result.and_then(|()| VFS.create("/mnt", NodeKind::Directory).map(drop)) {
        status(Level::Warn, format_args!("No root filesystem: {error}"));
    }
}

/// Mounts the volume called `wanted` at `path`.
pub fn mount(wanted: &str, path: &str, writable: bool) -> Result<(), &'static str> {
    let volume = VOLUMES.find(wanted).ok_or("no such volume; see lsblk")?;
    if volume.is_partitioned {
        return Err("the disk is partitioned; mount a partition");
    }
    if VFS.mounts().iter().any(|mount| mount.source == volume.name) {
        return Err("already mounted");
    }
    let message = |error: FsError| match error {
        FsError::NotFound => "no such directory",
        FsError::NotADirectory => "not a directory",
        FsError::Busy => "something is mounted there",
        FsError::Corrupt => "filesystem is damaged",
        FsError::Device(_) => "device error",
        FsError::ReadOnly => "the device is read-only",
        FsError::Dirty => "not cleanly unmounted; check it, or mount without -w",
        _ => "mount failed",
    };
    match volume.format {
        Some(Format::Fat32 { .. }) => {
            let filesystem = Arc::new(Fat32::mount(volume.device, writable.then_some(clock::now)).map_err(message)?);
            if filesystem.was_dirty() {
                status(Level::Warn, format_args!("{}: not cleanly unmounted; check it", volume.name));
            }
            VFS.mount(path, &volume.name, filesystem.clone()).map_err(|error| {
                // Take back the in-use marking.
                if let Err(error) = filesystem.unmount() {
                    status(Level::Warn, format_args!("{}: {error}", volume.name));
                }
                message(error)
            })
        }
        _ => Err("only FAT32 can be mounted"),
    }
}

/// Looks for partitions and filesystems on every disk. Call once, after the
/// drivers have bound.
pub fn scan() {
    for (number, entry) in block::iter().enumerate() {
        if let Err(error) = VOLUMES.add_disk(number, entry.handle) {
            status(Level::Warn, format_args!("disk{number}: {error}"));
        }
    }
}

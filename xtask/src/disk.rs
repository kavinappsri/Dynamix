//! Unpartitioned FAT32 test images.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Subcommand;
use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions, StdIoWrapper};
use fscommon::BufStream;

use crate::util::{self, Result};

const SIZE: u64 = 64 * 1024 * 1024;
/// Offset of the "in use" mark in a FAT32 boot sector.
const IN_USE_MARK: u64 = 65;

#[derive(Subcommand)]
pub enum DiskCommand {
    /// Make a FAT32 image
    Make {
        #[arg(default_value = "fat32.img")]
        image: PathBuf,
        /// Folder whose contents go onto the image [default: a few sample files]
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Check and repair an image, so that Dynamix mounts it writable again
    Check {
        #[arg(default_value = "fat32.img")]
        image: PathBuf,
    },
}

type Storage = StdIoWrapper<BufStream<File>>;
type Volume = FileSystem<Storage>;
type Folder<'a> = fatfs::Dir<'a, Storage, fatfs::DefaultTimeProvider, fatfs::LossyOemCpConverter>;

/// Relative paths are taken from where the command was typed, except the
/// default image, which lives where `run` looks for it.
fn image_path(path: &Path) -> PathBuf {
    if path == Path::new("fat32.img") {
        util::root().join(path)
    } else {
        util::absolute(path)
    }
}

pub fn disk(command: &DiskCommand) -> Result {
    match command {
        DiskCommand::Make { image, from } => make(&image_path(image), from.as_deref()),
        DiskCommand::Check { image } => check(&image_path(image)),
    }
}

fn make(image: &Path, from: Option<&Path>) -> Result {
    if let Some(folder) = from
        && !folder.is_dir()
    {
        return Err(format!("{} is not a folder", folder.display()));
    }
    // `create_new` so that an existing image is never overwritten.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(image)
        .map_err(|error| format!("cannot create {}: {error}", image.display()))?;

    let result = fill(file, from);
    if result.is_err() {
        let _ = fs::remove_file(image);
    }
    result.map_err(|error| format!("cannot make {}: {error}", image.display()))?;
    println!("made {}", image.display());
    Ok(())
}

fn fill(mut file: File, from: Option<&Path>) -> io::Result<()> {
    file.set_len(SIZE)?;
    let format = FormatVolumeOptions::new()
        .fat_type(FatType::Fat32)
        .bytes_per_cluster(512)
        .volume_label(*b"DYNAMIX    ");
    fatfs::format_volume(&mut StdIoWrapper::from(&mut file), format)?;
    file.seek(SeekFrom::Start(0))?;

    let volume: Volume = FileSystem::new(BufStream::new(file), FsOptions::new())?;
    {
        let root = volume.root_dir();
        match from {
            Some(folder) => copy_folder(folder, &root)?,
            None => samples(&root)?,
        }
    }
    Ok(volume.unmount()?)
}

fn samples(root: &Folder) -> io::Result<()> {
    root.create_file("hello.txt")?.write_all(b"Hello from FAT32\n")?;
    let folder = root.create_dir("A Folder")?;
    folder
        .create_file("a longer file name.txt")?
        .write_all(b"Long names work\n")?;
    Ok(())
}

fn copy_folder(from: &Path, to: &Folder) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(io::Error::other(format!("{} is not a UTF-8 name", path.display())));
        };
        if name == ".DS_Store" {
            continue;
        }
        if path.is_dir() {
            copy_folder(&path, &to.create_dir(name)?)?;
        } else {
            copy_file(&path, &mut to.create_file(name)?)?;
        }
    }
    Ok(())
}

fn copy_file(from: &Path, to: &mut impl fatfs::Write<Error: Into<io::Error>>) -> io::Result<()> {
    let mut source = File::open(from)?;
    let mut buffer = [0; 64 * 1024];
    loop {
        match source.read(&mut buffer)? {
            0 => return to.flush().map_err(Into::into),
            read => to.write_all(&buffer[..read]).map_err(Into::into)?,
        }
    }
}

/// Checking is left to a real `fsck`: it is independent of both Dynamix's
/// FAT32 code and the library that made the image.
fn check(image: &Path) -> Result {
    if !image.is_file() {
        return Err(format!("no disk image at {}", image.display()));
    }
    if let Some(fsck) = find_fsck_fat() {
        // Exit code 1 means something was found and fixed, so look again.
        let status = Command::new(&fsck)
            .arg("-a")
            .arg(image)
            .status()
            .map_err(|error| format!("cannot start {}: {error}", fsck.display()))?;
        if !matches!(status.code(), Some(0 | 1)) {
            return Err(format!("fsck.fat failed ({status})"));
        }
        clear_mark(image)?;
        util::run(Command::new(&fsck).arg("-n").arg(image))?;
    } else if cfg!(target_os = "macos") {
        fsck_msdos(image)?;
        clear_mark(image)?;
    } else {
        return Err("fsck.fat not found; install dosfstools".into());
    }
    println!("{} checked", image.display());
    Ok(())
}

fn find_fsck_fat() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    // Homebrew's folders too: an IDE may not have them on its PATH.
    let extra = ["/opt/homebrew/sbin", "/usr/local/sbin", "/usr/sbin", "/sbin"];
    std::env::split_paths(&path)
        .chain(extra.map(PathBuf::from))
        .map(|folder| folder.join("fsck.fat"))
        .find(|file| file.is_file())
}

/// macOS's checker wants a device, so the image is attached as one.
fn fsck_msdos(image: &Path) -> Result {
    let attached = util::output(
        Command::new("hdiutil")
            .args(["attach", "-imagekey", "diskimage-class=CRawDiskImage", "-nomount"])
            .arg(image),
    )?;
    let device = attached
        .split_whitespace()
        .next()
        .ok_or("hdiutil did not name a device")?;
    let checked = util::run(Command::new("fsck_msdos").args(["-y", device]));
    let detached = util::output(Command::new("hdiutil").args(["detach", device]));
    checked.and(detached.map(drop))
}

/// The checkers may leave the mark in the boot sector.
fn clear_mark(image: &Path) -> Result {
    OpenOptions::new()
        .write(true)
        .open(image)
        .and_then(|mut file| {
            file.seek(SeekFrom::Start(IN_USE_MARK))?;
            file.write_all(&[0])
        })
        .map_err(|error| format!("cannot update {}: {error}", image.display()))
}

//! Tells which filesystem a volume holds by its contents, since partition types
//! are often wrong and an unpartitioned disk has none.

use alloc::vec;
use core::fmt;

use crate::block::{BlockDevice, BlockError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Fat32 { serial: u32 },
    /// FAT12 or FAT16.
    Fat16 { serial: u32 },
    ExFat,
    Ntfs,
    /// ext2, ext3 or ext4.
    Ext,
    Apfs,
    LinuxSwap,
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Format::Fat32 { .. } => "fat32",
            Format::Fat16 { .. } => "fat12/16",
            Format::ExFat => "exfat",
            Format::Ntfs => "ntfs",
            Format::Ext => "ext",
            Format::Apfs => "apfs",
            Format::LinuxSwap => "swap",
        })
    }
}

/// Returns `None` for anything not recognised.
pub fn probe(volume: &dyn BlockDevice) -> Result<Option<Format>, BlockError> {
    let size = volume.block_size();
    let blocks = (4096usize.div_ceil(size) as u64).min(volume.block_count());
    let mut start = vec![0; blocks as usize * size];
    volume.read_blocks(0, &mut start)?;
    // Short volumes are padded, so the offsets below are always present.
    start.resize(start.len().max(4096), 0);
    Ok(identify(&start))
}

/// Whether `sector` begins a FAT, exFAT or NTFS volume rather than a partition
/// table. All of these end in the same signature.
pub(crate) fn is_boot_sector(sector: &[u8]) -> bool {
    boot_sector(sector).is_some()
}

fn identify(start: &[u8]) -> Option<Format> {
    if let Some(format) = boot_sector(start) {
        Some(format)
    } else if start[1080..1082] == [0x53, 0xef] {
        Some(Format::Ext)
    } else if start[32..36] == *b"NXSB" {
        Some(Format::Apfs)
    } else if start[4086..4096] == *b"SWAPSPACE2" {
        Some(Format::LinuxSwap)
    } else {
        None
    }
}

fn boot_sector(sector: &[u8]) -> Option<Format> {
    let le16 = |at: usize| u16::from_le_bytes([sector[at], sector[at + 1]]);
    let le32 = |at: usize| u32::from(le16(at)) | u32::from(le16(at + 2)) << 16;

    if sector[510..512] != [0x55, 0xaa] || !matches!(sector[0], 0xeb | 0xe9) {
        return None;
    }
    match &sector[3..11] {
        b"EXFAT   " => return Some(Format::ExFat),
        b"NTFS    " => return Some(Format::Ntfs),
        _ => {}
    }
    // The FAT parameter block.
    let sector_size = le16(11);
    let sane = matches!(sector_size, 512 | 1024 | 2048 | 4096)
        && sector[13].is_power_of_two()
        && le16(14) != 0
        && matches!(sector[16], 1 | 2);
    if !sane {
        return None;
    }
    let (root_entries, table_size) = (le16(17), le16(22));
    if table_size == 0 && root_entries == 0 && le32(36) != 0 {
        Some(Format::Fat32 { serial: le32(67) })
    } else if table_size != 0 && root_entries != 0 {
        Some(Format::Fat16 { serial: le32(39) })
    } else {
        None
    }
}

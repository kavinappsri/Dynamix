//! MBR and GPT partition tables.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use dx_base::util::error::impl_error;

use crate::block::{BlockDevice, BlockError};
use crate::probe;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    pub const fn new(a: u32, b: u16, c: u16, rest: [u8; 8]) -> Guid {
        let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
        let [d, e, f, g, h, i, j, k] = rest;
        Guid([a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d, e, f, g, h, i, j, k])
    }

    pub const EFI_SYSTEM: Guid = Guid::new(0xc12a7328, 0xf81f, 0x11d2, [0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b]);
    pub const BASIC_DATA: Guid = Guid::new(0xebd0a0a2, 0xb9e5, 0x4433, [0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99, 0xc7]);
    pub const LINUX_DATA: Guid = Guid::new(0x0fc63daf, 0x8483, 0x4772, [0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4]);
    pub const LINUX_SWAP: Guid = Guid::new(0x0657fd6d, 0xa4ab, 0x43c4, [0x84, 0xe5, 0x09, 0x33, 0xc8, 0x4b, 0x4f, 0x4f]);
    pub const APPLE_APFS: Guid = Guid::new(0x7c3457ef, 0x0000, 0x11aa, [0xaa, 0x11, 0x00, 0x30, 0x65, 0x43, 0xec, 0xac]);
    /// A partition belonging to Dynamix.
    pub const DYNAMIX: Guid = Guid::new(0x49ba9f73, 0xec90, 0x4f73, [0x9c, 0x00, 0xf2, 0xce, 0x36, 0x34, 0x66, 0xd9]);
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        write!(f, "{:08x}-{:04x}-{:04x}-", le32(b, 0), le16(b, 4), le16(b, 6))?;
        write!(f, "{:02x}{:02x}-", b[8], b[9])?;
        b[10..].iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// What the table says a partition is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Gpt { type_guid: Guid, id: Guid, name: String },
    Mbr { code: u8, disk_signature: u32 },
}

impl Kind {
    pub fn describe(&self) -> &'static str {
        match self {
            Kind::Gpt { type_guid, .. } => match *type_guid {
                Guid::EFI_SYSTEM => "EFI system",
                Guid::BASIC_DATA => "Microsoft basic data",
                Guid::LINUX_DATA => "Linux",
                Guid::LINUX_SWAP => "Linux swap",
                Guid::APPLE_APFS => "Apple APFS",
                Guid::DYNAMIX => "Dynamix",
                _ => "unknown",
            },
            Kind::Mbr { code, .. } => match code {
                0x01 | 0x04 | 0x06 | 0x0b | 0x0c | 0x0e => "FAT",
                0x07 => "NTFS/exFAT",
                0x82 => "Linux swap",
                0x83 => "Linux",
                0xef => "EFI system",
                _ => "unknown",
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The slot in the table, from 1, as other systems number it.
    pub number: u32,
    pub first: u64,
    pub blocks: u64,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableError {
    Corrupt,
    Device(BlockError),
}

impl_error!(TableError {
    Self::Corrupt => "partition table is damaged",
    Self::Device(_) => "device error while reading the partition table",
});

impl From<BlockError> for TableError {
    fn from(error: BlockError) -> Self {
        TableError::Device(error)
    }
}

/// Reads the partition table of `disk`. A disk with none, including one that is
/// a single filesystem, gives an empty list.
pub fn scan(disk: &dyn BlockDevice) -> Result<Vec<Entry>, TableError> {
    if disk.block_count() == 0 {
        return Ok(Vec::new());
    }
    let sector = read(disk, 0)?;
    if sector[510..512] != [0x55, 0xaa] {
        return Ok(Vec::new());
    }
    if probe::is_boot_sector(&sector) {
        return Ok(Vec::new());
    }
    let records = records(&sector);
    if records.iter().any(|record| record.code == 0xee) {
        // The primary header is in block 1; a backup is in the last block.
        let entries = gpt(disk, 1).or_else(|_| gpt(disk, disk.block_count() - 1))?;
        return separate(entries);
    }
    separate(mbr(disk, &sector)?)
}

/// Refuses a table whose partitions overlap
fn separate(entries: Vec<Entry>) -> Result<Vec<Entry>, TableError> {
    let mut ranges: Vec<_> = entries.iter().map(|entry| (entry.first, entry.first + entry.blocks)).collect();
    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[1].0 < pair[0].1) {
        return Err(TableError::Corrupt);
    }
    Ok(entries)
}

fn read(disk: &dyn BlockDevice, block: u64) -> Result<Vec<u8>, BlockError> {
    let mut data = vec![0; disk.block_size()];
    disk.read_blocks(block, &mut data)?;
    Ok(data)
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from(le32(bytes, at)) | u64::from(le32(bytes, at + 4)) << 32
}

/// CRC-32 as GPT uses it.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[derive(Clone, Copy)]
struct Record {
    status: u8,
    code: u8,
    first: u32,
    blocks: u32,
}

impl Record {
    fn is_used(&self) -> bool {
        self.code != 0 && self.blocks != 0
    }

    fn is_extended(&self) -> bool {
        matches!(self.code, 0x05 | 0x0f | 0x85)
    }
}

fn records(sector: &[u8]) -> [Record; 4] {
    core::array::from_fn(|index| {
        let at = 446 + index * 16;
        Record { status: sector[at], code: sector[at + 4], first: le32(sector, at + 8), blocks: le32(sector, at + 12) }
    })
}

/// Whether `blocks` blocks at `first` are a partition that fits the disk.
fn fits(disk: &dyn BlockDevice, first: u64, blocks: u64) -> bool {
    first > 0 && blocks > 0 && first.checked_add(blocks).is_some_and(|end| end <= disk.block_count())
}

fn mbr(disk: &dyn BlockDevice, sector: &[u8]) -> Result<Vec<Entry>, TableError> {
    let disk_signature = le32(sector, 440);
    let primary = records(sector);
    // Boot code that ends in the signature is not a partition table.
    if primary.iter().any(|record| record.status & 0x7f != 0) {
        return Ok(Vec::new());
    }

    let mut entries = Vec::new();
    let mut add = |number, first, blocks, code| {
        if fits(disk, first, blocks) {
            entries.push(Entry { number, first, blocks, kind: Kind::Mbr { code, disk_signature } });
        }
    };
    let mut extended = None;
    for (number, record) in (1..).zip(primary) {
        if !record.is_used() {
            continue;
        }
        if record.is_extended() {
            extended = Some(u64::from(record.first));
        } else {
            add(number, u64::from(record.first), u64::from(record.blocks), record.code);
        }
    }

    // Logical partitions form a chain of records inside the extended one.
    let Some(start) = extended else { return Ok(entries) };
    let mut at = start;
    for number in 5..5 + 128 {
        if at == 0 || at >= disk.block_count() {
            break;
        }
        let link = read(disk, at)?;
        if link[510..512] != [0x55, 0xaa] {
            break;
        }
        let [logical, next, ..] = records(&link);
        if logical.is_used() {
            add(number, at + u64::from(logical.first), u64::from(logical.blocks), logical.code);
        }
        let following = start + u64::from(next.first);
        // Only forwards, so that a looping chain ends.
        if !next.is_used() || following <= at {
            break;
        }
        at = following;
    }
    Ok(entries)
}

/// Reads the table described by the GPT header in block `at`.
fn gpt(disk: &dyn BlockDevice, at: u64) -> Result<Vec<Entry>, TableError> {
    let mut header = read(disk, at)?;
    let size = le32(&header, 12) as usize;
    if header[..8] != *b"EFI PART" || !(92..=header.len()).contains(&size) || le64(&header, 24) != at {
        return Err(TableError::Corrupt);
    }
    let checksum = le32(&header, 16);
    header[16..20].fill(0);
    if crc32(&header[..size]) != checksum {
        return Err(TableError::Corrupt);
    }

    let table = le64(&header, 72);
    let count = le32(&header, 80) as usize;
    let stride = le32(&header, 84) as usize;
    if count > 1024 || !(128..=4096).contains(&stride) || !stride.is_multiple_of(8) {
        return Err(TableError::Corrupt);
    }
    let length = count * stride;
    let mut data = Vec::new();
    let rounded = length.next_multiple_of(disk.block_size());
    data.try_reserve_exact(rounded).map_err(|_| TableError::Corrupt)?;
    data.resize(rounded, 0);
    disk.read_blocks(table, &mut data)?;
    if crc32(&data[..length]) != le32(&header, 88) {
        return Err(TableError::Corrupt);
    }

    let mut entries = Vec::new();
    for (number, record) in (1..).zip(data[..length].chunks_exact(stride)) {
        let guid = |at: usize| Guid(core::array::from_fn(|index| record[at + index]));
        let type_guid = guid(0);
        let (first, last) = (le64(record, 32), le64(record, 40));
        if type_guid == Guid([0; 16]) || last < first {
            continue;
        }
        let Some(blocks) = (last - first).checked_add(1) else { continue };
        if !fits(disk, first, blocks) {
            continue;
        }
        let units = record[56..128].chunks_exact(2).map(|unit| le16(unit, 0)).take_while(|&unit| unit != 0);
        let name = char::decode_utf16(units).map(|c| c.unwrap_or('?')).filter(|c| !c.is_control()).collect();
        entries.push(Entry { number, first, blocks, kind: Kind::Gpt { type_guid, id: guid(16), name } });
    }
    Ok(entries)
}

/// One partition of a disk, as a block device of its own. It cannot reach
/// outside its range.
pub struct Partition {
    disk: &'static dyn BlockDevice,
    first: u64,
    blocks: u64,
}

impl Partition {
    pub fn new(disk: &'static dyn BlockDevice, entry: &Entry) -> Option<Partition> {
        fits(disk, entry.first, entry.blocks).then_some(Partition { disk, first: entry.first, blocks: entry.blocks })
    }
}

impl BlockDevice for Partition {
    fn block_size(&self) -> usize {
        self.disk.block_size()
    }

    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn is_read_only(&self) -> bool {
        self.disk.is_read_only()
    }

    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(first, buffer.len())?;
        self.disk.read_blocks(self.first + first, buffer)
    }

    fn write_blocks(&self, first: u64, data: &[u8]) -> Result<(), BlockError> {
        self.check_range(first, data.len())?;
        self.disk.write_blocks(self.first + first, data)
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.disk.flush()
    }
}

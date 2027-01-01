//! Creating, renaming and removing files and directories.

use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use super::write::{ATTRIBUTE_ARCHIVE, ATTRIBUTE_READ_ONLY, END_OF_CHAIN, timestamp};
use super::{ATTRIBUTE_DIRECTORY, ATTRIBUTE_LONG_NAME, ENTRY, FatNode, Item, MAX_DIRECTORY, Volume, checksum};
use crate::vfs::{FsError, NodeKind};

/// The most UTF-16 units a name may have.
const MAX_NAME: usize = 255;
/// Name units in one long name entry, and where they go.
const UNITS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
const DELETED: u8 = 0xe5;
/// The first of January 1980, for a clock that has no usable date.
const EPOCH: (u16, u16) = (1 << 5 | 1, 0);

impl FatNode {
    /// Refuses anything but a directory that may be changed.
    pub(super) fn writable_directory(&self) -> Result<(), FsError> {
        self.present()?;
        if self.kind != NodeKind::Directory {
            return Err(FsError::NotADirectory);
        }
        if !self.volume.writable.load(Ordering::Acquire) {
            return Err(FsError::ReadOnly);
        }
        Ok(())
    }

    pub(super) fn add(&self, name: &str, kind: NodeKind, next_free: &mut u32) -> Result<Arc<FatNode>, FsError> {
        let units = valid_name(name)?;
        if self.find(name)?.is_some() {
            return Err(FsError::AlreadyExists);
        }
        let (short, long) = self.name_entries(name, &units)?;

        // Room for the name first, so that a full volume is left unchanged.
        let slots = self.free_slots(long.len() + 1, next_free)?;
        let first = match kind {
            NodeKind::File => 0,
            NodeKind::Directory => self.new_directory(next_free)?,
        };

        let attributes = if kind == NodeKind::Directory { ATTRIBUTE_DIRECTORY } else { ATTRIBUTE_ARCHIVE };
        let position = self.write_name(&slots, &long, &self.volume.new_entry(&short, attributes, first))?;
        Ok(Volume::node(&self.volume, position, kind, first, 0))
    }

    /// The short name for `name` in this directory, and the long name entries
    /// it needs.
    fn name_entries(&self, name: &str, units: &[u16]) -> Result<([u8; 11], Vec<[u8; ENTRY]>), FsError> {
        // A name that is already a short one needs no long entries.
        if let Some(short) = exact_short_name(name) {
            return Ok((short, Vec::new()));
        }
        let mut taken = BTreeSet::new();
        self.scan(|item| {
            taken.insert(item.raw);
            None::<()>
        })?;
        let short = alias(name, &taken)?;
        Ok((short, long_entries(units, checksum(&short))))
    }

    /// Writes a name into `slots`, returning where its short entry went.
    fn write_name(&self, slots: &[u64], long: &[[u8; ENTRY]], short: &[u8; ENTRY]) -> Result<u64, FsError> {
        let (&position, long_slots) = slots.split_last().ok_or(FsError::Corrupt)?;
        for (entry, &slot) in long.iter().zip(long_slots) {
            self.volume.cache.write(slot, entry)?;
        }
        if !long.is_empty() {
            self.volume.cache.flush()?;
        }
        self.volume.cache.write(position, short)?;
        self.volume.cache.flush()?;
        Ok(position)
    }

    /// Renames by writing the new name before removing the old. Both at once share
    /// clusters, which is damage; the volume is still marked in use then, so it
    /// is not written again before being checked.
    pub(super) fn move_entry(&self, name: &str, target: &FatNode, new_name: &str, next_free: &mut u32) -> Result<(), FsError> {
        let item = self.find(name)?.ok_or(FsError::NotFound)?;
        if item.attributes & ATTRIBUTE_READ_ONLY != 0 {
            return Err(FsError::ReadOnly);
        }
        let units = valid_name(new_name)?;
        // The name may find the file itself, as when only the case changes.
        if let Some(existing) = target.find(new_name)? {
            if existing.position != item.position {
                return Err(FsError::AlreadyExists);
            }
            if existing.name == new_name {
                return Ok(());
            }
        }
        // Checked before anything is written: a directory that changes parent
        // needs its `..` entry rewritten.
        let old_parent = self.state.lock().first;
        // Separate statements, since both may be the same lock.
        let new_parent = target.state.lock().first;
        let dots = if item.kind == NodeKind::Directory && old_parent != new_parent {
            Some(self.volume.dot_dot(item.cluster)?)
        } else {
            None
        };
        let (short, long) = target.name_entries(new_name, &units)?;
        let slots = target.free_slots(long.len() + 1, next_free)?;

        let mut entry = [0; ENTRY];
        self.volume.cache.read(item.position, &mut entry)?;
        entry[..11].copy_from_slice(&short);
        // The case flags described the old short name.
        entry[12] = 0;

        let moved = target.write_name(&slots, &long, &entry).and_then(|position| {
            self.finish_move(&item, position, dots.map(|at| (at, new_parent)))
        });
        if moved.is_err() {
            // Both names may be on the disk, where changing either would harm
            // the other. Stop writing, and leave the volume marked for a check.
            self.volume.writable.store(false, Ordering::Release);
        }
        moved
    }

    fn finish_move(&self, item: &Item, position: u64, dots: Option<(u64, u32)>) -> Result<(), FsError> {
        // An open node follows its file.
        let mut nodes = self.volume.nodes.lock();
        if let Some(node) = nodes.remove(&item.position) {
            if let Some(live) = node.upgrade() {
                live.state.lock().position = position;
            }
            nodes.insert(position, node);
        }
        drop(nodes);

        if let Some((at, parent)) = dots {
            // The root is recorded as cluster zero.
            let parent = if parent == self.volume.root { 0 } else { parent };
            let mut entry = [0; ENTRY];
            self.volume.cache.read(at, &mut entry)?;
            entry[20..22].copy_from_slice(&((parent >> 16) as u16).to_le_bytes());
            entry[26..28].copy_from_slice(&(parent as u16).to_le_bytes());
            self.volume.cache.write(at, &entry)?;
            self.volume.cache.flush()?;
        }
        self.remove_name(item)
    }

    /// Marks the entries of a name deleted, the short one first.
    fn remove_name(&self, item: &Item) -> Result<(), FsError> {
        self.volume.cache.write(item.position, &[DELETED])?;
        self.volume.cache.flush()?;
        for &slot in &item.long {
            self.volume.cache.write(slot, &[DELETED])?;
        }
        Ok(self.volume.cache.flush()?)
    }

    /// Finds `count` neighboring unused entries, growing the directory if it
    /// has none, and returns where they are.
    fn free_slots(&self, count: usize, next_free: &mut u32) -> Result<Vec<u64>, FsError> {
        let size = self.volume.cluster_size;
        let mut run = Vec::new();
        let mut offset = 0;
        let mut length = 0;
        while offset < MAX_DIRECTORY {
            let Some(cluster) = self.cluster(offset / size)? else { break };
            length = offset + size;
            let position = self.volume.position(cluster) + offset % size;
            let mut sector = [0; 512];
            self.volume.cache.read(position, &mut sector)?;
            for (index, entry) in sector.chunks_exact(ENTRY).enumerate() {
                if matches!(entry[0], 0 | DELETED) {
                    run.push(position + (index * ENTRY) as u64);
                    if run.len() == count {
                        return Ok(run);
                    }
                } else {
                    run.clear();
                }
            }
            offset += sector.len() as u64;
        }

        // Add clusters, carrying on any run that reaches the end.
        let needed = ((count - run.len()) * ENTRY).div_ceil(size as usize);
        if length + needed as u64 * size > MAX_DIRECTORY {
            return Err(FsError::NoSpace);
        }
        let added = self.volume.find_free(needed, next_free)?;
        self.volume.link(&added)?;
        for &cluster in &added {
            self.volume.cache.write(self.volume.position(cluster), &vec![0; size as usize])?;
        }
        // Empty before the directory includes them.
        self.volume.cache.flush()?;
        let tail = self.state.lock().chain.last().copied().ok_or(FsError::Corrupt)?;
        // Needs no flush of its own: until this lands, names written to the new
        // clusters are merely invisible.
        self.volume.set_entries(&[(tail, added[0])])?;
        self.state.lock().chain.extend(&added);

        for &cluster in &added {
            let start = self.volume.position(cluster);
            let slots = (0..size / ENTRY as u64).map(|slot| start + slot * ENTRY as u64);
            run.extend(slots.take(count - run.len()));
        }
        Ok(run)
    }
    
    fn new_directory(&self, next_free: &mut u32) -> Result<u32, FsError> {
        let cluster = self.volume.find_free(1, next_free)?[0];
        let first = self.state.lock().first;
        // The root is recorded as cluster zero.
        let parent = if first == self.volume.root { 0 } else { first };

        let mut data = vec![0; self.volume.cluster_size as usize];
        data[..ENTRY].copy_from_slice(&self.volume.new_entry(b".          ", ATTRIBUTE_DIRECTORY, cluster));
        data[ENTRY..2 * ENTRY].copy_from_slice(&self.volume.new_entry(b"..         ", ATTRIBUTE_DIRECTORY, parent));
        self.volume.cache.write(self.volume.position(cluster), &data)?;
        self.volume.set_entries(&[(cluster, END_OF_CHAIN)])?;
        self.volume.cache.flush()?;
        Ok(cluster)
    }

    pub(super) fn delete(&self, name: &str, next_free: &mut u32) -> Result<(), FsError> {
        let item = self.find(name)?.ok_or(FsError::NotFound)?;
        if item.attributes & ATTRIBUTE_READ_ONLY != 0 {
            return Err(FsError::ReadOnly);
        }
        let node = Volume::node(&self.volume, item.position, item.kind, item.cluster, item.size);
        if item.kind == NodeKind::Directory && node.scan(Some)?.is_some() {
            return Err(FsError::NotEmpty);
        }
        // Followed to its end before anything changes, so that damage is found.
        let chain = node.whole_chain()?;

        self.remove_name(&item)?;
        self.volume.nodes.lock().remove(&item.position);
        node.state.lock().removed = true;
        self.volume.free(&chain)?;
        self.volume.cache.flush()?;
        if let Some(&lowest) = chain.iter().min() {
            *next_free = (*next_free).min(lowest);
        }
        Ok(())
    }
}

impl Volume {
    /// Where the `..` entry of the directory starting at `cluster` is.
    fn dot_dot(&self, cluster: u32) -> Result<u64, FsError> {
        let at = self.position(self.check(cluster)?) + ENTRY as u64;
        let mut name = [0; 11];
        self.cache.read(at, &mut name)?;
        if name == *b"..         " { Ok(at) } else { Err(FsError::Corrupt) }
    }

    /// A short entry for an empty file or a new directory, stamped now.
    fn new_entry(&self, short: &[u8; 11], attributes: u8, first: u32) -> [u8; ENTRY] {
        let (date, time) = self.clock.and_then(|clock| clock()).and_then(timestamp).unwrap_or(EPOCH);
        let mut entry = [0; ENTRY];
        entry[..11].copy_from_slice(short);
        entry[11] = attributes;
        // Created, accessed and modified.
        for (at, value) in [(14, time), (16, date), (18, date), (22, time), (24, date)] {
            entry[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        entry[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        entry[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        entry
    }
}

/// The name in UTF-16, if FAT can store it.
fn valid_name(name: &str) -> Result<Vec<u16>, FsError> {
    let forbidden = |c: char| c.is_control() || r#""*/:<>?\|"#.contains(c);
    let units: Vec<u16> = name.encode_utf16().collect();
    // Other systems drop trailing dots and spaces, which would lose the file.
    if units.is_empty() || units.len() > MAX_NAME || name.ends_with(['.', ' ']) || name.contains(forbidden) {
        return Err(FsError::InvalidPath);
    }
    Ok(units)
}

/// Whether `byte` may appear in a short name.
fn is_short(byte: u8) -> bool {
    byte.is_ascii_uppercase() || byte.is_ascii_digit() || b"!#$%&'()-@^_`{}~".contains(&byte)
}

fn pack(base: &[u8], extension: &[u8]) -> [u8; 11] {
    let mut name = [b' '; 11];
    name[..base.len()].copy_from_slice(base);
    name[8..8 + extension.len()].copy_from_slice(extension);
    name
}

/// The stored form of `name` if it is a short name exactly as written.
fn exact_short_name(name: &str) -> Option<[u8; 11]> {
    let (base, extension) = match name.split_once('.') {
        Some((_, "")) => return None,
        Some(parts) => parts,
        None => (name, ""),
    };
    let fits = (1..=8).contains(&base.len()) && extension.len() <= 3;
    let plain = base.bytes().chain(extension.bytes()).all(is_short);
    (fits && plain).then(|| pack(base.as_bytes(), extension.as_bytes()))
}

/// A short name for a long one, ending in the first number that is free.
fn alias(name: &str, taken: &BTreeSet<[u8; 11]>) -> Result<[u8; 11], FsError> {
    let clean = |part: &str| -> Vec<u8> {
        part.chars()
            .filter(|&c| c != ' ' && c != '.')
            .map(|c| u8::try_from(c.to_ascii_uppercase()).ok().filter(|&b| is_short(b)).unwrap_or(b'_'))
            .collect()
    };
    let stem = name.trim_start_matches('.');
    let (base, extension) = stem.rsplit_once('.').unwrap_or((stem, ""));
    let (base, mut extension) = (clean(base), clean(extension));
    extension.truncate(3);
    for number in 1..1_000_000u32 {
        let tail = alloc::format!("~{number}");
        let mut short = base[..base.len().min(8 - tail.len())].to_vec();
        short.extend_from_slice(tail.as_bytes());
        let candidate = pack(&short, &extension);
        if !taken.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(FsError::NoSpace)
}

/// The long name entries in the order they are stored: the last part first.
fn long_entries(units: &[u16], checksum: u8) -> Vec<[u8; ENTRY]> {
    let parts = units.len().div_ceil(UNITS.len());
    (0..parts)
        .rev()
        .map(|part| {
            let mut entry = [0; ENTRY];
            entry[0] = (part + 1) as u8 | if part + 1 == parts { 0x40 } else { 0 };
            entry[11] = ATTRIBUTE_LONG_NAME;
            entry[13] = checksum;
            for (index, at) in UNITS.into_iter().enumerate() {
                // The name ends with a zero, if there is room, then padding.
                let index = part * UNITS.len() + index;
                let unit = units.get(index).copied().unwrap_or(if index == units.len() { 0 } else { 0xffff });
                entry[at..at + 2].copy_from_slice(&unit.to_le_bytes());
            }
            entry
        })
        .collect()
}

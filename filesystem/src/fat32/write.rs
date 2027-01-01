//! Changing files.

use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use dx_base::util::time::DateTime;

use super::{ENTRY, FatNode, Volume};
use crate::vfs::{FsError, Node, NodeKind};

pub(super) const ATTRIBUTE_READ_ONLY: u8 = 0x01;
pub(super) const ATTRIBUTE_ARCHIVE: u8 = 0x20;

pub(super) const END_OF_CHAIN: u32 = 0x0fff_ffff;
const FREE: u32 = 0;
/// The bits of a table entry that are not reserved.
const VALUE: u32 = 0x0fff_ffff;

/// Bytes of the table handled in one request.
const TABLE_CHUNK: usize = 512;

impl Volume {
    /// Writes table entries, with one request for each run of neighbours.
    pub(super) fn set_entries(&self, changes: &[(u32, u32)]) -> Result<(), FsError> {
        let mut rest = changes;
        while let Some(&(start, _)) = rest.first() {
            let mut count = 1;
            while count < rest.len() && count < TABLE_CHUNK / 4 && rest[count].0 == start + count as u32 {
                count += 1;
            }
            let (run, after) = rest.split_at(count);
            for &copy in &self.copies {
                let at = copy + u64::from(start) * 4;
                let mut bytes = [0; TABLE_CHUNK];
                let bytes = &mut bytes[..count * 4];
                self.cache.read(at, bytes)?;
                for (entry, &(_, value)) in bytes.chunks_exact_mut(4).zip(run) {
                    let old = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
                    entry.copy_from_slice(&((old & !VALUE) | value).to_le_bytes());
                }
                self.cache.write(at, bytes)?;
            }
            rest = after;
        }
        Ok(())
    }

    /// Finds `count` free clusters, without marking them.
    pub(super) fn find_free(&self, count: usize, next_free: &mut u32) -> Result<Vec<u32>, FsError> {
        let end = self.clusters + 2;
        let mut found = Vec::new();
        if count > self.clusters as usize {
            return Err(FsError::NoSpace);
        }
        found.try_reserve_exact(count).map_err(|_| FsError::NoSpace)?;

        let mut bytes = [0; TABLE_CHUNK];
        let mut at = (*next_free).clamp(2, end - 1);
        let mut seen = 0;
        while found.len() < count {
            if seen >= self.clusters {
                return Err(FsError::NoSpace);
            }
            let chunk = (TABLE_CHUNK as u32 / 4).min(end - at).min(self.clusters - seen);
            let bytes = &mut bytes[..chunk as usize * 4];
            self.cache.read(self.table + u64::from(at) * 4, bytes)?;
            for (cluster, entry) in (at..).zip(bytes.chunks_exact(4)) {
                let value = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]) & VALUE;
                if value == FREE && found.len() < count {
                    found.push(cluster);
                }
            }
            seen += chunk;
            at = if at + chunk >= end { 2 } else { at + chunk };
        }
        if let Some(&last) = found.last() {
            *next_free = last + 1;
        }
        Ok(found)
    }

    /// Chains `clusters` together, ending the chain at the last.
    pub(super) fn link(&self, clusters: &[u32]) -> Result<(), FsError> {
        let following = clusters.iter().skip(1).copied().chain([END_OF_CHAIN]);
        let changes: Vec<_> = clusters.iter().copied().zip(following).collect();
        self.set_entries(&changes)
    }

    pub(super) fn free(&self, clusters: &[u32]) -> Result<(), FsError> {
        let changes: Vec<_> = clusters.iter().map(|&cluster| (cluster, FREE)).collect();
        self.set_entries(&changes)
    }

    /// Writes `data` at byte `offset` of the file held in `chain`, which covers
    /// it, with one request for each run of neighbouring clusters.
    fn write_chain(&self, chain: &[u32], offset: u64, data: &[u8]) -> Result<(), FsError> {
        let size = self.cluster_size;
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let mut index = (at / size) as usize;
            let position = self.position(chain[index]) + at % size;
            let mut length = (size - at % size) as usize;
            while length < data.len() - done && index + 1 < chain.len() && chain[index + 1] == chain[index] + 1 {
                index += 1;
                length += size as usize;
            }
            let length = length.min(data.len() - done);
            self.cache.write(position, &data[done..done + length])?;
            done += length;
        }
        Ok(())
    }

    fn zero_chain(&self, chain: &[u32], mut from: u64, to: u64) -> Result<(), FsError> {
        let zeros = [0; 4096];
        while from < to {
            let count = (to - from).min(zeros.len() as u64) as usize;
            self.write_chain(chain, from, &zeros[..count])?;
            from += count as u64;
        }
        Ok(())
    }
}

impl FatNode {
    /// Remembers what the directory entry now says.
    fn update(&self, first: u32, size: u32, chain: Vec<u32>) {
        let mut state = self.state.lock();
        state.first = first;
        state.size = size;
        state.chain = chain;
    }

    fn read_entry(&self) -> Result<[u8; ENTRY], FsError> {
        let mut entry = [0; ENTRY];
        let position = self.state.lock().position;
        self.volume.cache.read(position, &mut entry)?;
        Ok(entry)
    }

    /// Refuses anything but a file that may be changed.
    pub(super) fn writable_file(&self) -> Result<(), FsError> {
        self.present()?;
        if self.kind != NodeKind::File {
            return Err(FsError::IsADirectory);
        }
        if !self.volume.writable.load(Ordering::Acquire) || self.read_entry()?[11] & ATTRIBUTE_READ_ONLY != 0 {
            return Err(FsError::ReadOnly);
        }
        Ok(())
    }

    /// Runs a change, dropping the remembered chain if it fails, since the disk
    /// may then differ from it.
    pub(super) fn forgetting_on_error(&self, change: impl FnOnce() -> Result<(), FsError>) -> Result<(), FsError> {
        change().inspect_err(|_| self.state.lock().chain.clear())
    }

    /// Every cluster of the file, checked to be enough for its size.
    pub(super) fn whole_chain(&self) -> Result<Vec<u32>, FsError> {
        let (first, size) = {
            let state = self.state.lock();
            (state.first, state.size)
        };
        if first != 0 {
            let mut index = 0;
            while self.cluster(index)?.is_some() {
                index += 1;
            }
        }
        let chain = if first == 0 { Vec::new() } else { self.state.lock().chain.clone() };
        if (chain.len() as u64) < u64::from(size).div_ceil(self.volume.cluster_size) {
            return Err(FsError::Corrupt);
        }
        Ok(chain)
    }

    /// Points the directory entry at `first` with `size` bytes, stamped now.
    fn write_entry(&self, first: u32, size: u32) -> Result<(), FsError> {
        let mut entry = self.read_entry()?;
        entry[11] |= ATTRIBUTE_ARCHIVE;
        entry[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        entry[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        entry[28..32].copy_from_slice(&size.to_le_bytes());
        if let Some((date, time)) = self.volume.clock.and_then(|clock| clock()).and_then(timestamp) {
            // Modified, then last accessed, which has no time.
            entry[22..24].copy_from_slice(&time.to_le_bytes());
            entry[24..26].copy_from_slice(&date.to_le_bytes());
            entry[18..20].copy_from_slice(&date.to_le_bytes());
        }
        let position = self.state.lock().position;
        Ok(self.volume.cache.write(position, &entry)?)
    }

    /// Makes the file `length` bytes, no shorter than before, with `data` at
    /// `offset`. Anything between the old end and `offset` reads as zeros.
    pub(super) fn extend(&self, length: u64, offset: u64, data: &[u8], next_free: &mut u32) -> Result<(), FsError> {
        let new_size = u32::try_from(length).map_err(|_| FsError::NoSpace)?;
        let size = self.len();
        let mut chain = self.whole_chain()?;
        let old = chain.len();
        let needed = length.div_ceil(self.volume.cluster_size) as usize;
        if needed > old {
            let added = self.volume.find_free(needed - old, next_free)?;
            chain.try_reserve(added.len()).map_err(|_| FsError::NoSpace)?;
            // A chain of their own, which nothing points at yet.
            self.volume.link(&added)?;
            chain.extend(added);
        }

        self.volume.zero_chain(&chain, size, offset)?;
        self.volume.write_chain(&chain, offset, data)?;

        let grown = chain.len() > old;
        if grown || length > size {
            // The contents are durable before anything leads to them.
            self.volume.cache.flush()?;
        }
        if grown && old > 0 {
            self.volume.set_entries(&[(chain[old - 1], chain[old])])?;
            // The chain is long enough before the size says so.
            self.volume.cache.flush()?;
        }
        let first = chain.first().copied().unwrap_or(0);
        self.write_entry(first, new_size)?;
        if grown || length > size {
            self.volume.cache.flush()?;
        }
        self.update(first, new_size, chain);
        Ok(())
    }

    /// Cuts the file to `length` bytes
    pub(super) fn shrink(&self, length: u64, next_free: &mut u32) -> Result<(), FsError> {
        let mut chain = self.whole_chain()?;
        let keep = length.div_ceil(self.volume.cluster_size) as usize;
        let first = if keep == 0 { 0 } else { chain[0] };

        self.write_entry(first, length as u32)?;
        // The size is smaller before the chain is.
        self.volume.cache.flush()?;
        if keep < chain.len() {
            if keep > 0 {
                self.volume.set_entries(&[(chain[keep - 1], END_OF_CHAIN)])?;
                // Cut off before being freed.
                self.volume.cache.flush()?;
            }
            let freed = chain.split_off(keep);
            self.volume.free(&freed)?;
            self.volume.cache.flush()?;
            if let Some(&lowest) = freed.iter().min() {
                *next_free = (*next_free).min(lowest);
            }
        }
        self.update(first, length as u32, chain);
        Ok(())
    }
}

pub(super) fn timestamp(now: DateTime) -> Option<(u16, u16)> {
    let year = now.year.checked_sub(1980).filter(|&year| year < 128)?;
    let date = year << 9 | u16::from(now.month) << 5 | u16::from(now.day);
    let time = u16::from(now.hour) << 11 | u16::from(now.minute) << 5 | u16::from(now.second / 2);
    Some((date, time))
}

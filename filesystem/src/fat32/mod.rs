use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicBool, Ordering};

use dx_base::util::time::DateTime;

use crate::block::BlockDevice;
use crate::cache::Cache;
use crate::sync::Mutex;
use crate::vfs::{DirEntry, FileSystem, FsError, Node, NodeKind};

mod directory;
mod write;

/// Clock used to timestamp writes.
pub type Clock = fn() -> Option<DateTime>;

/// Number of cached volume blocks.
const CACHED_BLOCKS: usize = 64;
/// Maximum directory size in bytes.
const MAX_DIRECTORY: u64 = 65536 * ENTRY as u64;
const ENTRY: usize = 32;

/// Boot-sector offset of the dirty flag.
const STATE_OFFSET: u64 = 65;
const STATE_DIRTY: u8 = 0x01;
/// FAT clean-shutdown flag; clear while mounted writable.
const CLEAN_SHUTDOWN: u32 = 0x0800_0000;
/// Offset of the FAT flags entry.
const FLAGS_ENTRY: u64 = 4;
const FSINFO_UNKNOWN: u32 = u32::MAX;

const ATTRIBUTE_VOLUME_LABEL: u8 = 0x08;
const ATTRIBUTE_DIRECTORY: u8 = 0x10;
const ATTRIBUTE_LONG_NAME: u8 = 0x0f;

struct Volume {
    cache: Cache,
    /// Byte offset of the active FAT.
    table: u64,
    /// FAT offsets to update.
    copies: Vec<u64>,
    /// Byte offset of cluster 2's data.
    data: u64,
    cluster_size: u64,
    /// Number of data clusters.
    clusters: u32,
    root: u32,
    /// Live nodes keyed by directory-entry offset; root uses offset 0.
    nodes: Mutex<BTreeMap<u64, Weak<FatNode>>>,
    /// Serializes volume access and tracks the next free cluster.
    lock: Mutex<u32>,
    /// Mount-level writable state, changed under `lock`.
    writable: AtomicBool,
    clock: Option<Clock>,
}

pub struct Fat32 {
    volume: Arc<Volume>,
    was_dirty: bool,
}

impl Fat32 {
    /// Mounts the volume; a clock enables writes on a clean volume.
    pub fn mount(device: &'static dyn BlockDevice, clock: Option<Clock>) -> Result<Fat32, FsError> {
        if clock.is_some() && device.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let cache = Cache::new(device, CACHED_BLOCKS);
        let mut boot = [0; 512];
        cache.read(0, &mut boot)?;
        let le16 = |at: usize| u16::from_le_bytes([boot[at], boot[at + 1]]);
        let le32 = |at: usize| u32::from(le16(at)) | u32::from(le16(at + 2)) << 16;

        let sector = u64::from(le16(11));
        let per_cluster = u64::from(boot[13]);
        let reserved = u64::from(le16(14));
        let tables = u64::from(boot[16]);
        let total = match le16(19) {
            0 => u64::from(le32(32)),
            small => u64::from(small),
        };
        let table_sectors = u64::from(le32(36));
        let sane = boot[510..512] == [0x55, 0xaa]
            && matches!(sector, 512 | 1024 | 2048 | 4096)
            && per_cluster.is_power_of_two()
            && reserved != 0
            && matches!(tables, 1 | 2)
            // FAT32 requires these fields to be zero.
            && le16(17) == 0
            && le16(22) == 0
            && table_sectors != 0
            // Version 0 is the only defined version.
            && le16(42) == 0;
        let data_start = reserved + tables * table_sectors;
        if !sane || total <= data_start {
            return Err(FsError::Corrupt);
        }
        let device_size = device.block_count().saturating_mul(device.block_size() as u64);
        if total * sector > device_size {
            return Err(FsError::Corrupt);
        }

        let clusters = (total - data_start) / per_cluster;
        let root = le32(44);
        // Ensure the FAT can address every cluster.
        if clusters == 0
            || clusters > 0x0fff_fff5
            || (clusters + 2) * 4 > table_sectors * sector
            || root < 2
            || u64::from(root) >= clusters + 2
        {
            return Err(FsError::Corrupt);
        }

        // With mirroring disabled, only the active FAT is current.
        let flags = le16(40);
        let active = if flags & 0x80 != 0 { u64::from(flags & 0x0f) } else { 0 };
        if active >= tables {
            return Err(FsError::Corrupt);
        }

        let mirrored = if flags & 0x80 == 0 { 0..tables } else { active..active + 1 };
        let volume = Volume {
            cache,
            table: (reserved + active * table_sectors) * sector,
            copies: mirrored.map(|copy| (reserved + copy * table_sectors) * sector).collect(),
            data: data_start * sector,
            cluster_size: per_cluster * sector,
            clusters: clusters as u32,
            root,
            nodes: Mutex::new(BTreeMap::new()),
            lock: Mutex::new(2),
            writable: AtomicBool::new(false),
            clock,
        };

        let was_dirty = volume.is_dirty()?;
        if clock.is_some() {
            if was_dirty {
                return Err(FsError::Dirty);
            }
            volume.set_dirty(true)?;
            // FSInfo sector, if present.
            let info = u64::from(le16(48));
            if info != 0 && info < reserved {
                volume.forget_free_count(info * sector)?;
            }
            volume.writable.store(true, Ordering::Release);
        }
        Ok(Fat32 { volume: Arc::new(volume), was_dirty })
    }

    /// Whether the volume was dirty when mounted.
    pub fn was_dirty(&self) -> bool {
        self.was_dirty
    }
}

impl FileSystem for Fat32 {
    fn root(&self) -> Arc<dyn Node> {
        Volume::node(&self.volume, 0, NodeKind::Directory, self.volume.root, 0)
    }

    fn sync(&self) -> Result<(), FsError> {
        if self.is_writable() {
            self.volume.cache.flush()?;
        }
        Ok(())
    }

    fn unmount(&self) -> Result<(), FsError> {
        let _lock = self.volume.lock.lock();
        if self.is_writable() {
            // Flush data before marking the volume clean.
            self.volume.cache.flush()?;
            self.volume.set_dirty(false)?;
            self.volume.writable.store(false, Ordering::Release);
        }
        Ok(())
    }

    fn is_writable(&self) -> bool {
        self.volume.writable.load(Ordering::Acquire)
    }
}

impl Volume {
    fn node(volume: &Arc<Volume>, position: u64, kind: NodeKind, first: u32, size: u32) -> Arc<FatNode> {
        let mut nodes = volume.nodes.lock();
        if let Some(node) = nodes.get(&position).and_then(Weak::upgrade) {
            return node;
        }
        nodes.retain(|_, node| node.strong_count() > 0);
        let state = Mutex::new(State { position, first, size, chain: Vec::new(), removed: false });
        let node = Arc::new(FatNode { volume: volume.clone(), kind, state });
        nodes.insert(position, Arc::downgrade(&node));
        node
    }

    fn check(&self, cluster: u32) -> Result<u32, FsError> {
        if cluster >= 2 && cluster - 2 < self.clusters { Ok(cluster) } else { Err(FsError::Corrupt) }
    }

    /// Returns the next cluster, or `None` at the chain's end.
    fn next(&self, cluster: u32) -> Result<Option<u32>, FsError> {
        let mut entry = [0; 4];
        self.cache.read(self.table + u64::from(cluster) * 4, &mut entry)?;
        // Ignore the reserved high four bits.
        match u32::from_le_bytes(entry) & 0x0fff_ffff {
            0x0fff_fff8.. => Ok(None),
            next => self.check(next).map(Some),
        }
    }

    /// Checks both FAT dirty indicators.
    fn is_dirty(&self) -> Result<bool, FsError> {
        let (mut state, mut flags) = ([0; 1], [0; 4]);
        self.cache.read(STATE_OFFSET, &mut state)?;
        self.cache.read(self.table + FLAGS_ENTRY, &mut flags)?;
        Ok(state[0] & STATE_DIRTY != 0 || u32::from_le_bytes(flags) & CLEAN_SHUTDOWN == 0)
    }

    /// Updates both dirty indicators and flushes them.
    fn set_dirty(&self, dirty: bool) -> Result<(), FsError> {
        let mut state = [0; 1];
        self.cache.read(STATE_OFFSET, &mut state)?;
        state[0] = if dirty { state[0] | STATE_DIRTY } else { state[0] & !STATE_DIRTY };
        self.cache.write(STATE_OFFSET, &state)?;
        for &copy in &self.copies {
            let mut bytes = [0; 4];
            self.cache.read(copy + FLAGS_ENTRY, &mut bytes)?;
            let entry = u32::from_le_bytes(bytes);
            let entry = if dirty { entry & !CLEAN_SHUTDOWN } else { entry | CLEAN_SHUTDOWN };
            self.cache.write(copy + FLAGS_ENTRY, &entry.to_le_bytes())?;
        }
        Ok(self.cache.flush()?)
    }

    /// Marks the FSInfo free-cluster count as unknown.
    fn forget_free_count(&self, info: u64) -> Result<(), FsError> {
        let (mut lead, mut middle) = ([0; 4], [0; 4]);
        self.cache.read(info, &mut lead)?;
        self.cache.read(info + 484, &mut middle)?;
        if lead == *b"RRaA" && middle == *b"rrAa" {
            self.cache.write(info + 488, &FSINFO_UNKNOWN.to_le_bytes())?;
            self.cache.write(info + 492, &FSINFO_UNKNOWN.to_le_bytes())?;
            self.cache.flush()?;
        }
        Ok(())
    }

    fn position(&self, cluster: u32) -> u64 {
        self.data + u64::from(cluster - 2) * self.cluster_size
    }
}

struct FatNode {
    volume: Arc<Volume>,
    kind: NodeKind,
    state: Mutex<State>,
}

struct State {
    /// Directory-entry offset; zero for the root.
    position: u64,
    first: u32,
    size: u32,
    /// Cached prefix of the cluster chain.
    chain: Vec<u32>,
    /// Whether the directory entry was deleted.
    removed: bool,
}

struct Item {
    name: String,
    /// Short 8.3 alias.
    short: String,
    /// On-disk 8.3 name.
    raw: [u8; 11],
    attributes: u8,
    /// Long-name entry offsets.
    long: Vec<u64>,
    kind: NodeKind,
    cluster: u32,
    size: u32,
    position: u64,
}

/// In-progress long filename.
#[derive(Default)]
struct LongName {
    units: Vec<u16>,
    /// Next expected ordinal; zero when complete.
    next: u8,
    checksum: u8,
    /// Long-name entry offsets.
    positions: Vec<u64>,
}

impl LongName {
    fn add(&mut self, entry: &[u8], position: u64) {
        let ordinal = entry[0] & 0x1f;
        if entry[0] & 0x40 != 0 && (1..=20).contains(&ordinal) {
            // Long-name entries are stored in reverse order.
            self.units.clear();
            self.positions.clear();
            self.units.resize(usize::from(ordinal) * 13, 0);
            self.next = ordinal;
            self.checksum = entry[13];
        }
        if ordinal == 0 || ordinal != self.next || entry[13] != self.checksum {
            *self = LongName::default();
            return;
        }
        let offsets = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
        let base = usize::from(ordinal - 1) * 13;
        for (index, at) in offsets.into_iter().enumerate() {
            self.units[base + index] = u16::from_le_bytes([entry[at], entry[at + 1]]);
        }
        self.next -= 1;
        self.positions.push(position);
    }

    /// Returns a complete name matching `short` and its entry offsets.
    fn take(&mut self, short: &[u8]) -> Option<(String, Vec<u64>)> {
        let long = core::mem::take(self);
        let checksum = checksum(&short[..11]);
        if long.units.is_empty() || long.next != 0 || long.checksum != checksum {
            return None;
        }
        let units = long.units.into_iter().take_while(|&unit| unit != 0);
        let name: String = char::decode_utf16(units).map(|c| printable(c.unwrap_or('\u{fffd}'))).collect();
        (!matches!(name.as_str(), "" | "." | "..")).then_some((name, long.positions))
    }
}

/// Computes the checksum linking long-name entries to an 8.3 name.
fn checksum(short: &[u8]) -> u8 {
    short.iter().fold(0, |sum: u8, &byte| sum.rotate_right(1).wrapping_add(byte))
}

/// Replaces control characters and separators with U+FFFD.
fn printable(c: char) -> char {
    if c.is_control() || c == '/' { '\u{fffd}' } else { c }
}

/// Decodes an 8.3 name and applies its case flags.
fn short_name(entry: &[u8]) -> String {
    let part = |bytes: &[u8], lower: bool| -> String {
        let length = bytes.iter().rposition(|&byte| byte != b' ').map_or(0, |last| last + 1);
        bytes[..length]
            .iter()
            .map(|&byte| {
                // Non-ASCII bytes need an unknown code page.
                let c = if byte.is_ascii() { printable(byte as char) } else { '\u{fffd}' };
                if lower { c.to_ascii_lowercase() } else { c }
            })
            .collect()
    };
    let mut base = [0; 8];
    base.copy_from_slice(&entry[..8]);
    // 0x05 encodes a real leading 0xe5.
    if base[0] == 0x05 {
        base[0] = 0xe5;
    }
    let mut name = part(&base, entry[12] & 0x08 != 0);
    let extension = part(&entry[8..11], entry[12] & 0x10 != 0);
    if !extension.is_empty() {
        name.push('.');
        name.push_str(&extension);
    }
    name
}

/// Compares names case-insensitively as FAT does.
fn same_name(a: &str, b: &str) -> bool {
    a.chars().flat_map(char::to_uppercase).eq(b.chars().flat_map(char::to_uppercase))
}

impl FatNode {
    /// Returns `NotFound` if this node was removed.
    fn present(&self) -> Result<(), FsError> {
        if self.state.lock().removed { Err(FsError::NotFound) } else { Ok(()) }
    }

    /// Finds a name by long or short alias, ignoring case.
    fn find(&self, name: &str) -> Result<Option<Item>, FsError> {
        self.scan(|item| (same_name(&item.name, name) || same_name(&item.short, name)).then_some(item))
    }

    /// Returns the `index`th cluster, if present.
    fn cluster(&self, index: u64) -> Result<Option<u32>, FsError> {
        // Bound traversal by the volume size to catch loops.
        if index >= u64::from(self.volume.clusters) {
            return Err(FsError::Corrupt);
        }
        let index = index as usize;
        let mut state = self.state.lock();
        let State { first, chain, .. } = &mut *state;
        if chain.is_empty() {
            let first = self.volume.check(*first)?;
            chain.try_reserve(1).map_err(|_| FsError::NoSpace)?;
            chain.push(first);
        }
        while chain.len() <= index {
            let Some(next) = self.volume.next(chain[chain.len() - 1])? else { return Ok(None) };
            chain.try_reserve(1).map_err(|_| FsError::NoSpace)?;
            chain.push(next);
        }
        Ok(Some(chain[index]))
    }

    /// Visits entries until `visit` returns a value.
    fn scan<T>(&self, mut visit: impl FnMut(Item) -> Option<T>) -> Result<Option<T>, FsError> {
        if self.kind != NodeKind::Directory {
            return Err(FsError::NotADirectory);
        }
        let size = self.volume.cluster_size;
        let mut long = LongName::default();
        let mut offset = 0;
        loop {
            if offset >= MAX_DIRECTORY {
                return Err(FsError::Corrupt);
            }
            let Some(cluster) = self.cluster(offset / size)? else { return Ok(None) };
            let position = self.volume.position(cluster) + offset % size;
            let mut sector = [0; 512];
            self.volume.cache.read(position, &mut sector)?;
            offset += sector.len() as u64;

            for (index, entry) in sector.chunks_exact(ENTRY).enumerate() {
                let position = position + (index * ENTRY) as u64;
                match entry[0] {
                    // End of directory entries.
                    0 => return Ok(None),
                    0xe5 => long = LongName::default(),
                    _ if entry[11] & 0x3f == ATTRIBUTE_LONG_NAME => long.add(entry, position),
                    _ if entry[11] & ATTRIBUTE_VOLUME_LABEL != 0 => long = LongName::default(),
                    _ => {
                        let short = short_name(entry);
                        let (name, long) = long.take(entry).unwrap_or_else(|| (short.clone(), Vec::new()));
                        if matches!(short.as_str(), "" | "." | "..") {
                            continue;
                        }
                        let le16 = |at: usize| u32::from(u16::from_le_bytes([entry[at], entry[at + 1]]));
                        let directory = entry[11] & ATTRIBUTE_DIRECTORY != 0;
                        let item = Item {
                            name,
                            short,
                            raw: core::array::from_fn(|at| entry[at]),
                            attributes: entry[11],
                            long,
                            kind: if directory { NodeKind::Directory } else { NodeKind::File },
                            cluster: le16(20) << 16 | le16(26),
                            size: if directory { 0 } else { le16(28) | le16(30) << 16 },
                            position,
                        };
                        if let Some(found) = visit(item) {
                            return Ok(Some(found));
                        }
                    }
                }
            }
        }
    }
}

impl Node for FatNode {
    fn kind(&self) -> NodeKind {
        self.kind
    }

    fn len(&self) -> u64 {
        u64::from(self.state.lock().size)
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Node>, FsError> {
        let _lock = self.volume.lock.lock();
        self.present()?;
        let item = self.find(name)?.ok_or(FsError::NotFound)?;
        Ok(Volume::node(&self.volume, item.position, item.kind, item.cluster, item.size))
    }

    fn entries(&self) -> Result<Vec<DirEntry>, FsError> {
        let _lock = self.volume.lock.lock();
        self.present()?;
        let mut entries = Vec::new();
        self.scan(|item| {
            entries.push(DirEntry { name: item.name, kind: item.kind, len: u64::from(item.size) });
            None::<()>
        })?;
        Ok(entries)
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<usize, FsError> {
        if self.kind != NodeKind::File {
            return Err(FsError::IsADirectory);
        }
        let _lock = self.volume.lock.lock();
        self.present()?;
        let left = self.len().saturating_sub(offset);
        let length = usize::try_from(left).map_or(buffer.len(), |left| left.min(buffer.len()));
        let size = self.volume.cluster_size;
        let mut done = 0;
        while done < length {
            let at = offset + done as u64;
            // A chain shorter than the file is corrupt.
            let cluster = self.cluster(at / size)?.ok_or(FsError::Corrupt)?;
            let count = ((size - at % size) as usize).min(length - done);
            let position = self.volume.position(cluster) + at % size;
            self.volume.cache.read(position, &mut buffer[done..done + count])?;
            done += count;
        }
        Ok(length)
    }

    fn write_at(&self, offset: u64, data: &[u8]) -> Result<usize, FsError> {
        let mut next_free = self.volume.lock.lock();
        self.writable_file()?;
        if !data.is_empty() {
            let end = offset.checked_add(data.len() as u64).ok_or(FsError::NoSpace)?;
            let size = end.max(self.len());
            self.forgetting_on_error(|| self.extend(size, offset, data, &mut next_free))?;
        }
        Ok(data.len())
    }

    fn create(&self, name: &str, kind: NodeKind) -> Result<Arc<dyn Node>, FsError> {
        let mut next_free = self.volume.lock.lock();
        self.writable_directory()?;
        let created = self.add(name, kind, &mut next_free);
        if created.is_err() {
            // A failed write may leave the cached chain stale.
            self.state.lock().chain.clear();
        }
        Ok(created?)
    }

    fn rename(&self, name: &str, target: &dyn Node, new_name: &str) -> Result<(), FsError> {
        let mut next_free = self.volume.lock.lock();
        self.writable_directory()?;
        let target: &dyn Any = target;
        let target = target.downcast_ref::<FatNode>().ok_or(FsError::CrossDevice)?;
        if !Arc::ptr_eq(&self.volume, &target.volume) {
            return Err(FsError::CrossDevice);
        }
        target.writable_directory()?;
        let renamed = self.move_entry(name, target, new_name, &mut next_free);
        if renamed.is_err() {
            self.state.lock().chain.clear();
            target.state.lock().chain.clear();
        }
        renamed
    }

    fn remove(&self, name: &str) -> Result<(), FsError> {
        let mut next_free = self.volume.lock.lock();
        self.writable_directory()?;
        self.delete(name, &mut next_free)
    }

    fn truncate(&self, length: u64) -> Result<(), FsError> {
        let mut next_free = self.volume.lock.lock();
        self.writable_file()?;
        let size = self.len();
        self.forgetting_on_error(|| {
            if length < size {
                self.shrink(length, &mut next_free)
            } else if length > size {
                self.extend(length, length, &[], &mut next_free)
            } else {
                Ok(())
            }
        })
    }
}

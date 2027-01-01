use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use filesystem::block::{BlockDevice, BlockError};
use filesystem::fat32::Fat32;
use dx_base::util::time::DateTime;
use filesystem::vfs::{FileSystem, FsError, Node, NodeKind, Vfs};

struct Image(Vec<u8>);

impl BlockDevice for Image {
    fn block_size(&self) -> usize {
        512
    }

    fn block_count(&self) -> u64 {
        self.0.len() as u64 / 512
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(first, buffer.len())?;
        let at = first as usize * 512;
        buffer.copy_from_slice(&self.0[at..at + buffer.len()]);
        Ok(())
    }

    fn write_blocks(&self, _first: u64, _data: &[u8]) -> Result<(), BlockError> {
        Err(BlockError::ReadOnly)
    }

    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

fn put(disk: &mut [u8], at: usize, bytes: &[u8]) {
    disk[at..at + bytes.len()].copy_from_slice(bytes);
}

fn entry(name: &[u8; 11], attribute: u8, cluster: u16, size: u32) -> [u8; 32] {
    let mut entry = [0; 32];
    put(&mut entry, 0, name);
    entry[11] = attribute;
    put(&mut entry, 26, &cluster.to_le_bytes());
    put(&mut entry, 28, &size.to_le_bytes());
    entry
}

/// The entry that gives `short` the long name `name`, of at most 13 units.
fn long_entry(name: &str, short: &[u8; 11]) -> [u8; 32] {
    let mut units: Vec<u16> = name.encode_utf16().collect();
    units.push(0);
    units.resize(13, 0xffff);
    let mut entry = [0; 32];
    entry[0] = 0x41;
    entry[11] = 0x0f;
    entry[13] = short.iter().fold(0u8, |sum, &byte| sum.rotate_right(1).wrapping_add(byte));
    for (unit, at) in units.iter().zip([1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30]) {
        put(&mut entry, at, &unit.to_le_bytes());
    }
    entry
}

/// A volume of 100 clusters of one sector: one reserved sector, one table, then
/// the data. The root is cluster 2; `Sub` is 3; its file is in 5 and then 4.
fn image() -> Vec<u8> {
    let mut disk = vec![0; 102 * 512];
    put(&mut disk, 0, &[0xeb, 0x58, 0x90]);
    put(&mut disk, 11, &512u16.to_le_bytes());
    disk[13] = 1;
    put(&mut disk, 14, &1u16.to_le_bytes());
    disk[16] = 1;
    put(&mut disk, 32, &102u32.to_le_bytes());
    put(&mut disk, 36, &1u32.to_le_bytes());
    put(&mut disk, 44, &2u32.to_le_bytes());
    put(&mut disk, 510, &[0x55, 0xaa]);
    for (cluster, next) in [(2, 0x0fff_ffffu32), (3, 0x0fff_ffff), (4, 0x0fff_ffff), (5, 4)] {
        put(&mut disk, 512 + cluster * 4, &next.to_le_bytes());
    }

    let data = 2 * 512;
    put(&mut disk, data, &entry(b"LABEL      ", 0x08, 0, 0));
    put(&mut disk, data + 32, &long_entry("Sub Folder", b"SUBFOL~1   "));
    put(&mut disk, data + 64, &entry(b"SUBFOL~1   ", 0x10, 3, 0));
    put(&mut disk, data + 512, &entry(b".          ", 0x10, 3, 0));
    put(&mut disk, data + 544, &entry(b"DATA    BIN", 0x20, 5, 700));
    disk[data + 3 * 512..data + 4 * 512].fill(b'b');
    disk[data + 2 * 512..data + 3 * 512].fill(b'c');
    disk
}

fn mount(image: Vec<u8>) -> Vfs {
    let vfs = Vfs::new();
    let device = Box::leak(Box::new(Image(image)));
    vfs.mount("/", "test", Arc::new(Fat32::mount(device, None).unwrap())).unwrap();
    vfs
}

#[test]
fn names_are_long_or_short_in_any_case() {
    let vfs = mount(image());
    let names: Vec<_> = vfs.open("/").unwrap().entries().unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["Sub Folder"]);
    assert!(vfs.open("/sub folder/data.bin").is_ok());
    assert!(vfs.open("/SUBFOL~1/DATA.BIN").is_ok());
}

#[test]
fn a_file_has_one_live_node() {
    let vfs = mount(image());
    let first = vfs.open("/Sub Folder/data.bin").unwrap();
    let second = vfs.open("/subfol~1/DATA.BIN").unwrap();
    assert!(std::ptr::addr_eq(Arc::as_ptr(&first), Arc::as_ptr(&second)));
}

#[test]
fn reads_follow_the_chain_and_stop_at_the_size() {
    let vfs = mount(image());
    let file = vfs.open("/Sub Folder/DATA.BIN").unwrap();
    let mut data = [0; 1024];
    assert_eq!(file.read_at(0, &mut data), Ok(700));
    assert!(data[..512].iter().all(|&byte| byte == b'b'));
    assert!(data[512..700].iter().all(|&byte| byte == b'c'));
    assert_eq!(file.read_at(510, &mut data[..4]), Ok(4));
    assert_eq!(&data[..4], b"bbcc");
    assert_eq!(file.read_at(700, &mut data), Ok(0));
    assert_eq!(file.write_at(0, b"x"), Err(FsError::ReadOnly));
}

#[test]
fn damaged_chains_are_errors() {
    // Ends early, loops, leaves the volume, and points at a free cluster.
    for next in [0x0fff_ffffu32, 5, 5000, 0] {
        let mut disk = image();
        put(&mut disk, 512 + 5 * 4, &next.to_le_bytes());
        // Long enough that the loop is noticed.
        if next == 5 {
            put(&mut disk, 3 * 512 + 32 + 28, &100_000u32.to_le_bytes());
        }
        let file = mount(disk).open("/Sub Folder/DATA.BIN").unwrap();
        let mut data = vec![0; 100_000];
        assert_eq!(file.read_at(0, &mut data), Err(FsError::Corrupt), "next {next}");
    }
}

#[test]
fn other_formats_are_refused() {
    let device = Box::leak(Box::new(Image(vec![0; 4096])));
    assert!(matches!(Fat32::mount(device, None), Err(FsError::Corrupt)));
}

/// A disk with a volatile write cache that loses power after a number of
/// writes.
struct CrashDisk(Mutex<CrashState>);

#[derive(Clone)]
struct CrashState {
    /// What has been written, as reads see it.
    cached: Vec<u8>,
    /// What had been flushed.
    durable: Vec<u8>,
    /// Writes since then.
    pending: Vec<(usize, Vec<u8>)>,
    writes_left: usize,
}

impl CrashDisk {
    fn leak(image: Vec<u8>, writes_left: usize) -> &'static CrashDisk {
        let state = CrashState { cached: image.clone(), durable: image, pending: Vec::new(), writes_left };
        Box::leak(Box::new(CrashDisk(Mutex::new(state))))
    }

    fn state(&self) -> CrashState {
        self.0.lock().unwrap().clone()
    }
}

impl BlockDevice for CrashDisk {
    fn block_size(&self) -> usize {
        512
    }

    fn block_count(&self) -> u64 {
        self.0.lock().unwrap().cached.len() as u64 / 512
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(first, buffer.len())?;
        let at = first as usize * 512;
        buffer.copy_from_slice(&self.0.lock().unwrap().cached[at..at + buffer.len()]);
        Ok(())
    }

    fn write_blocks(&self, first: u64, data: &[u8]) -> Result<(), BlockError> {
        self.check_range(first, data.len())?;
        let mut state = self.0.lock().unwrap();
        state.writes_left = state.writes_left.checked_sub(1).ok_or(BlockError::Io)?;
        let at = first as usize * 512;
        state.cached[at..at + data.len()].copy_from_slice(data);
        state.pending.push((at, data.to_vec()));
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        let mut state = self.0.lock().unwrap();
        if state.writes_left == 0 {
            return Err(BlockError::Io);
        }
        state.durable = state.cached.clone();
        state.pending.clear();
        Ok(())
    }
}

/// The test image marked as cleanly shut down, with a free space hint and 300
/// clusters. Clusters 6 to 128 are taken, so new ones have their table entries
/// in another sector than the file's, and the two can reach the disk apart.
fn clean_image() -> Vec<u8> {
    let mut disk = image();
    // A second reserved sector for the hint, and two more of table.
    disk.splice(512..512, [0; 512]);
    disk.splice(3 * 512..3 * 512, [0; 2 * 512]);
    disk.resize(305 * 512, 0);
    put(&mut disk, 14, &2u16.to_le_bytes());
    put(&mut disk, 32, &305u32.to_le_bytes());
    put(&mut disk, 36, &3u32.to_le_bytes());
    put(&mut disk, 48, &1u16.to_le_bytes());
    put(&mut disk, 512, b"RRaA");
    put(&mut disk, 512 + 484, b"rrAa");
    put(&mut disk, 512 + 488, &90u32.to_le_bytes());
    put(&mut disk, 2 * 512 + 4, &0x0fff_ffffu32.to_le_bytes());
    for cluster in 6..=128 {
        put(&mut disk, 2 * 512 + cluster * 4, &0x0fff_ffffu32.to_le_bytes());
    }
    disk
}

/// Where the test file's directory entry is in `clean_image`.
const ENTRY_AT: usize = 6 * 512 + 32;

fn is_marked_dirty(disk: &[u8]) -> bool {
    disk[65] & 1 != 0 || disk[2 * 512 + 7] & 0x08 == 0
}

#[test]
fn a_writable_mount_marks_the_volume_until_unmounted() {
    let disk = CrashDisk::leak(clean_image(), usize::MAX);
    let filesystem = Fat32::mount(disk, Some(clock)).unwrap();
    assert!(!filesystem.was_dirty() && filesystem.is_writable());
    let mounted = disk.state().durable;
    assert!(is_marked_dirty(&mounted));
    assert_eq!(mounted[512 + 488..512 + 492], [0xff; 4]);

    filesystem.unmount().unwrap();
    assert!(!filesystem.is_writable());
    assert!(!is_marked_dirty(&disk.state().durable));
}

#[test]
fn a_volume_found_dirty_is_only_mounted_read_only() {
    // Either mark is enough.
    for (at, value) in [(65, 1), (2 * 512 + 7, 0x07)] {
        let mut image = clean_image();
        image[at] = value;
        let disk = CrashDisk::leak(image.clone(), usize::MAX);
        assert!(matches!(Fat32::mount(disk, Some(clock)), Err(FsError::Dirty)));
        assert_eq!(disk.state().cached, image);
        assert!(Fat32::mount(disk, None).unwrap().was_dirty());
    }
}

#[test]
fn a_power_cut_never_leaves_a_changed_volume_marked_clean() {
    let original = clean_image();
    for writes in 0..12 {
        let disk = CrashDisk::leak(original.clone(), writes);
        if let Ok(filesystem) = Fat32::mount(disk, Some(clock)) {
            let _ = filesystem.unmount();
        }
        let state = disk.state();
        // Unflushed writes may or may not have reached the disk.
        for after in [state.durable, state.cached] {
            let hint = 512 + 488..512 + 496;
            let changed = after[hint.clone()] != original[hint];
            // Clean again is fine: the hint was left as unknown.
            let finished = after[512 + 488..512 + 492] == [0xff; 4];
            assert!(!changed || finished || is_marked_dirty(&after), "after {writes} writes");
            assert!(Fat32::mount(CrashDisk::leak(after, 0), None).is_ok());
        }
    }
}

fn clock() -> Option<DateTime> {
    Some(DateTime::from_unix(1_798_761_599))
}

impl CrashState {
    /// What the disk might hold after losing power: none of the unflushed
    /// writes, all of them, any one alone, or all but any one.
    fn outcomes(&self) -> Vec<Vec<u8>> {
        let apply = |keep: &dyn Fn(usize) -> bool| {
            let mut disk = self.durable.clone();
            for (index, (at, data)) in self.pending.iter().enumerate() {
                if keep(index) {
                    put(&mut disk, *at, data);
                }
            }
            disk
        };
        let mut outcomes = vec![self.durable.clone(), self.cached.clone()];
        for one in 0..self.pending.len() {
            outcomes.push(apply(&|index| index == one));
            outcomes.push(apply(&|index| index != one));
        }
        outcomes
    }
}

fn open(disk: &'static CrashDisk, writable: bool) -> (Fat32, Arc<dyn Node>) {
    let filesystem = Fat32::mount(disk, writable.then_some(clock as fn() -> _)).unwrap();
    let folder = filesystem.root().lookup("Sub Folder").unwrap();
    let file = folder.lookup("DATA.BIN").unwrap();
    (filesystem, file)
}

fn contents(file: &dyn Node) -> Vec<u8> {
    let mut data = vec![0; file.len() as usize];
    assert_eq!(file.read_at(0, &mut data), Ok(data.len()));
    data
}

fn original() -> Vec<u8> {
    [vec![b'b'; 512], vec![b'c'; 188]].concat()
}

/// The chain of the test file and its recorded size, in an image made by
/// `clean_image`.
fn chain_and_size(disk: &[u8]) -> (Vec<u32>, u32) {
    let le32 = |at: usize| u32::from_le_bytes(disk[at..at + 4].try_into().unwrap());
    let entry = ENTRY_AT;
    let mut cluster = u32::from(u16::from_le_bytes([disk[entry + 26], disk[entry + 27]]));
    let mut chain = Vec::new();
    while (2..302).contains(&cluster) {
        assert!(!chain.contains(&cluster), "loop");
        chain.push(cluster);
        cluster = le32(2 * 512 + cluster as usize * 4) & 0x0fff_ffff;
    }
    assert!(chain.is_empty() || cluster >= 0x0fff_fff8, "chain runs into {cluster:#x}");
    (chain, le32(entry + 28))
}

fn run(change: impl Fn(&dyn Node) -> Result<(), FsError>) -> Vec<u8> {
    let disk = CrashDisk::leak(clean_image(), usize::MAX);
    let (filesystem, file) = open(disk, true);
    change(&*file).unwrap();
    let seen = contents(&*file);
    filesystem.unmount().unwrap();
    // A fresh mount sees what the live node did.
    assert_eq!(contents(&*open(disk, false).1), seen);
    let state = disk.state();
    let (chain, size) = chain_and_size(&state.durable);
    assert_eq!(chain.len(), (size as usize).div_ceil(512), "clusters left over");
    seen
}

#[test]
fn files_can_be_overwritten_grown_and_cut() {
    let overwritten = run(|file| file.write_at(510, b"XXXX").map(drop));
    assert_eq!(overwritten.len(), 700);
    assert_eq!(&overwritten[508..516], b"bbXXXXcc");

    let grown = run(|file| file.write_at(2000, &[b'z'; 3000]).map(drop));
    assert_eq!(grown[..700], original());
    assert!(grown[700..2000].iter().all(|&byte| byte == 0));
    assert_eq!(grown[2000..], [b'z'; 3000]);

    assert_eq!(run(|file| file.truncate(10)), [b'b'; 10]);
    assert_eq!(run(|file| file.truncate(0)), b"");
    // From empty, and over clusters that have held something else.
    let again = run(|file| {
        file.truncate(0)?;
        file.truncate(900)
    });
    assert_eq!(again, [0; 900]);
}

#[test]
fn a_full_volume_is_left_as_it_was() {
    let disk = CrashDisk::leak(clean_image(), usize::MAX);
    let (_filesystem, file) = open(disk, true);
    let before = disk.state().cached;
    assert_eq!(file.write_at(0, &vec![1; 300 * 512]), Err(FsError::NoSpace));
    assert_eq!(file.truncate(u64::from(u32::MAX) + 1), Err(FsError::NoSpace));
    assert_eq!(disk.state().cached, before);
    // Everything that is left fits exactly: 173 free and the file's two.
    assert_eq!(file.write_at(0, &vec![1; 175 * 512]), Ok(175 * 512));
}

#[test]
fn read_only_files_and_mounts_refuse_changes() {
    let mut image = clean_image();
    image[ENTRY_AT + 11] |= 0x01;
    let disk = CrashDisk::leak(image, usize::MAX);
    assert_eq!(open(disk, true).1.truncate(0), Err(FsError::ReadOnly));
    let disk = CrashDisk::leak(clean_image(), usize::MAX);
    assert_eq!(open(disk, false).1.write_at(0, b"x"), Err(FsError::ReadOnly));
    let (filesystem, file) = open(disk, true);
    filesystem.unmount().unwrap();
    assert_eq!(file.write_at(0, b"x"), Err(FsError::ReadOnly));
}

#[test]
fn a_power_cut_during_a_change_damages_nothing() {
    let changes: [&dyn Fn(&dyn Node) -> Result<(), FsError>; 5] = [
        &|file| file.write_at(700, &[b'z'; 2000]).map(drop),
        &|file| file.truncate(10),
        &|file| file.truncate(0),
        &|file| file.write_at(3000, b"far").map(drop),
        // Cut inside the added part, so the end and the freed are far apart.
        &|file| file.write_at(700, &[b'z'; 2000]).and_then(|_| file.truncate(800)),
    ];
    for (number, change) in changes.iter().enumerate() {
        for writes in 0..40 {
            let disk = CrashDisk::leak(clean_image(), writes);
            if let Ok(filesystem) = Fat32::mount(disk, Some(clock)) {
                let file = filesystem.root().lookup("Sub Folder").unwrap().lookup("DATA.BIN").unwrap();
                let _ = change(&*file);
            }
            for after in disk.state().outcomes() {
                let (chain, size) = chain_and_size(&after);
                assert!(chain.len() >= (size as usize).div_ceil(512), "change {number}, {writes} writes");
                let data = contents(&*open(CrashDisk::leak(after, 0), false).1);
                // What was there and still is inside the file is unharmed.
                let kept = data.len().min(700);
                assert_eq!(data[..kept], original()[..kept], "change {number}, {writes} writes");
                // Nothing beyond it is left over from the disk.
                assert!(data[kept..].iter().all(|byte| matches!(byte, 0 | b'z' | b'f' | b'a' | b'r')));
            }
        }
    }
}

type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// Every name on the volume, with the contents of files.
fn tree(directory: &dyn Node, path: &str, found: &mut Tree) {
    for entry in directory.entries().unwrap() {
        let name = format!("{path}/{}", entry.name);
        let node = directory.lookup(&entry.name).unwrap();
        if entry.kind == NodeKind::Directory {
            found.insert(name.clone(), None);
            tree(&*node, &name, found);
        } else {
            found.insert(name, Some(contents(&*node)));
        }
    }
}

/// Checks that no chain loops, runs into free space or is shared, and that each
/// covers its file, in an image made by `clean_image`.
fn check_clusters(disk: &[u8]) {
    let le16 = |at: usize| u32::from(u16::from_le_bytes([disk[at], disk[at + 1]]));
    let entry = |cluster: u32| {
        let at = 2 * 512 + cluster as usize * 4;
        u32::from_le_bytes(disk[at..at + 4].try_into().unwrap()) & 0x0fff_ffff
    };
    let mut used = BTreeSet::new();
    let mut pending = vec![(2u32, None)];
    while let Some((first, size)) = pending.pop() {
        let mut chain = Vec::new();
        let mut cluster = first;
        while cluster != 0 && cluster < 0x0fff_fff8 {
            assert!((2..302).contains(&cluster), "chain runs into {cluster}");
            assert!(used.insert(cluster), "cluster {cluster} is shared");
            chain.push(cluster);
            cluster = entry(cluster);
            assert_ne!(cluster, 0, "chain runs into free space");
        }
        if let Some(size) = size {
            assert!(chain.len() >= (size as usize).div_ceil(512), "file is longer than its chain");
            continue;
        }
        // A directory: cluster 2 is at block 5.
        let slots = chain.iter().flat_map(|&c| (0..16).map(move |slot| (c as usize + 3) * 512 + slot * 32));
        for at in slots.take_while(|&at| disk[at] != 0) {
            if disk[at] == 0xe5 || disk[at] == b'.' || disk[at + 11] == 0x0f || disk[at + 11] & 0x08 != 0 {
                continue;
            }
            let first = le16(at + 20) << 16 | le16(at + 26);
            let directory = disk[at + 11] & 0x10 != 0;
            pending.push((first, (!directory).then(|| le16(at + 28) | le16(at + 30) << 16)));
        }
    }
}

fn root(disk: &'static CrashDisk, writable: bool) -> (Fat32, Arc<dyn Node>) {
    let filesystem = Fat32::mount(disk, writable.then_some(clock as fn() -> _)).unwrap();
    let root = filesystem.root();
    (filesystem, root)
}

#[test]
fn files_and_directories_are_created_and_removed() {
    let disk = CrashDisk::leak(clean_image(), usize::MAX);
    let (filesystem, top) = root(disk, true);
    let long = "A rather long name, ünï ✓.text";
    let folder = top.create("New Folder", NodeKind::Directory).unwrap();
    folder.create(long, NodeKind::File).unwrap().write_at(0, b"hello").unwrap();
    // Enough to need more clusters for the directory, twice over.
    for number in 0..40 {
        folder.create(&format!("file number {number}"), NodeKind::File).unwrap();
    }
    folder.create("UPPER.TXT", NodeKind::File).unwrap();
    assert!(matches!(folder.create("upper.txt", NodeKind::File), Err(FsError::AlreadyExists)));
    assert_eq!(folder.entries().unwrap().len(), 42);
    assert_eq!(top.remove("new folder"), Err(FsError::NotEmpty));
    filesystem.unmount().unwrap();
    check_clusters(&disk.state().durable);

    let (filesystem, top) = root(disk, true);
    let folder = top.lookup("New Folder").unwrap();
    assert_eq!(contents(&*folder.lookup(long).unwrap()), b"hello");
    let held = folder.lookup(long).unwrap();
    folder.remove(long).unwrap();
    assert_eq!(held.len(), 5);
    assert_eq!(held.read_at(0, &mut [0; 5]), Err(FsError::NotFound));
    assert_eq!(held.write_at(0, b"x"), Err(FsError::NotFound));
    // The same place is used again, by a different node.
    let again = folder.create(long, NodeKind::File).unwrap();
    assert!(!std::ptr::addr_eq(Arc::as_ptr(&held), Arc::as_ptr(&again)));
    for entry in folder.entries().unwrap() {
        folder.remove(&entry.name).unwrap();
    }
    top.remove("New Folder").unwrap();
    assert!(matches!(folder.create("late", NodeKind::File), Err(FsError::NotFound)));
    filesystem.unmount().unwrap();
    let state = disk.state();
    check_clusters(&state.durable);
    // Everything taken has been given back.
    let free = |disk: &[u8]| (2..302).filter(|c| disk[2 * 512 + c * 4..][..4] == [0; 4]).count();
    assert_eq!(free(&state.durable), free(&clean_image()));
}

#[test]
fn short_aliases_differ() {
    let (_filesystem, top) = root(CrashDisk::leak(clean_image(), usize::MAX), true);
    for name in ["long name one.txt", "long name two.txt", ".hidden"] {
        top.create(name, NodeKind::File).unwrap();
    }
    for name in ["LONGNA~1.TXT", "LONGNA~2.TXT", "HIDDEN~1"] {
        assert!(top.lookup(name).is_ok(), "{name}");
    }
}

#[test]
fn names_fat_cannot_hold_are_refused() {
    let disk = CrashDisk::leak(clean_image(), usize::MAX);
    let (_filesystem, top) = root(disk, true);
    let before = disk.state().cached;
    for name in ["a:b", "what?", "dot.", "space ", &"x".repeat(256), "tab\t"] {
        assert!(matches!(top.create(name, NodeKind::File), Err(FsError::InvalidPath)), "{name:?}");
    }
    assert_eq!(disk.state().cached, before);
    top.create(&"x".repeat(255), NodeKind::File).unwrap();
}

#[test]
fn a_power_cut_while_creating_or_removing_damages_nothing() {
    type Change = fn(&dyn Node) -> Result<(), FsError>;
    let changes: [Change; 6] = [
        // A name whose entries cross into a new cluster of the directory.
        |top| {
            let folder = top.lookup("Sub Folder")?;
            folder.create(&"n".repeat(200), NodeKind::File).map(drop)
        },
        |top| {
            let folder = top.create("new directory", NodeKind::Directory)?;
            folder.create("inside", NodeKind::File)?.write_at(0, &[b'z'; 900]).map(drop)
        },
        // Over deleted entries in two sectors, which do not end the directory.
        |top| {
            let folder = top.lookup("Sub Folder")?;
            folder.create(&"m".repeat(200), NodeKind::File)?;
            folder.remove(&"m".repeat(200))?;
            folder.create(&"p".repeat(200), NodeKind::File).map(drop)
        },
        // A short name, so no flush for long entries comes first.
        |top| top.create("NEWDIR", NodeKind::Directory).map(drop),
        |top| top.lookup("Sub Folder")?.remove("DATA.BIN"),
        // The freed clusters are taken again at once.
        |top| {
            top.lookup("Sub Folder")?.remove("DATA.BIN")?;
            top.create("other", NodeKind::Directory).map(drop)
        },
    ];
    for (number, change) in changes.into_iter().enumerate() {
        for writes in 0..90 {
            let disk = CrashDisk::leak(clean_image(), writes);
            if let Ok(filesystem) = Fat32::mount(disk, Some(clock)) {
                let _ = change(&*filesystem.root());
            }
            for after in disk.state().outcomes() {
                let context = format!("change {number}, {writes} writes");
                std::panic::catch_unwind(|| check_clusters(&after)).unwrap_or_else(|_| panic!("{context}"));
                let mut found = Tree::new();
                tree(&*root(CrashDisk::leak(after, 0), false).1, "", &mut found);
                // A file that is still there is whole.
                if let Some(data) = found.get("/Sub Folder/DATA.BIN") {
                    assert_eq!(data.as_deref(), Some(&original()[..]), "{context}");
                }
                assert!(found.contains_key("/Sub Folder"), "{context}");
                // A long name is there whole or not at all, never as its alias.
                assert!(found.keys().all(|name| !name.contains('~')), "{context}: {found:?}");
            }
        }
    }
}

#[test]
fn files_and_directories_are_renamed_and_moved() {
    let disk = CrashDisk::leak(clean_image(), usize::MAX);
    let (filesystem, top) = root(disk, true);
    let folder = top.lookup("Sub Folder").unwrap();
    let file = folder.lookup("DATA.BIN").unwrap();

    // Only the case changes.
    folder.rename("data.bin", &*folder, "Data.bin").unwrap();
    assert_eq!(folder.entries().unwrap()[0].name, "Data.bin");
    // To a long name elsewhere; the open node follows.
    folder.rename("Data.bin", &*top, "moved to the top.data").unwrap();
    assert!(folder.entries().unwrap().is_empty());
    let found = top.lookup("moved to the top.data").unwrap();
    assert!(std::ptr::addr_eq(Arc::as_ptr(&file), Arc::as_ptr(&found)));
    file.write_at(700, b"more").unwrap();
    assert_eq!(found.len(), 704);

    let other = top.create("OTHER", NodeKind::Directory).unwrap();
    let moving = top.create("MOVING", NodeKind::Directory).unwrap();
    assert_eq!(top.rename("MOVING", &*top, "sub folder"), Err(FsError::AlreadyExists));
    assert_eq!(top.rename("missing", &*top, "x"), Err(FsError::NotFound));
    top.rename("MOVING", &*other, "inner").unwrap();
    moving.create("still here", NodeKind::File).unwrap();
    assert!(other.lookup("inner").unwrap().lookup("still here").is_ok());
    // Back to the root, which `..` records as cluster zero.
    other.rename("inner", &*top, "BACK").unwrap();
    top.rename("BACK", &*other, "inner").unwrap();

    // The test image's own directory has no `..`, so it is refused unchanged.
    let before = disk.state().cached;
    assert_eq!(top.rename("Sub Folder", &*other, "x"), Err(FsError::Corrupt));
    assert_eq!(disk.state().cached, before);
    assert!(filesystem.is_writable());
    filesystem.unmount().unwrap();

    let state = disk.state();
    check_clusters(&state.durable);
    assert_eq!(dot_dot(&state.durable, "OTHER/inner"), first_cluster(&state.durable, "OTHER"));
}

/// The cluster a directory starts at, and the one its `..` names.
fn first_cluster(disk: &[u8], path: &str) -> u32 {
    let mut cluster = 2;
    for name in path.split('/') {
        // Only exact short names, looked for in one cluster.
        let raw = format!("{name:<11}").to_uppercase();
        let at = (0..16).map(|slot| (cluster as usize + 3) * 512 + slot * 32).find(|&at| disk[at..at + 11] == *raw.as_bytes());
        let at = at.or_else(|| {
            // `inner` is stored under an alias with long entries.
            (0..16).map(|slot| (cluster as usize + 3) * 512 + slot * 32).find(|&at| disk[at..at + 6] == *b"INNER~")
        });
        cluster = u32::from(u16::from_le_bytes([disk[at.unwrap() + 26], disk[at.unwrap() + 27]]));
    }
    cluster
}

fn dot_dot(disk: &[u8], path: &str) -> u32 {
    let at = (first_cluster(disk, path) as usize + 3) * 512 + 32;
    assert_eq!(&disk[at..at + 11], b"..         ");
    u32::from(u16::from_le_bytes([disk[at + 26], disk[at + 27]]))
}

#[test]
fn a_power_cut_while_renaming_never_loses_the_file() {
    for writes in 0..60 {
        let disk = CrashDisk::leak(clean_image(), writes);
        if let Ok(filesystem) = Fat32::mount(disk, Some(clock)) {
            let top = filesystem.root();
            if let Ok(folder) = top.lookup("Sub Folder") {
                let _ = folder.rename("DATA.BIN", &*top, &"q".repeat(200));
            }
        }
        for after in disk.state().outcomes() {
            let mut found = Tree::new();
            tree(&*root(CrashDisk::leak(after.clone(), 0), false).1, "", &mut found);
            let names: Vec<_> = found.iter().filter(|(_, data)| data.as_deref() == Some(&original()[..])).collect();
            assert!(!names.is_empty(), "lost after {writes} writes: {found:?}");
            // Under both names only while the volume is marked for a check.
            assert!(names.len() == 1 || is_marked_dirty(&after), "after {writes} writes");
            assert!(found.keys().all(|name| !name.contains('~')), "after {writes} writes: {found:?}");
        }
    }
}

#[test]
fn a_power_cut_while_moving_a_directory_never_loses_it() {
    for writes in 0..80 {
        let disk = CrashDisk::leak(clean_image(), writes);
        if let Ok(filesystem) = Fat32::mount(disk, Some(clock)) {
            let top = filesystem.root();
            let made = || -> Result<(), FsError> {
                let moving = top.create("MOVING", NodeKind::Directory)?;
                moving.create("INSIDE", NodeKind::File)?;
                let other = top.create("OTHER", NodeKind::Directory)?;
                top.rename("MOVING", &*other, "MOVED")
            };
            let _ = made();
        }
        for after in disk.state().outcomes() {
            let mut found = Tree::new();
            tree(&*root(CrashDisk::leak(after.clone(), 0), false).1, "", &mut found);
            let there = ["/MOVING", "/OTHER/MOVED"].iter().filter(|name| found.contains_key(**name)).count();
            // Once the move can have started, it is in one place or the other.
            if found.contains_key("/OTHER") {
                assert!(there >= 1, "lost after {writes} writes: {found:?}");
            }
            assert!(there <= 1 || is_marked_dirty(&after), "after {writes} writes");
        }
    }
}

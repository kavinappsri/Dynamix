use std::sync::Mutex;

use filesystem::block::{BlockDevice, BlockError};
use filesystem::cache::Cache;
use filesystem::partition::{self, Guid, TableError, crc32};
use filesystem::volume::Volumes;

struct RamDisk(Mutex<Vec<u8>>);

impl RamDisk {
    fn leak(data: Vec<u8>) -> &'static RamDisk {
        Box::leak(Box::new(RamDisk(Mutex::new(data))))
    }
}

impl BlockDevice for RamDisk {
    fn block_size(&self) -> usize {
        512
    }

    fn block_count(&self) -> u64 {
        self.0.lock().unwrap().len() as u64 / 512
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(first, buffer.len())?;
        let at = first as usize * 512;
        buffer.copy_from_slice(&self.0.lock().unwrap()[at..at + buffer.len()]);
        Ok(())
    }

    fn write_blocks(&self, first: u64, data: &[u8]) -> Result<(), BlockError> {
        self.check_range(first, data.len())?;
        let at = first as usize * 512;
        self.0.lock().unwrap()[at..at + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

fn put(disk: &mut [u8], at: usize, bytes: &[u8]) {
    disk[at..at + bytes.len()].copy_from_slice(bytes);
}

/// Writes record `slot` of the MBR or EBR in `block`.
fn record(disk: &mut [u8], block: usize, slot: usize, code: u8, first: u32, blocks: u32) {
    let at = block * 512 + 446 + slot * 16;
    disk[at + 4] = code;
    put(disk, at + 8, &first.to_le_bytes());
    put(disk, at + 12, &blocks.to_le_bytes());
    put(disk, block * 512 + 510, &[0x55, 0xaa]);
}

/// A 128-block disk with one GPT partition, at blocks 40 to 79.
fn gpt_disk() -> Vec<u8> {
    let mut disk = vec![0; 128 * 512];
    record(&mut disk, 0, 0, 0xee, 1, 127);

    let mut table = vec![0; 4 * 128];
    put(&mut table, 0, &Guid::DYNAMIX.0);
    put(&mut table, 16, &[7; 16]);
    put(&mut table, 32, &40u64.to_le_bytes());
    put(&mut table, 40, &79u64.to_le_bytes());
    put(&mut table, 56, &[b'o', 0, b's', 0]);

    for (at, entries) in [(1u64, 2u64), (127, 126)] {
        let mut header = vec![0; 92];
        put(&mut header, 0, b"EFI PART");
        put(&mut header, 12, &92u32.to_le_bytes());
        put(&mut header, 24, &at.to_le_bytes());
        put(&mut header, 72, &entries.to_le_bytes());
        put(&mut header, 80, &4u32.to_le_bytes());
        put(&mut header, 84, &128u32.to_le_bytes());
        put(&mut header, 88, &crc32(&table).to_le_bytes());
        let checksum = crc32(&header);
        put(&mut header, 16, &checksum.to_le_bytes());
        put(&mut disk, at as usize * 512, &header);
        put(&mut disk, entries as usize * 512, &table);
    }
    disk
}

#[test]
fn crc32_matches_the_standard() {
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
}

#[test]
fn guids_print_in_the_written_form() {
    assert_eq!(Guid::EFI_SYSTEM.to_string(), "c12a7328-f81f-11d2-ba4b-00a0c93ec93b");
}

#[test]
fn gpt_partitions_are_bounded_volumes() {
    let volumes = Volumes::new();
    volumes.add_disk(0, RamDisk::leak(gpt_disk())).unwrap();
    assert!(volumes.find("disk0").unwrap().is_partitioned);
    let volume = volumes.find("disk0p1").unwrap();
    assert_eq!(volume.partition.as_ref().unwrap().describe(), "Dynamix");
    assert_eq!(volume.device.block_count(), 40);
    assert_eq!(volume.device.write_blocks(40, &[0; 512]), Err(BlockError::OutOfRange));
    let id = volume.id.clone().unwrap();
    assert_eq!(volumes.find(&id.to_uppercase()).unwrap().name, "disk0p1");

    // A clone makes the identifier ambiguous.
    volumes.add_disk(1, RamDisk::leak(gpt_disk())).unwrap();
    assert!(volumes.find(&id).is_none());
}

#[test]
fn a_damaged_gpt_header_falls_back_to_the_backup() {
    let mut disk = gpt_disk();
    disk[512 + 40] ^= 1;
    assert_eq!(partition::scan(RamDisk::leak(disk.clone())).unwrap().len(), 1);
    disk[127 * 512 + 40] ^= 1;
    assert_eq!(partition::scan(RamDisk::leak(disk)), Err(TableError::Corrupt));
}

#[test]
fn mbr_logical_partitions_are_found_and_loops_end() {
    let mut disk = vec![0; 128 * 512];
    record(&mut disk, 0, 0, 0x0c, 2, 8);
    record(&mut disk, 0, 1, 0x05, 20, 100);
    record(&mut disk, 20, 0, 0x83, 1, 9);
    record(&mut disk, 20, 1, 0x05, 10, 20);
    record(&mut disk, 30, 0, 0x83, 1, 9);
    record(&mut disk, 30, 1, 0x05, 10, 20);
    // Larger than the disk, so ignored.
    record(&mut disk, 0, 2, 0x83, 100, 1000);
    let found = partition::scan(RamDisk::leak(disk)).unwrap();
    let places: Vec<_> = found.iter().map(|entry| (entry.number, entry.first)).collect();
    assert_eq!(places, [(1, 2), (5, 21), (6, 31)]);
}

#[test]
fn a_filesystem_over_the_whole_disk_is_not_a_partition_table() {
    let mut disk = vec![0; 128 * 512];
    record(&mut disk, 0, 0, 0x0c, 2, 8);
    put(&mut disk, 0, &[0xeb, 0x58, 0x90]);
    put(&mut disk, 11, &512u16.to_le_bytes());
    disk[13] = 1;
    disk[14] = 32;
    disk[16] = 2;
    disk[36] = 1;
    put(&mut disk, 67, &0x1234_abcdu32.to_le_bytes());
    let volumes = Volumes::new();
    volumes.add_disk(0, RamDisk::leak(disk)).unwrap();
    assert_eq!(volumes.all().len(), 1);
    assert_eq!(volumes.find("1234-ABCD").unwrap().format.unwrap().to_string(), "fat32");
}

#[test]
fn blank_disks_have_no_partitions() {
    assert_eq!(partition::scan(RamDisk::leak(vec![0; 4096])), Ok(Vec::new()));
}

#[test]
fn the_cache_reads_and_writes_across_blocks() {
    let disk = RamDisk::leak((0..8 * 512).map(|i| i as u8).collect());
    // Two slots, so that the reads below also evict.
    let cache = Cache::new(disk, 2);
    cache.write(500, &[9; 1100]).unwrap();
    let mut read = [0; 1102];
    cache.read(499, &mut read).unwrap();
    assert_eq!(read[0], 499u16 as u8);
    assert!(read[1..1101].iter().all(|&byte| byte == 9));
    assert_eq!(read[1101], 1600u16 as u8);
    assert_eq!(disk.0.lock().unwrap()[1599], 9);
    assert_eq!(cache.read(8 * 512 - 1, &mut [0; 2]), Err(BlockError::OutOfRange));
}

#[test]
fn whole_block_writes_replace_cached_blocks() {
    let disk = RamDisk::leak(vec![1; 8 * 512]);
    let cache = Cache::new(disk, 4);
    let mut read = [0; 512];
    cache.read(512, &mut read).unwrap();
    // A part block, two whole ones and another part.
    cache.write(100, &[2; 3 * 512 - 100 + 7]).unwrap();
    cache.read(512, &mut read).unwrap();
    assert_eq!(read, [2; 512]);
    let disk = disk.0.lock().unwrap();
    assert!(disk[..100].iter().all(|&byte| byte == 1));
    assert!(disk[100..3 * 512 + 7].iter().all(|&byte| byte == 2));
    assert!(disk[3 * 512 + 7..].iter().all(|&byte| byte == 1));
}

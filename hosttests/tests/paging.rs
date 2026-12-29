//! Host tests for the page-table walker and the three entry formats.
//!
//! The walker is `dx-base`'s; the formats are `dx-arch`'s own source files.

use std::collections::HashMap;

use dynamix_hosttests::paging::aarch64::Aarch64;
use dynamix_hosttests::paging::armv7::Armv7;
use dynamix_hosttests::paging::x86_64::X86_64;
use dx_base::mem::window::Window;
use dx_base::mem::paging::{AddressSpace, Attributes, Format, MapError, MemoryType, PAGE_SIZE, Protection, Tables};

const MIB: u64 = 1 << 20;

const NORMAL: Attributes = Attributes::new(MemoryType::Normal, Protection::READ_WRITE_EXECUTE);
const DEVICE: Attributes = Attributes::new(MemoryType::Device, Protection::READ_WRITE);
const NC: Attributes = Attributes::new(MemoryType::NormalNc, Protection::READ_WRITE);

/// Table memory as a map, with a limit on how many tables may be handed out.
struct Fake {
    entries: HashMap<(u64, usize), u64>,
    next: u64,
    allocated: usize,
    limit: usize,
}

impl Fake {
    fn new() -> Self {
        Self { entries: HashMap::new(), next: 0x10_0000, allocated: 0, limit: usize::MAX }
    }
}

impl Tables for Fake {
    fn read(&self, table: u64, index: usize) -> u64 {
        self.entries.get(&(table, index)).copied().unwrap_or(0)
    }

    fn write(&mut self, table: u64, index: usize, raw: u64) {
        self.entries.insert((table, index), raw);
    }

    fn alloc(&mut self, bytes: usize) -> Option<u64> {
        if self.allocated == self.limit {
            return None;
        }
        self.allocated += 1;
        let table = self.next.next_multiple_of(bytes as u64);
        self.next = table + bytes as u64;
        Some(table)
    }
}

const ROOT: u64 = 0x4000;

/// An upper-half address for each format, where the kernel maps things.
const AARCH64_BASE: u64 = 0xFFFF_8000_0000_0000;

/// Size of the smallest block above a page.
fn block<F: Format>() -> u64 {
    F::LEVELS[F::LEVELS.len() - 2].span()
}

fn maps_blocks_and_pages<F: Format>(format: F) {
    let mut tables = Fake::new();
    let mut space = AddressSpace::new(&format, &mut tables, ROOT);
    let base = 64 * MIB;
    let block = block::<F>();
    space.map(base, base, block + PAGE_SIZE, NORMAL).unwrap();

    assert_eq!(space.translate(base + 123).unwrap().span, block);
    assert_eq!(space.translate(base + block).unwrap().span, PAGE_SIZE);
    assert_eq!(space.translate(base + block + 7).unwrap().phys, base + block + 7);
    assert_eq!(space.translate(base + block + PAGE_SIZE), None);
}

fn remapping_is_idempotent_and_conflicts_are_reported<F: Format>(format: F) {
    let mut tables = Fake::new();
    let mut space = AddressSpace::new(&format, &mut tables, ROOT);
    space.map(0, 0, 4 * MIB, NORMAL).unwrap();

    space.map(PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, NORMAL).unwrap();
    assert_eq!(space.map(PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, DEVICE), Err(MapError::Conflict));
    assert_eq!(space.map(PAGE_SIZE, 2 * PAGE_SIZE, PAGE_SIZE, NORMAL), Err(MapError::Conflict));
}

/// The leak this walker replaced: protecting a page that already had the
/// wanted attributes split its block and used up a table.
fn protect_without_a_change_allocates_nothing<F: Format>(format: F) {
    let mut tables = Fake::new();
    let mut space = AddressSpace::new(&format, &mut tables, ROOT);
    space.map(0, 0, 64 * MIB, NORMAL).unwrap();
    let before = tables.allocated;

    let mut space = AddressSpace::new(&format, &mut tables, ROOT);
    for page in (0..64 * MIB).step_by(block::<F>() as usize) {
        assert_eq!(space.protect(page, PAGE_SIZE, NORMAL), Ok(false));
    }
    assert_eq!(tables.allocated, before);
}

fn protect_splits_and_keeps_the_neighbours<F: Format>(format: F) {
    let mut tables = Fake::new();
    let mut space = AddressSpace::new(&format, &mut tables, ROOT);
    let block = block::<F>();
    space.map(0, 0, 2 * block, NORMAL).unwrap();

    assert_eq!(space.protect(PAGE_SIZE, PAGE_SIZE, NC), Ok(true));
    let nc = format.canonical(NC);
    let normal = format.canonical(NORMAL);
    assert_eq!(space.translate(PAGE_SIZE).unwrap().attributes, nc);
    for neighbour in [0, 2 * PAGE_SIZE, block - PAGE_SIZE, block] {
        let translation = space.translate(neighbour).unwrap();
        assert_eq!((translation.phys, translation.attributes), (neighbour, normal));
    }
}

fn unmap_removes_exactly_the_range<F: Format>(format: F) {
    let mut tables = Fake::new();
    let mut space = AddressSpace::new(&format, &mut tables, ROOT);
    let block = block::<F>();
    space.map(0, 0, block, NORMAL).unwrap();

    space.unmap(PAGE_SIZE, PAGE_SIZE).unwrap();
    assert_eq!(space.translate(PAGE_SIZE), None);
    assert!(space.translate(0).is_some() && space.translate(2 * PAGE_SIZE).is_some());

    // A range with a hole is refused without touching the rest.
    assert_eq!(space.unmap(0, 3 * PAGE_SIZE), Err(MapError::NotMapped));
    assert!(space.translate(0).is_some());

    space.map(PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, DEVICE).unwrap();
}

fn running_out_of_tables_is_an_error<F: Format>(format: F) {
    let mut tables = Fake::new();
    tables.limit = 0;
    let mut space = AddressSpace::new(&format, &mut tables, ROOT);
    assert_eq!(space.map(0, 0, PAGE_SIZE, NORMAL), Err(MapError::OutOfTables));
}

fn every_attribute_survives_encoding<F: Format>(format: F) {
    for memory in [MemoryType::Normal, MemoryType::NormalNc, MemoryType::Device] {
        for bits in 0..8 {
            let protection = Protection { write: bits & 1 != 0, execute: bits & 2 != 0, user: bits & 4 != 0 };
            let attributes = Attributes::new(memory, protection);
            assert_eq!(format.canonical(attributes), attributes);
        }
    }
}

macro_rules! suite {
    ($name:ident, $format:expr) => {
        mod $name {
            use super::*;

            #[test]
            fn blocks_and_pages() {
                maps_blocks_and_pages($format);
            }
            #[test]
            fn idempotence_and_conflicts() {
                remapping_is_idempotent_and_conflicts_are_reported($format);
            }
            #[test]
            fn no_change_no_tables() {
                protect_without_a_change_allocates_nothing($format);
            }
            #[test]
            fn split() {
                protect_splits_and_keeps_the_neighbours($format);
            }
            #[test]
            fn unmap() {
                unmap_removes_exactly_the_range($format);
            }
            #[test]
            fn out_of_tables() {
                running_out_of_tables_is_an_error($format);
            }
            #[test]
            fn attributes_round_trip() {
                every_attribute_survives_encoding($format);
            }
        }
    };
}

suite!(aarch64, Aarch64);
suite!(armv7, Armv7);
suite!(x86_64, X86_64 { write_combining: true, no_execute: true });

#[test]
fn addresses_the_format_cannot_express_are_refused() {
    let mut tables = Fake::new();
    let mut space = AddressSpace::new(&Armv7, &mut tables, ROOT);
    assert_eq!(space.map(1 << 32, 0, PAGE_SIZE, DEVICE), Err(MapError::OutOfRange));
    // The hole between the two halves.
    let mut space = AddressSpace::new(&Aarch64, &mut tables, ROOT);
    assert_eq!(space.map(1 << 48, 0, PAGE_SIZE, DEVICE), Err(MapError::OutOfRange));
    let mut space = AddressSpace::new(&X86_64 { write_combining: true, no_execute: true }, &mut tables, ROOT);
    assert_eq!(space.map(1 << 47, 0, PAGE_SIZE, DEVICE), Err(MapError::OutOfRange));
}

/// The walker indexes correctly with the upper address bits set.
#[test]
fn upper_half_addresses_translate() {
    let mut tables = Fake::new();
    let mut space = AddressSpace::new(&Aarch64, &mut tables, ROOT);
    space.map(AARCH64_BASE, 64 * MIB, PAGE_SIZE, NORMAL).unwrap();
    assert_eq!(space.translate(AARCH64_BASE + 5).unwrap().phys, 64 * MIB + 5);
    assert_eq!(space.translate(0), None);
}

/// The descriptors `boot.s` writes must read back as what the kernel asks for.
#[test]
fn boot_descriptors_match_kernel_normal_memory() {
    use dx_base::mem::paging::Entry;
    let expected = |phys| Entry::Leaf(phys, NORMAL);
    assert_eq!(Aarch64.decode(0x4020_0000 | 0x701, 2), expected(0x4020_0000));
    assert_eq!(Armv7.decode(0x4000_0000 | 0x0001_140E, 0), expected(0x4000_0000));
    assert_eq!(Armv7.decode(0x4000_1000 | 0x45E, 1), expected(0x4000_1000));
}

#[test]
fn x86_without_pat_reads_write_combining_back_as_device() {
    let format = X86_64 { write_combining: false, no_execute: false };
    assert_eq!(format.canonical(NC).memory, MemoryType::Device);
    assert!(format.canonical(NC).protection.execute);
}

#[test]
fn window_reuses_covered_ranges_and_separates_the_rest() {
    let mut window = Window::<4>::new(0x1000_0000, 0x2000_0000);
    let first = window.reserve(0x9000_0000, 2 * PAGE_SIZE, DEVICE).unwrap();
    assert_eq!(window.acquire(0x9000_1000, PAGE_SIZE, DEVICE), Some(first + PAGE_SIZE));
    assert_eq!(window.acquire(0x9000_0000, PAGE_SIZE, NC), None);
    assert_eq!(window.acquire(0x9000_1000, 2 * PAGE_SIZE, DEVICE), None);

    // An unmapped page lies between neighbours.
    let second = window.reserve(0xA000_0000, PAGE_SIZE, DEVICE).unwrap();
    assert_eq!(second, first + 3 * PAGE_SIZE);

    window.retire(first, PAGE_SIZE);
    window.free(first, 2 * PAGE_SIZE);
    assert_eq!(window.acquire(0x9000_0000, PAGE_SIZE, DEVICE), None);
}

#[test]
fn window_aligns_large_ranges_for_blocks_and_has_limits() {
    let mut window = Window::<2>::new(0x1000_1000, 0x1100_0000);
    let large = window.reserve(0x9030_0000, 4 * MIB, DEVICE).unwrap();
    assert_eq!(large % (2 * MIB), 0x9030_0000 % (2 * MIB));
    assert_eq!(window.reserve(0, 64 * MIB, DEVICE), None, "past the end");
    window.reserve(0, PAGE_SIZE, DEVICE).unwrap();
    assert_eq!(window.reserve(PAGE_SIZE, PAGE_SIZE, DEVICE), None, "out of slots");
}

#[test]
fn window_region_lasts_until_its_last_user_and_is_then_reused() {
    let mut window = Window::<4>::new(0x1000_0000, 0x1100_0000);
    let virt = window.reserve(0x9000_0000, 2 * PAGE_SIZE, DEVICE).unwrap();
    assert_eq!(window.acquire(0x9000_1000, PAGE_SIZE, DEVICE), Some(virt + PAGE_SIZE));

    assert_eq!(window.release(virt + PAGE_SIZE, PAGE_SIZE), Ok(None));
    assert_eq!(window.release(virt, 2 * PAGE_SIZE), Ok(Some((virt, 2 * PAGE_SIZE))));
    assert_eq!(window.release(virt, PAGE_SIZE), Err(()));

    // Not found, and not handed out again, until it has been freed.
    assert_eq!(window.acquire(0x9000_0000, PAGE_SIZE, DEVICE), None);
    let other = window.reserve(0xA000_0000, PAGE_SIZE, DEVICE).unwrap();
    assert!(other >= virt + 3 * PAGE_SIZE);
    window.free(virt, 2 * PAGE_SIZE);
    assert_eq!(window.reserve(0xB000_0000, PAGE_SIZE, DEVICE), Some(virt));
}

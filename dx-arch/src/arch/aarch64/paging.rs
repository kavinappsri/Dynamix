//! VMSAv8-64 descriptors, 4 KiB granule, 48-bit addresses.

use dx_base::mem::paging::{Attributes, Entry, Format, Level, MemoryType, Protection};

const VALID: u64 = 1 << 0;
/// A table at levels 0 to 2, a page at level 3. Clear for blocks.
const TABLE_OR_PAGE: u64 = 1 << 1;
/// `AttrIndx` into the `MAIR_EL1` value that `boot.s` programs.
const ATTR_NORMAL: u64 = 0 << 2;
const ATTR_DEVICE: u64 = 1 << 2;
const ATTR_NORMAL_NC: u64 = 2 << 2;
const ATTR_INDEX: u64 = 0b111 << 2;
const AP_USER: u64 = 1 << 6;
const AP_READ_ONLY: u64 = 1 << 7;
const INNER_SHAREABLE: u64 = 0b11 << 8;
const ACCESSED: u64 = 1 << 10;
const NOT_GLOBAL: u64 = 1 << 11;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;
const ADDRESS: u64 = 0x0000_FFFF_FFFF_F000;

/// Either `TTBR0_EL1` (the lower half) or `TTBR1_EL1` (the upper).
pub struct Aarch64;

impl Format for Aarch64 {
    const LEVELS: &'static [Level] = &[
        Level::new(39, 9, false),
        Level::new(30, 9, false),
        Level::new(21, 9, true),
        Level::new(12, 9, true),
    ];
    const ENTRY_BYTES: usize = 8;

    fn covers(&self, start: u64, last: u64) -> bool {
        last < 1 << 48 || start >= 0xFFFF_0000_0000_0000
    }

    fn decode(&self, raw: u64, level: usize) -> Entry {
        let last = level == Self::LEVELS.len() - 1;
        let table_or_page = raw & TABLE_OR_PAGE != 0;
        if raw & VALID == 0 || ((last || level == 0) && !table_or_page) {
            return Entry::Empty;
        }
        if !last && table_or_page {
            return Entry::Table(raw & ADDRESS);
        }
        let memory = match raw & ATTR_INDEX {
            ATTR_NORMAL => MemoryType::Normal,
            ATTR_NORMAL_NC => MemoryType::NormalNc,
            _ => MemoryType::Device,
        };
        let user = raw & AP_USER != 0;
        let never = if user { UXN } else { PXN };
        let protection = Protection {
            write: raw & AP_READ_ONLY == 0,
            execute: raw & never == 0,
            user,
        };
        Entry::Leaf(raw & ADDRESS & !(Self::LEVELS[level].span() - 1), Attributes::new(memory, protection))
    }

    fn table(&self, phys: u64) -> u64 {
        phys | VALID | TABLE_OR_PAGE
    }

    fn leaf(&self, phys: u64, attributes: Attributes, level: usize) -> u64 {
        let mut raw = phys | VALID | ACCESSED;
        if level == Self::LEVELS.len() - 1 {
            raw |= TABLE_OR_PAGE;
        }
        raw |= match attributes.memory {
            MemoryType::Normal => ATTR_NORMAL | INNER_SHAREABLE,
            MemoryType::NormalNc => ATTR_NORMAL_NC | INNER_SHAREABLE,
            MemoryType::Device => ATTR_DEVICE,
        };
        let Protection { write, execute, user } = attributes.protection;
        if !write {
            raw |= AP_READ_ONLY;
        }
        if user {
            raw |= AP_USER | NOT_GLOBAL | PXN;
            if !execute {
                raw |= UXN;
            }
        } else {
            raw |= UXN;
            if !execute {
                raw |= PXN;
            }
        }
        raw
    }
}

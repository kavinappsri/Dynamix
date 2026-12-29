//! Four-level x86_64 paging.

use dx_base::mem::paging::{Attributes, Entry, Format, Level, MemoryType, Protection};

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
/// In a PDPT or PD entry: maps a large page. In a PT entry the same bit is PAT.
const HUGE: u64 = 1 << 7;
const PAT_4K: u64 = 1 << 7;
const PAT_LARGE: u64 = 1 << 12;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

pub struct X86_64 {
    /// Whether PAT entry 4 has been made write-combining.
    pub write_combining: bool,
    /// Whether `EFER.NXE` is set
    pub no_execute: bool,
}

impl Format for X86_64 {
    const LEVELS: &'static [Level] = &[
        Level::new(39, 9, false),
        Level::new(30, 9, false),
        Level::new(21, 9, true),
        Level::new(12, 9, true),
    ];
    const ENTRY_BYTES: usize = 8;

    fn covers(&self, start: u64, last: u64) -> bool {
        last < 1 << 47 || start >= 0xFFFF_8000_0000_0000
    }

    fn decode(&self, raw: u64, level: usize) -> Entry {
        if raw & PRESENT == 0 {
            return Entry::Empty;
        }
        let last = level == Self::LEVELS.len() - 1;
        if !last && raw & HUGE == 0 {
            return Entry::Table(raw & ADDRESS);
        }
        let pat = if last { PAT_4K } else { PAT_LARGE };
        let memory = if raw & (WRITE_THROUGH | CACHE_DISABLE) != 0 {
            MemoryType::Device
        } else if raw & pat != 0 {
            MemoryType::NormalNc
        } else {
            MemoryType::Normal
        };
        let protection = Protection {
            write: raw & WRITABLE != 0,
            execute: raw & NO_EXECUTE == 0,
            user: raw & USER != 0,
        };
        Entry::Leaf(raw & ADDRESS & !(Self::LEVELS[level].span() - 1), Attributes::new(memory, protection))
    }

    fn table(&self, phys: u64) -> u64 {
        // Permissive: the leaf alone decides what is allowed.
        phys | PRESENT | WRITABLE | USER
    }

    fn leaf(&self, phys: u64, attributes: Attributes, level: usize) -> u64 {
        let last = level == Self::LEVELS.len() - 1;
        let mut raw = phys | PRESENT;
        if !last {
            raw |= HUGE;
        }
        raw |= match attributes.memory {
            MemoryType::Normal => 0,
            MemoryType::NormalNc if self.write_combining => {
                if last { PAT_4K } else { PAT_LARGE }
            }
            MemoryType::NormalNc | MemoryType::Device => WRITE_THROUGH | CACHE_DISABLE,
        };
        let Protection { write, execute, user } = attributes.protection;
        if write {
            raw |= WRITABLE;
        }
        if user {
            raw |= USER;
        }
        if !execute && self.no_execute {
            raw |= NO_EXECUTE;
        }
        raw
    }
}

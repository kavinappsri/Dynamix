//! VMSAv7 short descriptors, with `SCTLR.TRE` and `SCTLR.AFE` clear.

use dx_base::mem::paging::{Attributes, Entry, Format, Level, MemoryType, Protection};

const L1_TABLE: u64 = 0b01;
const L1_SECTION: u64 = 0b10;
const L2_SMALL_PAGE: u64 = 0b10;
const BUFFERABLE: u64 = 1 << 2;
const CACHEABLE: u64 = 1 << 3;

struct Layout {
    address: u64,
    tex: u32,
    /// `AP[1:0]`
    ap: u32,
    ap2: u32,
    shareable: u32,
    not_global: u32,
    execute_never: u32,
}

const SECTION: Layout = Layout {
    address: 0xFFF0_0000,
    tex: 12,
    ap: 10,
    ap2: 15,
    shareable: 16,
    not_global: 17,
    execute_never: 4,
};

const PAGE: Layout = Layout {
    address: 0xFFFF_F000,
    tex: 6,
    ap: 4,
    ap2: 9,
    shareable: 10,
    not_global: 11,
    execute_never: 0,
};

/// With `TTBCR.N = 1`, `TTBR0` translates the lower 2 GiB and `TTBR1` the
/// upper, both through a 4096-entry first level.
pub struct Armv7;

impl Format for Armv7 {
    const LEVELS: &'static [Level] = &[Level::new(20, 12, true), Level::new(12, 8, true)];
    const ENTRY_BYTES: usize = 4;

    fn covers(&self, _start: u64, last: u64) -> bool {
        last < 1 << 32
    }

    fn decode(&self, raw: u64, level: usize) -> Entry {
        let layout = match level {
            0 if raw & 0b11 == L1_TABLE => return Entry::Table(raw & 0xFFFF_FC00),
            0 if raw & L1_SECTION != 0 => &SECTION,
            1 if raw & L2_SMALL_PAGE != 0 => &PAGE,
            _ => return Entry::Empty,
        };
        let bit = |n: u32| raw & (1 << n) != 0;
        let tex = (raw >> layout.tex) & 0b111;
        let memory = match (tex, raw & CACHEABLE != 0, raw & BUFFERABLE != 0) {
            (0b001, true, true) => MemoryType::Normal,
            (0b001, false, false) => MemoryType::NormalNc,
            _ => MemoryType::Device,
        };
        let protection = Protection {
            write: !bit(layout.ap2),
            execute: !bit(layout.execute_never),
            user: bit(layout.ap + 1),
        };
        Entry::Leaf(raw & layout.address, Attributes::new(memory, protection))
    }

    fn table(&self, phys: u64) -> u64 {
        phys | L1_TABLE
    }

    fn leaf(&self, phys: u64, attributes: Attributes, level: usize) -> u64 {
        let (layout, kind) = if level == 0 { (&SECTION, L1_SECTION) } else { (&PAGE, L2_SMALL_PAGE) };
        let mut raw = phys | kind;
        raw |= match attributes.memory {
            MemoryType::Normal => (1 << layout.tex) | CACHEABLE | BUFFERABLE | (1 << layout.shareable),
            MemoryType::NormalNc => (1 << layout.tex) | (1 << layout.shareable),
            // Strongly ordered.
            MemoryType::Device => 0,
        };
        let Protection { write, execute, user } = attributes.protection;
        // AP[0] is always set; AP[1] adds user access, AP[2] removes writes.
        raw |= 1 << layout.ap;
        if user {
            raw |= (1 << (layout.ap + 1)) | (1 << layout.not_global);
        }
        if !write {
            raw |= 1 << layout.ap2;
        }
        if !execute {
            raw |= 1 << layout.execute_never;
        }
        raw
    }
}

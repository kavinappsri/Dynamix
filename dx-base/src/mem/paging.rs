//! Architecture-neutral page tables.

use crate::mem::mmu_error::MmuError;

/// The smallest page, on every supported architecture.
pub const PAGE_SIZE: u64 = 4096;

/// How accesses to a mapping behave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryType {
    /// Write-back cacheable RAM.
    Normal,
    /// RAM-like memory that bypasses the cache, such as a framebuffer.
    NormalNc,
    /// Device registers.
    Device,
}

/// What a mapping permits. Reading is always allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Protection {
    pub write: bool,
    pub execute: bool,
    /// Accessible from user mode. For a user mapping, `execute` applies to
    /// user mode only.
    pub user: bool,
}

impl Protection {
    pub const READ: Self = Self { write: false, execute: false, user: false };
    pub const READ_WRITE: Self = Self { write: true, execute: false, user: false };
    pub const READ_EXECUTE: Self = Self { write: false, execute: true, user: false };
    pub const READ_WRITE_EXECUTE: Self = Self { write: true, execute: true, user: false };

    /// The same accesses, from user mode.
    pub const fn for_user(self) -> Self {
        Self { user: true, ..self }
    }
}

/// Everything about a mapping except where it points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attributes {
    pub memory: MemoryType,
    pub protection: Protection,
}

impl Attributes {
    pub const fn new(memory: MemoryType, protection: Protection) -> Self {
        Self { memory, protection }
    }
}

/// A decoded table entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Empty,
    /// Physical address of the next-level table.
    Table(u64),
    /// Physical address of the mapped page or block.
    Leaf(u64, Attributes),
}

/// The shape of one level of the tree.
#[derive(Clone, Copy, Debug)]
pub struct Level {
    /// Lowest virtual address bit that indexes this level.
    pub shift: u32,
    /// Number of virtual address bits that index this level.
    pub index_bits: u32,
    /// Whether new pages or blocks may be created here.
    pub leaf: bool,
}

impl Level {
    pub const fn new(shift: u32, index_bits: u32, leaf: bool) -> Self {
        Self { shift, index_bits, leaf }
    }

    /// Bytes covered by one entry.
    pub const fn span(self) -> u64 {
        1 << self.shift
    }

    pub const fn entries(self) -> usize {
        1 << self.index_bits
    }

    fn index(self, va: u64) -> usize {
        (va >> self.shift) as usize & (self.entries() - 1)
    }
}

/// How an architecture encodes its page tables.
pub trait Format {
    /// Root level first. The last level must allow leaves.
    const LEVELS: &'static [Level];
    /// Size of one entry.
    const ENTRY_BYTES: usize;

    /// Whether this root can translate every address in `[start, last]`.
    fn covers(&self, start: u64, last: u64) -> bool;
    fn decode(&self, raw: u64, level: usize) -> Entry;
    /// An entry pointing at the table at `phys`.
    fn table(&self, phys: u64) -> u64;
    /// An entry mapping a page or block at `level`.
    fn leaf(&self, phys: u64, attributes: Attributes, level: usize) -> u64;

    /// `attributes` as the hardware can actually express them: what decoding
    /// a freshly encoded entry gives back.
    fn canonical(&self, attributes: Attributes) -> Attributes {
        let last = Self::LEVELS.len() - 1;
        match self.decode(self.leaf(0, attributes, last), last) {
            Entry::Leaf(_, canonical) => canonical,
            _ => attributes,
        }
    }
}

/// The memory holding the tables. Tables are named by physical address.
pub trait Tables {
    fn read(&self, table: u64, index: usize) -> u64;
    fn write(&mut self, table: u64, index: usize, raw: u64);
    /// A zeroed table of `bytes` bytes, aligned to its size.
    fn alloc(&mut self, bytes: usize) -> Option<u64>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    OutOfTables,
    Misaligned,
    /// The root cannot translate the range.
    OutOfRange,
    /// Already mapped elsewhere or with different attributes.
    Conflict,
    NotMapped,
}

impl From<MapError> for MmuError {
    fn from(error: MapError) -> Self {
        match error {
            MapError::OutOfTables => MmuError::OutOfTableSpace,
            MapError::Misaligned | MapError::OutOfRange => MmuError::InvalidRange,
            MapError::Conflict => MmuError::TypeConflict,
            MapError::NotMapped => MmuError::NotMapped,
        }
    }
}

/// Where one virtual address leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Translation {
    pub phys: u64,
    pub attributes: Attributes,
    /// Size of the page or block that maps the address.
    pub span: u64,
}

/// One tree of page tables.
pub struct AddressSpace<'a, F, T> {
    format: &'a F,
    tables: &'a mut T,
    root: u64,
}

impl<'a, F: Format, T: Tables> AddressSpace<'a, F, T> {
    /// `root` is the physical address of a root table that `tables` can access.
    pub fn new(format: &'a F, tables: &'a mut T, root: u64) -> Self {
        Self { format, tables, root }
    }

    /// Maps `[va, va + len)` to `[pa, pa + len)`, using the largest blocks
    /// that fit.
    ///
    /// Parts already mapped to the same place with the same attributes are left
    /// alone; anything else in the way is a [`MapError::Conflict`]. On error,
    /// pages before the failing one stay mapped.
    pub fn map(&mut self, va: u64, pa: u64, len: u64, attributes: Attributes) -> Result<(), MapError> {
        let end = self.check(va, len)?;
        if !pa.is_multiple_of(PAGE_SIZE) {
            return Err(MapError::Misaligned);
        }
        let wanted = self.format.canonical(attributes);

        let mut va_now = va;
        while va_now < end {
            let pa_now = pa + (va_now - va);
            let mut table = self.root;
            let mut depth = 0;
            va_now += loop {
                let level = F::LEVELS[depth];
                let index = level.index(va_now);
                let offset = va_now & (level.span() - 1);
                match self.format.decode(self.tables.read(table, index), depth) {
                    Entry::Table(next) => {
                        table = next;
                        depth += 1;
                    }
                    Entry::Leaf(base, current) => {
                        if current != wanted || base + offset != pa_now {
                            return Err(MapError::Conflict);
                        }
                        break level.span() - offset;
                    }
                    Entry::Empty => {
                        let fits = level.leaf
                            && offset == 0
                            && pa_now.is_multiple_of(level.span())
                            && end - va_now >= level.span();
                        if fits {
                            let raw = self.format.leaf(pa_now, attributes, depth);
                            self.tables.write(table, index, raw);
                            break level.span();
                        }
                        let child = self.alloc_table(depth + 1)?;
                        self.tables.write(table, index, self.format.table(child));
                        table = child;
                        depth += 1;
                    }
                }
            };
        }
        Ok(())
    }

    /// Changes the attributes of a mapped range, splitting blocks only where
    /// the range ends inside one. Returns whether any entry changed.
    pub fn protect(&mut self, va: u64, len: u64, attributes: Attributes) -> Result<bool, MapError> {
        self.update(va, len, Some(attributes))
    }

    /// Removes the mappings of a range, which must be fully mapped.
    ///
    /// TODO: tables that become empty are kept, and reused only for pages.
    pub fn unmap(&mut self, va: u64, len: u64) -> Result<(), MapError> {
        self.update(va, len, None).map(|_| ())
    }

    /// Looks up the mapping of `va`.
    pub fn translate(&self, va: u64) -> Option<Translation> {
        if !self.format.covers(va, va) {
            return None;
        }
        let mut table = self.root;
        for (depth, level) in F::LEVELS.iter().enumerate() {
            match self.format.decode(self.tables.read(table, level.index(va)), depth) {
                Entry::Empty => return None,
                Entry::Table(next) => table = next,
                Entry::Leaf(base, attributes) => {
                    let offset = va & (level.span() - 1);
                    return Some(Translation { phys: base + offset, attributes, span: level.span() });
                }
            }
        }
        None
    }

    /// Rewrites every leaf in the range to `attributes`, or removes it.
    fn update(&mut self, va: u64, len: u64, attributes: Option<Attributes>) -> Result<bool, MapError> {
        let end = self.check(va, len)?;

        // Nothing is changed unless the whole range is mapped.
        let mut at = va;
        while at < end {
            let span = self.translate(at).ok_or(MapError::NotMapped)?.span;
            at = (at & !(span - 1)) + span;
        }

        let wanted = attributes.map(|attributes| self.format.canonical(attributes));
        let mut changed = false;
        let mut at = va;
        while at < end {
            let mut table = self.root;
            let mut depth = 0;
            at += loop {
                let level = F::LEVELS[depth];
                let index = level.index(at);
                let offset = at & (level.span() - 1);
                match self.format.decode(self.tables.read(table, index), depth) {
                    Entry::Empty => return Err(MapError::NotMapped),
                    Entry::Table(next) => {
                        table = next;
                        depth += 1;
                    }
                    Entry::Leaf(base, current) => {
                        // Already right: a block is not split for nothing.
                        if wanted == Some(current) {
                            break level.span() - offset;
                        }
                        if offset == 0 && end - at >= level.span() {
                            let raw = attributes.map_or(0, |a| self.format.leaf(base, a, depth));
                            self.tables.write(table, index, raw);
                            changed = true;
                            break level.span();
                        }
                        table = self.split(table, index, depth, base, current)?;
                        depth += 1;
                        changed = true;
                    }
                }
            };
        }
        Ok(changed)
    }

    /// Replaces the block at `table[index]` with a table of smaller leaves
    /// that map the same memory, and returns that table.
    fn split(&mut self, table: u64, index: usize, depth: usize, base: u64, attributes: Attributes) -> Result<u64, MapError> {
        let child = self.alloc_table(depth + 1)?;
        let level = F::LEVELS[depth + 1];
        for i in 0..level.entries() {
            let raw = self.format.leaf(base + i as u64 * level.span(), attributes, depth + 1);
            self.tables.write(child, i, raw);
        }
        // The child is complete before the parent points at it.
        self.tables.write(table, index, self.format.table(child));
        Ok(child)
    }

    fn alloc_table(&mut self, depth: usize) -> Result<u64, MapError> {
        let bytes = F::LEVELS[depth].entries() * F::ENTRY_BYTES;
        self.tables.alloc(bytes).ok_or(MapError::OutOfTables)
    }

    /// Validates a page-aligned range and returns its end.
    fn check(&self, va: u64, len: u64) -> Result<u64, MapError> {
        if !va.is_multiple_of(PAGE_SIZE) || !len.is_multiple_of(PAGE_SIZE) {
            return Err(MapError::Misaligned);
        }
        let end = va.checked_add(len).ok_or(MapError::OutOfRange)?;
        if len != 0 && !self.format.covers(va, end - 1) {
            return Err(MapError::OutOfRange);
        }
        Ok(end)
    }
}

//! Hands out addresses in a window of virtual memory, for physical ranges that
//! are mapped outside the direct map (device registers, uncached buffers).
//!
//! It only keeps the books; the caller maps and unmaps. Asking for a range that
//! is already covered returns the existing address, so mapping the same
//! registers repeatedly costs nothing.

use crate::mem::paging::{Attributes, PAGE_SIZE};

/// Ranges at least this long are placed so that large blocks can map them.
const BLOCK: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Region {
    phys: u64,
    virt: u64,
    len: u64,
    attributes: Attributes,
}

/// A window that can track `N` live regions.
pub struct Window<const N: usize> {
    /// Where the next region may start. Released addresses are not reused.
    next: u64,
    end: u64,
    regions: [Option<Region>; N],
}

impl<const N: usize> Window<N> {
    pub const fn new(start: u64, end: u64) -> Self {
        Self { next: start, end, regions: [None; N] }
    }

    /// Where `[phys, phys + len)` already is with these attributes.
    pub fn find(&self, phys: u64, len: u64, attributes: Attributes) -> Option<u64> {
        self.regions.iter().flatten().find_map(|region| {
            let offset = phys.checked_sub(region.phys)?;
            let covered = offset.checked_add(len)? <= region.len;
            (covered && region.attributes == attributes).then(|| region.virt + offset)
        })
    }

    /// Records a new region and returns its address, with an unmapped page
    /// after it. `phys` and `len` must be page aligned.
    pub fn reserve(&mut self, phys: u64, len: u64, attributes: Attributes) -> Option<u64> {
        let slot = self.regions.iter_mut().find(|slot| slot.is_none())?;
        let virt = if len >= BLOCK {
            self.next.checked_next_multiple_of(BLOCK)?.checked_add(phys % BLOCK)?
        } else {
            self.next
        };
        let end = virt.checked_add(len)?;
        if end > self.end {
            return None;
        }
        self.next = end.checked_add(PAGE_SIZE)?;
        *slot = Some(Region { phys, virt, len, attributes });
        Some(virt)
    }

    /// Forgets every region that overlaps `[virt, virt + len)`.
    pub fn release(&mut self, virt: u64, len: u64) {
        for slot in &mut self.regions {
            if slot.is_some_and(|r| virt < r.virt + r.len && r.virt < virt + len) {
                *slot = None;
            }
        }
    }
}

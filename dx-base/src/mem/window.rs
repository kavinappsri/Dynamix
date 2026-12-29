//! Hands out addresses in a window of virtual memory, for physical ranges that
//! are mapped outside the direct map (device registers, uncached buffers).
//!
//! It only keeps the books; the caller maps and unmaps. Asking for a range that
//! is already covered returns the existing address, so mapping the same
//! registers repeatedly costs nothing. Each region counts its users, and is
//! only to be unmapped once the last one has released it.

use crate::mem::paging::{Attributes, PAGE_SIZE};

/// Ranges at least this long are placed so that large blocks can map them.
const BLOCK: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Region {
    phys: u64,
    virt: u64,
    len: u64,
    attributes: Attributes,
    /// Zero while the region is being unmapped: it keeps its addresses but
    /// cannot be found.
    users: u32,
}

impl Region {
    fn overlaps(&self, virt: u64, len: u64) -> bool {
        virt < self.virt + self.len && self.virt < virt + len
    }
}

/// A window that can track `N` live regions.
pub struct Window<const N: usize> {
    start: u64,
    end: u64,
    regions: [Option<Region>; N],
}

impl<const N: usize> Window<N> {
    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end, regions: [None; N] }
    }

    /// Adds a user to the region that already covers `[phys, phys + len)` with
    /// these attributes, and returns where that range is.
    pub fn acquire(&mut self, phys: u64, len: u64, attributes: Attributes) -> Option<u64> {
        self.regions.iter_mut().flatten().find_map(|region| {
            let offset = phys.checked_sub(region.phys)?;
            let covered = offset.checked_add(len)? <= region.len;
            (covered && region.users > 0 && region.attributes == attributes).then(|| {
                region.users = region.users.saturating_add(1);
                region.virt + offset
            })
        })
    }

    /// Records a new region with one user and returns its address, with an
    /// unmapped page after it. `phys` and `len` must be page aligned.
    pub fn reserve(&mut self, phys: u64, len: u64, attributes: Attributes) -> Option<u64> {
        let virt = self.gap(phys, len)?;
        let slot = self.regions.iter_mut().find(|slot| slot.is_none())?;
        *slot = Some(Region { phys, virt, len, attributes, users: 1 });
        Some(virt)
    }

    /// The lowest address where `len` bytes fit between the regions.
    fn gap(&self, phys: u64, len: u64) -> Option<u64> {
        let mut from = self.start;
        loop {
            let virt = if len >= BLOCK {
                from.checked_next_multiple_of(BLOCK)?.checked_add(phys % BLOCK)?
            } else {
                from
            };
            let end = virt.checked_add(len)?;
            if end > self.end {
                return None;
            }
            // A page is kept clear on both sides.
            let in_the_way = self.regions.iter().flatten().find(|region| {
                region.overlaps(virt.saturating_sub(PAGE_SIZE), len.saturating_add(2 * PAGE_SIZE))
            });
            match in_the_way {
                Some(region) => from = (region.virt + region.len).checked_add(PAGE_SIZE)?,
                None => return Some(virt),
            }
        }
    }

    /// Removes one user from the region holding `[virt, virt + len)`.
    ///
    /// If that was the last one, returns the region as `(address, length)`: the
    /// caller unmaps it and then calls [`free`](Self::free). `Err` if no region
    /// in use holds the range.
    #[allow(clippy::result_unit_err)]
    pub fn release(&mut self, virt: u64, len: u64) -> Result<Option<(u64, u64)>, ()> {
        let end = virt.checked_add(len).ok_or(())?;
        let region = self
            .regions
            .iter_mut()
            .flatten()
            .find(|region| region.users > 0 && region.virt <= virt && end <= region.virt + region.len)
            .ok_or(())?;
        // A saturated count is no longer exact, so the region stays for good.
        if region.users != u32::MAX {
            region.users -= 1;
        }
        Ok((region.users == 0).then_some((region.virt, region.len)))
    }

    /// Withdraws every region that overlaps `[virt, virt + len)`, whatever its
    /// users, ahead of a forced unmap.
    pub fn retire(&mut self, virt: u64, len: u64) {
        for region in self.regions.iter_mut().flatten() {
            if region.overlaps(virt, len) {
                region.users = 0;
            }
        }
    }

    /// Makes the addresses of retired regions inside `[virt, virt + len)`
    /// available again. Call once no CPU can still translate them.
    pub fn free(&mut self, virt: u64, len: u64) {
        for slot in &mut self.regions {
            if slot.is_some_and(|r| r.users == 0 && virt <= r.virt && r.virt + r.len <= virt + len) {
                *slot = None;
            }
        }
    }
}

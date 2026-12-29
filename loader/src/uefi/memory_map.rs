//! `GetMemoryMap` retrieval.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use bootproto::MemoryRegion;
use crate::uefi::impl_error;
use crate::uefi::types::{efi_is_error, EfiBootServices, EfiMemoryDescriptor, EfiStatus, EFI_BUFFER_TOO_SMALL, EFI_CONVENTIONAL_MEMORY};

const LOW_MEMORY_LIMIT: u64 = 1 << 20;
const UEFI_PAGE_SIZE: u64 = 4096;
/// Size of the static descriptor buffer
const BUFFER_BYTES: usize = 64 * 1024;

const MIN_DESCRIPTOR_SIZE: usize = size_of::<u32>() * 2 + size_of::<u64>() * 4;

#[repr(C, align(8))]
struct MapBuffer(UnsafeCell<[u8; BUFFER_BYTES]>);

// SAFETY: handed out at most once, through `MemoryMap::take`.
unsafe impl Sync for MapBuffer {}

static BUFFER: MapBuffer = MapBuffer(UnsafeCell::new([0; BUFFER_BYTES]));
static BUFFER_TAKEN: AtomicBool = AtomicBool::new(false);

pub struct MemoryMap {
    buffer: &'static mut [u8],
    map_size: usize,
    /// key identifying the current snapshot
    pub map_key: usize,
    /// Size in bytes of one descriptor. reported by firmware.
    pub descriptor_size: usize,
    pub descriptor_version: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryMapError {
    BufferTooSmall { needed: usize },
    DescriptorSizeTooSmall { reported: usize },
    GetMemoryMapFailed(EfiStatus),
}

impl_error!(MemoryMapError {
    Self::BufferTooSmall { needed } => "memory map needs {needed} bytes, more than the buffer holds",
    Self::DescriptorSizeTooSmall { reported } => "memory descriptor size {reported} is smaller than expected",
    Self::GetMemoryMapFailed(status) => "GetMemoryMap failed with status {status:#x}",
});

impl MemoryMap {
    /// Claims the buffer
    pub fn take() -> Option<Self> {
        if BUFFER_TAKEN.swap(true, Ordering::AcqRel) {
            return None;
        }
        // SAFETY: the flag above guarantees this is the only reference.
        let buffer = unsafe { &mut *BUFFER.0.get() };
        Some(Self { buffer, map_size: 0, map_key: 0, descriptor_size: 0, descriptor_version: 0 })
    }

    /// Calls `GetMemoryMap`, replacing the stored snapshot.
    ///
    /// # Safety
    /// `boot_services` must be valid
    pub unsafe fn refresh(&mut self, boot_services: *mut EfiBootServices) -> Result<(), MemoryMapError> {
        let mut size = BUFFER_BYTES;
        let mut key = 0usize;
        let mut descriptor_size = 0usize;
        let mut version = 0u32;

        // SAFETY: upheld by the caller; the buffer is `BUFFER_BYTES` long.
        let status = unsafe {
            ((*boot_services).get_memory_map)(
                &mut size,
                self.buffer.as_mut_ptr().cast::<EfiMemoryDescriptor>(),
                &mut key,
                &mut descriptor_size,
                &mut version,
            )
        };

        if efi_is_error(status) {
            return Err(match status {
                EFI_BUFFER_TOO_SMALL => MemoryMapError::BufferTooSmall { needed: size },
                other => MemoryMapError::GetMemoryMapFailed(other),
            });
        }
        if descriptor_size < MIN_DESCRIPTOR_SIZE {
            return Err(MemoryMapError::DescriptorSizeTooSmall { reported: descriptor_size });
        }

        self.map_size = size;
        self.map_key = key;
        self.descriptor_size = descriptor_size;
        self.descriptor_version = version;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.map_size.checked_div(self.descriptor_size).unwrap_or(0)
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn entries(&self) -> impl Iterator<Item = EfiMemoryDescriptor> + '_ {
        let stride = self.descriptor_size;

        (0..self.len()).map(move |i| {
            let bytes = &self.buffer[i * stride..(i + 1) * stride];
            // Offsets 0, 8, 16, 24, 32 are UEFI's EFI_MEMORY_DESCRIPTOR layout.
            EfiMemoryDescriptor {
                ty: u32::from_ne_bytes(bytes[0..4].try_into().unwrap()),
                physical_start: u64::from_ne_bytes(bytes[8..16].try_into().unwrap()),
                virtual_start: u64::from_ne_bytes(bytes[16..24].try_into().unwrap()),
                number_of_pages: u64::from_ne_bytes(bytes[24..32].try_into().unwrap()),
                attribute: u64::from_ne_bytes(bytes[32..40].try_into().unwrap()),
            }
        })
    }

    /// Writes free RAM into `out`. Returns how many were written
    ///
    /// TODO: also reclaim `EfiBootServicesCode/Data` once nothing uses them.
    pub fn fill_usable_regions(&self, out: &mut [MemoryRegion], also_free: Option<(u64, u64)>) -> usize {
        let mut written = 0;
        for entry in self.entries() {
            if entry.ty != EFI_CONVENTIONAL_MEMORY || entry.number_of_pages == 0 {
                continue;
            }

            let mut start = entry.physical_start;
            let Some(end) = entry.number_of_pages.checked_mul(UEFI_PAGE_SIZE).and_then(|len| start.checked_add(len)) else {
                continue;
            };

            if end <= LOW_MEMORY_LIMIT {
                continue;
            }
            start = start.max(LOW_MEMORY_LIMIT);

            insert_region(out, &mut written, start, end);
        }

        if let Some((start, end)) = also_free {
            let start = start.next_multiple_of(UEFI_PAGE_SIZE).max(LOW_MEMORY_LIMIT);
            let end = end & !(UEFI_PAGE_SIZE - 1);
            if start < end {
                insert_region(out, &mut written, start, end);
            }
        }
        written
    }
}

/// Inserts `[start, end)` into the address-sorted `out[..*written]`. merges with every entry
/// it overlaps / touches. dropped if touches nothing
fn insert_region(out: &mut [MemoryRegion], written: &mut usize, mut start: u64, mut end: u64) {
    let end_of = |r: &MemoryRegion| r.start + r.len;

    // entries are disjoint and sorted, so ends ascend too
    let first = out[..*written].iter().position(|r| end_of(r) >= start).unwrap_or(*written);
    let mut last = first; // exclusive
    while last < *written && out[last].start <= end {
        start = start.min(out[last].start);
        end = end.max(end_of(&out[last]));
        last += 1;
    }
    let merged = MemoryRegion { start, len: end - start };

    if first == last {
        // touches nothing, a plain insertion.
        if *written == out.len() {
            return;
        }
        out.copy_within(first..*written, first + 1);
        out[first] = merged;
        *written += 1;
    } else {
        // replaces `first..last` with the merged entry.
        out[first] = merged;
        let removed = last - first - 1;
        if removed > 0 {
            out.copy_within(last..*written, first + 1);
            *written -= removed;
        }
    }
}

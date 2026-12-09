//! MMU interface forwarded to the architecture backend.
//!
//! Each `arch::mmu` backend exposes the same functions, so this module re-exports
//! them and defines the shared error type.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmuError {
    /// [`init()`] has not been called or did not succeed.
    MmuNotReady,
    /// [`init()`] has already been called.
    AlreadyInitialized,
    /// No space remains for page tables.
    OutOfTableSpace,
    /// A remap touched memory that is not mapped.
    NotMapped,
    /// The range is malformed or outside what the architecture can map.
    InvalidRange,
    /// Part of the range is already mapped with a different memory type.
    TypeConflict,
}

impl_error!(MmuError {
    Self::MmuNotReady => "the MMU is not ready",
    Self::AlreadyInitialized => "the MMU is already initialized",
    Self::OutOfTableSpace => "out of page table space",
    Self::NotMapped => "memory is not mapped",
    Self::InvalidRange => "invalid or unmappable range",
    Self::TypeConflict => "range is already mapped with a different memory type",
});

use crate::util::error::impl_error;
use crate::arch::mmu as arch;

/// Initializes the MMU or CPU-side paging setup.
pub use arch::init;
/// Returns whether the `map_*` functions are ready to use.
pub use arch::is_ready;
/// Identity-maps a range as device memory.
pub use arch::map_device;
/// Identity-maps a range as ordinary cacheable memory.
pub use arch::map_normal;
/// Identity-maps a range as non-cacheable memory.
pub use arch::map_normal_nc;
/// Changes an already mapped range to ordinary cacheable memory.
pub use arch::remap_normal;
/// Changes an already mapped range to non-cacheable memory.
pub use arch::remap_normal_nc;
/// Converts a kernel virtual address to its physical address.
pub use arch::va_to_pa;
/// Returns the physical range occupied by the kernel image, including its boot
/// stack and static tables. Reserve this range from the physical allocator.
pub use arch::kernel_image_range;

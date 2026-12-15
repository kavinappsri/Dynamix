//! The error type shared by every MMU backend.

use crate::util::error::impl_error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmuError {
    MmuNotReady,
    AlreadyInitialized,
    OutOfTableSpace,
    NotMapped,
    InvalidRange,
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

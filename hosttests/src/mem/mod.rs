#[path = "../../../hal/src/mem/addr.rs"]
pub mod addr;
#[path = "../../../hal/src/mem/pmm.rs"]
pub mod pmm;
#[path = "../../../hal/src/mem/heap.rs"]
pub mod heap;

/// Stand-in for `hal::mem::mmu`. On the host the "physical" memory handed to
/// the PMM is ordinary process memory that is already mapped, so mapping it
/// is a no-op.
pub mod mmu {
    use crate::mem::addr::PhysRange;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MmuError {
        MmuNotReady,
    }

    impl core::fmt::Display for MmuError {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("mmu not ready (host stand-in)")
        }
    }

    pub fn map_normal(_range: PhysRange) -> Result<(), MmuError> {
        Ok(())
    }

    pub fn remap_normal(_range: PhysRange) -> Result<(), MmuError> {
        Ok(())
    }
}

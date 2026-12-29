//! Stand-in for `dx-arch`

#![no_std]

pub mod arch {
    pub mod percpu {
        /// Host tests are plain threads; there is no kernel scheduler to keep out.
        pub struct PreemptGuard;

        impl PreemptGuard {
            pub fn new() -> Self {
                Self
            }
        }
    }

    pub mod cpu {
        #[derive(Clone, Copy)]
        pub struct IrqState(pub usize);
        pub fn irq_save() -> IrqState {
            IrqState(0)
        }
        pub fn irq_restore(_state: IrqState) {}
    }

    /// The "physical" memory handed to the PMM on the host is ordinary process
    /// memory that is already mapped, so mapping it is a no-op.
    pub mod mmu {
        use dx_base::mem::addr::{PhysAddr, PhysRange, VirtAddr};
        use dx_base::mem::mmu_error::MmuError;

        /// Here a "physical" address is already the pointer to use.
        pub fn phys_to_virt(phys: PhysAddr) -> VirtAddr {
            VirtAddr::new(phys.as_usize())
        }

        pub fn virt_to_phys(virt: VirtAddr) -> PhysAddr {
            PhysAddr::new(virt.as_usize())
        }

        /// The host's direct map reaches everything.
        pub fn direct_map_window() -> (u64, u64) {
            (0, u64::MAX)
        }

        /// No page tables, so no use for frames to make them from.
        pub fn set_table_source(_source: fn() -> Option<PhysAddr>) -> Result<(), MmuError> {
            Ok(())
        }

        pub fn map_normal(range: PhysRange) -> Result<VirtAddr, MmuError> {
            Ok(phys_to_virt(range.start()))
        }
    }
}

#[path = "../../../dx-arch/src/sync.rs"]
pub mod sync;

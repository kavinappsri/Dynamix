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
        use dx_base::mem::addr::PhysRange;
        use dx_base::mem::mmu_error::MmuError;

        pub fn map_normal(_range: PhysRange) -> Result<(), MmuError> {
            Ok(())
        }

        pub fn remap_normal(_range: PhysRange) -> Result<(), MmuError> {
            Ok(())
        }
    }
}

#[path = "../../../dx-arch/src/sync.rs"]
pub mod sync;

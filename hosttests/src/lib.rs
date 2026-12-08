#![no_std]

extern crate alloc;

pub mod firmware;
pub mod mem;
pub mod util;

/// Stand-ins for `hal::arch`.
pub mod arch {
    pub mod cpu {
        #[derive(Clone, Copy)]
        pub struct IrqState(pub usize);
        pub fn irq_save() -> IrqState {
            IrqState(0)
        }
        pub fn irq_restore(_state: IrqState) {}
    }
}

/// Stand-ins for `hal::runtime`.
pub mod runtime {
    pub mod sched {
        // Host tests are plain threads; there is no kernel scheduler to keep out.
        pub fn preempt_disable() {}
        pub fn preempt_enable() {}
    }
}

#![no_std]

extern crate alloc;

// The pure crates are used as they are; the host tests reach them through
// these paths.
pub use dx_base::firmware;

pub mod mem;
pub mod paging;

pub mod util {
    pub use dx_arch::sync;
}

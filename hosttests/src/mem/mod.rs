pub use dx_base::mem::addr;

// The PMM and heap are the kernel's own source files, built against the real
// `dx-base` and the host stand-in for `dx-arch`.
#[path = "../../../dx-kcore/src/mem/pmm.rs"]
pub mod pmm;
#[path = "../../../dx-kcore/src/mem/heap.rs"]
pub mod heap;

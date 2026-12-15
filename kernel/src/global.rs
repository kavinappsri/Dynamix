//! Global variables

use dx_kcore::mem::heap::KernelHeap;

#[global_allocator]
pub static HEAP: KernelHeap = KernelHeap::new();
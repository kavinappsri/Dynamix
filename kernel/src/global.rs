//! Global variables

use hal::mem::heap::KernelHeap;

#[global_allocator]
pub static HEAP: KernelHeap = KernelHeap::new();
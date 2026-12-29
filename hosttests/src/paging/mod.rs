// The page-table entry formats of every architecture. They are pure encodings,
// so all three build and run on any host.
#[path = "../../../dx-arch/src/arch/aarch64/paging.rs"]
pub mod aarch64;
#[path = "../../../dx-arch/src/arch/armv7/paging.rs"]
pub mod armv7;
#[path = "../../../dx-arch/src/arch/x86_64/paging.rs"]
pub mod x86_64;

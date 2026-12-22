//! Kernel-owned GDT and TSS, one set per CPU.
//!
//! Every CPU needs tables of its own. `ltr` marks the TSS descriptor busy, so
//! two CPUs cannot load the same one, and the TSS carries the CPU's private
//! emergency stack. The GDT therefore holds a descriptor pointing at its own
//! CPU's TSS and cannot be shared either.

use alloc::alloc::{alloc_zeroed, handle_alloc_error};
use core::alloc::Layout;
use core::arch::asm;
use core::cell::UnsafeCell;

pub const KERNEL_CS: u16 = 0x08;
pub const KERNEL_DS: u16 = 0x10;
const TSS_SELECTOR: u16 = 0x18;

/// IST slot (1-based) used for #DF, NMI and #MC.
pub const IST_EMERGENCY: u8 = 1;
const IST_STACK_SIZE: usize = 16 * 1024;

const CODE_SEGMENT: u64 = 0x00AF_9A00_0000_FFFF; // present, DPL0, executable, long mode
const DATA_SEGMENT: u64 = 0x00CF_9200_0000_FFFF; // present, DPL0, writable
const TSS_TYPE_AVAILABLE_64: u64 = 0x89;

/// Null, code, data, and the two slots of the 16-byte TSS descriptor.
const GDT_ENTRIES: usize = 5;

/// 64-bit TSS is 104 bytes; kept as u32 words so field offsets are explicit.
const TSS_WORDS: usize = 26;
const TSS_IST1_WORD: usize = 9; // byte offset 36
const TSS_IOMAP_WORD: usize = 25; // iomap base is the u16 at byte offset 102

/// One CPU's GDT, TSS, and emergency stack.
///
/// Hardware reads these through the addresses given to `lgdt` and `ltr`, so a
/// set must stay where it is once [`CpuTables::load`] has run.
#[repr(C, align(16))]
pub struct CpuTables {
    gdt: [u64; GDT_ENTRIES],
    tss: [u32; TSS_WORDS],
    ist_stack: [u8; IST_STACK_SIZE],
}

impl CpuTables {
    /// Allocates a zeroed set for a secondary CPU. It is never freed, as the
    /// CPU keeps using it until it goes offline.
    pub fn allocate() -> &'static mut Self {
        let layout = Layout::new::<Self>();
        // SAFETY: the layout has a non-zero size.
        let tables = unsafe { alloc_zeroed(layout) }.cast::<Self>();
        if tables.is_null() {
            handle_alloc_error(layout);
        }
        // SAFETY: freshly allocated and never freed, and all-zero bytes are a
        // valid value for every field.
        unsafe { &mut *tables }
    }

    /// Fills in the descriptors, installs the GDT, reloads the segment
    /// registers, and loads the TSS.
    ///
    /// # Safety
    /// Call once per CPU, on that CPU, with interrupts masked.
    pub unsafe fn load(&'static mut self) {
        let ist_top = self.ist_stack.as_ptr() as u64 + IST_STACK_SIZE as u64;
        self.tss[TSS_IST1_WORD] = ist_top as u32;
        self.tss[TSS_IST1_WORD + 1] = (ist_top >> 32) as u32;
        self.tss[TSS_IOMAP_WORD] = ((TSS_WORDS * 4) as u32) << 16; // no I/O bitmap

        let tss_base = self.tss.as_ptr() as u64;
        let tss_limit = (TSS_WORDS * 4 - 1) as u64;
        let tss_low = (tss_limit & 0xFFFF)
            | ((tss_base & 0xFFFF) << 16)
            | (((tss_base >> 16) & 0xFF) << 32)
            | (TSS_TYPE_AVAILABLE_64 << 40)
            | (((tss_limit >> 16) & 0xF) << 48)
            | (((tss_base >> 24) & 0xFF) << 56);
        self.gdt = [0, CODE_SEGMENT, DATA_SEGMENT, tss_low, tss_base >> 32];

        let pointer = DescriptorTablePointer {
            limit: (GDT_ENTRIES * 8 - 1) as u16,
            base: self.gdt.as_ptr() as u64,
        };
        // SAFETY: the tables are valid and live forever (`'static`), and the
        // caller guarantees this CPU is not using interrupts.
        unsafe {
            asm!(
            "lgdt [{pointer}]",
            // Reload CS with a far return, then the data segments.
            "push {cs}",
            "lea {scratch}, [rip + 2f]",
            "push {scratch}",
            "retfq",
            "2:",
            "mov ds, {ds:x}",
            "mov es, {ds:x}",
            "mov ss, {ds:x}",
            pointer = in(reg) &pointer,
            cs = const KERNEL_CS as u64,
            ds = in(reg) KERNEL_DS as u32,
            scratch = out(reg) _,
            );
            asm!("ltr {0:x}", in(reg) TSS_SELECTOR as u32, options(nomem, nostack, preserves_flags));
        }
    }
}

/// The boot CPU's tables, which exist before the heap does.
struct BootTables(UnsafeCell<CpuTables>);

// SAFETY: only `init_boot` touches it, once, on the boot CPU.
unsafe impl Sync for BootTables {}

static BOOT_TABLES: BootTables = BootTables(UnsafeCell::new(CpuTables {
    gdt: [0; GDT_ENTRIES],
    tss: [0; TSS_WORDS],
    ist_stack: [0; IST_STACK_SIZE],
}));

#[repr(C, packed)]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

/// Installs the boot CPU's tables.
///
/// # Safety
/// Call once during early boot, on the boot CPU, with interrupts masked.
pub unsafe fn init_boot() {
    // SAFETY: called once, so this is the only reference to the tables.
    unsafe { (&mut *BOOT_TABLES.0.get()).load() }
}

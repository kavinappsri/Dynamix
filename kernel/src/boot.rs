//! The steps of bringing the kernel up, in the order `kernel_main` takes them.
//!
//! A critical service that fails ends the boot with a [`BootError`]. Anything
//! the kernel can run without only logs a `[!]` line.

use core::fmt;

use dx_arch::arch::{cpu, mmu};
use dx_base::firmware::boot_info::{BootInfo, HardwareDescription};
use dx_base::framebuffer::FirmwareFramebuffer;
use dx_base::mem::addr::{PhysAddr, PhysRange};
use dx_base::util::irq::MAX_CPUS;
use dx_kcore::mem::pmm;
use dx_kcore::runtime::klog::Level;
use dx_kcore::runtime::{interrupts, ipi, power, sched, smp, timer, work};
use dx_platform::device::{self, HardwareError};

use crate::output::{self, status};
#[cfg(feature = "selftest")]
use crate::{global::HEAP, selftest::*};

/// Why the kernel cannot run.
pub enum BootError {
    Memory(pmm::PmmError),
    Scheduler(sched::SpawnError),
    Worker(sched::SpawnError),
    NoHardwareDescription,
    HardwareDescription(HardwareError),
    DeviceDiscovery(HardwareError),
    NoInterruptController,
    Timer(timer::TimerError),
    Ipi(interrupts::IrqError),
    Preemption(sched::StartError),
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "physical memory manager: {error}"),
            Self::Scheduler(error) => write!(f, "scheduler: {error}"),
            Self::Worker(error) => write!(f, "work queue worker: {error}"),
            Self::NoHardwareDescription => f.write_str("the firmware gave no hardware description"),
            Self::HardwareDescription(error) => write!(f, "hardware description: {error}"),
            Self::DeviceDiscovery(error) => write!(f, "device discovery: {error}"),
            Self::NoInterruptController => f.write_str("no interrupt controller"),
            Self::Timer(error) => write!(f, "interrupt timer: {error}"),
            Self::Ipi(error) => write!(f, "inter-processor interrupts: {error}"),
            Self::Preemption(error) => write!(f, "preemption: {error}"),
        }
    }
}

pub fn map_firmware_framebuffer(framebuffer: FirmwareFramebuffer) -> bool {
    let pixels = PhysRange::new(PhysAddr::new(framebuffer.base()), framebuffer.size());
    let Ok(address) = mmu::map_normal_nc(pixels) else { return false };
    output::set_firmware_framebuffer(framebuffer.mapped_at(address));
    true
}

/// Memory, the scheduler and the work queue, which drivers depend on.
pub fn init_core(boot_info: &BootInfo<'_>) -> Result<(), BootError> {
    let mut reserved = [PhysRange::EMPTY; 2];
    let mut count = 0;
    let kernel_image = Some(mmu::kernel_image_range()).filter(|range| !range.is_empty());
    for range in [kernel_image, boot_info.hardware_reserved_range].into_iter().flatten() {
        reserved[count] = range;
        count += 1;
    }

    pmm::init(boot_info.memory_regions.as_slice(), &reserved[..count]).map_err(BootError::Memory)?;
    sched::init().map_err(BootError::Scheduler)?;
    work::start_worker().map_err(BootError::Worker)
}

/// Loads the hardware description, binds drivers and starts the screen.
pub fn init_devices(hardware: &HardwareDescription<'static>) -> Result<(), BootError> {
    device::load(hardware).map_err(BootError::HardwareDescription)?;
    let report = device::init(hardware).map_err(BootError::DeviceDiscovery)?;
    output::start_screen();

    status(Level::Info, format_args!("Hardware description ready: {}", device::describe(hardware)));
    status(Level::Info, format_args!("Devices: {} found, {} bound, {} failed", report.devices, report.bound, report.failed));
    Ok(())
}

pub fn report_memory(regions: usize) {
    status(Level::Info, format_args!("Memory map: {regions} regions"));
    match pmm::stats() {
        Ok(stats) => status(Level::Info, format_args!("Physical memory: {} of {} frames free", stats.frames_free, stats.frames_total)),
        Err(error) => status(Level::Warn, format_args!("Physical memory statistics unavailable: {error}")),
    }
}

/// The interrupt controller, the timer and IPIs, after which interrupts are on.
pub fn start_interrupts(hardware: &HardwareDescription<'static>) -> Result<(), BootError> {

    if !interrupts::is_ready() {
        return Err(BootError::NoInterruptController);
    }
    status(Level::Info, format_args!("Interrupt controller ready"));

    #[cfg(feature = "selftest")]
    {
        report_selftest("Interrupt", irq_test::run());
        report_selftest("Work queue", work_test::run());
    }

    // ACPI events only: the kernel runs without them.
    if let Err(error) = device::enable(hardware) {
        status(Level::Warn, format_args!("Hardware description enable failed: {error}"));
    }

    timer::init().map_err(BootError::Timer)?;
    status(Level::Info, format_args!("Interrupt timer ready"));
    ipi::init().map_err(BootError::Ipi)?;
    cpu::irq_enable();

    #[cfg(feature = "selftest")]
    report_selftest("Timer callback", timer_test::run());
    Ok(())
}

/// Starts preempting tasks.
pub fn start_scheduler() -> Result<(), BootError> {
    sched::start().map_err(BootError::Preemption)?;
    status(Level::Info, format_args!("Scheduler running"));

    #[cfg(feature = "selftest")]
    report_selftest("Scheduler", sched_test::run());
    Ok(())
}

/// Starts the other CPUs. The boot CPU can carry on alone if this fails.
pub fn start_secondary_cpus(hardware: &HardwareDescription<'_>) {
    let mut hw_ids = [0u64; MAX_CPUS];
    let count = dx_platform::cpus::startable_hardware_ids(hardware, &mut hw_ids).min(MAX_CPUS);
    if count <= 1 {
        return;
    }
    match smp::start_cpus(&hw_ids[..count]) {
        Ok(started) => status(Level::Info, format_args!("CPUs online: {}", started + 1)),
        Err(failure) => status(Level::Warn, format_args!("{failure}. CPUs online: {} of {count}", sched::online_cpus())),
    }
}

pub fn report_power() {
    if power::is_available() {
        status(Level::Info, format_args!("Power control available"));
    } else {
        status(Level::Warn, format_args!("Power control unavailable"));
    }
}

/// The self-tests that need neither drivers' interrupts nor the scheduler.
#[cfg(feature = "selftest")]
pub fn early_selftests() {
    report_selftest("MMU", mmu_test::run());
    report_selftest("Heap", heap_test::run(&HEAP));
    report_selftest("Timer", time_test::run());
}

#[cfg(feature = "selftest")]
fn report_selftest<E: fmt::Display>(name: &str, outcome: Result<(), E>) {
    match outcome {
        Ok(()) => status(Level::Info, format_args!("{name} self-test passed")),
        Err(why) => status(Level::Warn, format_args!("{name} self-test failed: {why}")),
    }
}

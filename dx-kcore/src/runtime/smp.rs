//! Starts other CPU's

use core::fmt;
use core::time::Duration;
use dx_base::util::irq::MAX_CPUS;
use dx_arch::arch::smp::{self, CpuStart, SmpUnsupported};
use dx_arch::sync::StaticCell;
use crate::mem::stack::KernelStack;
use crate::runtime::{interrupts, ipi, sched, timer};

const SECONDARY_CPU_STACK_SIZE: usize = 64 * 1024;

const START_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmpError {
    NoStarter,
    Unsupported,
    TooManyCpus,
    InvalidCpu,
    Firmware(i64),
    Timeout,
}

impl core::error::Error for SmpError {}

impl fmt::Display for SmpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SmpError::NoStarter => f.write_str("no way to start CPUs"),
            SmpError::Unsupported => SmpUnsupported.fmt(f),
            SmpError::TooManyCpus => write!(f, "more than {MAX_CPUS} CPUs"),
            SmpError::InvalidCpu => f.write_str("the CPU's hardware ID cannot be started"),
            SmpError::Firmware(code) => write!(f, "firmware refused to start the CPU (error {code})"),
            SmpError::Timeout => f.write_str("the CPU did not come up"),
        }
    }
}

impl From<SmpUnsupported> for SmpError {
    fn from(_: SmpUnsupported) -> Self {
        SmpError::Unsupported
    }
}

/// Why bringing up the CPUs stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartFailure {
    /// The CPU that failed, unless none could be tried.
    pub hw_id: Option<u64>,
    pub error: SmpError,
}

impl fmt::Display for StartFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.hw_id {
            Some(hw_id) => write!(f, "CPU with hardware ID {hw_id:#x} not started: {}", self.error),
            None => write!(f, "Secondary CPUs not started: {}", self.error),
        }
    }
}

pub trait CpuStarter: Sync {
    fn start(&self, hw_id: u64, start: CpuStart) -> Result<(), SmpError>;
}

static STARTER: StaticCell<&'static dyn CpuStarter> = StaticCell::uninit();

pub fn offer_starter(starter: &'static dyn CpuStarter) {
    STARTER.get_or_init(|| starter);
}

pub fn boot_hw_id() -> u64 {
    // Depends on being called only from boot core
    smp::hw_id()
}

/// Starts all CPU's in given hardware id's. Returns how many are running now, skips
/// boot cpu. Stops at the first that fails.
pub fn start_cpus(hw_ids: &[u64]) -> Result<usize, StartFailure> {
    let starter = *STARTER.get().ok_or(StartFailure { hw_id: None, error: SmpError::NoStarter })?;
    let boot = boot_hw_id();
    let mut started = 0;
    for &hw_id in hw_ids.iter().filter(|&&id| id != boot) {
        start_cpu(starter, hw_id).map_err(|error| StartFailure { hw_id: Some(hw_id), error })?;
        started += 1;
    }
    // Only now: a CPU that failed to answer may still arrive later.
    smp::finish_bringup();
    Ok(started)
}

fn start_cpu(starter: &dyn CpuStarter, hw_id: u64) -> Result<(), SmpError> {
    let index = sched::online_cpus();
    if index >= MAX_CPUS {
        return Err(SmpError::TooManyCpus);
    }
    let stack_top = allocate_stack();
    let start = smp::prepare_cpu(index, stack_top, secondary_entry)?;
    starter.start(hw_id, start)?;
    wait_until_online(index)
}

/// A stack for a CPU to run on for as long as the kernel does.
fn allocate_stack() -> usize {
    let stack = KernelStack::new(SECONDARY_CPU_STACK_SIZE).expect("no memory for a CPU's stack");
    let top = stack.top();
    core::mem::forget(stack);
    top
}

fn wait_until_online(index: usize) -> Result<(), SmpError> {
    let deadline = timer::now_ns().saturating_add(START_TIMEOUT.as_nanos() as u64);
    while sched::online_cpus() <= index {
        if timer::now_ns() >= deadline {
            return Err(SmpError::Timeout);
        }
        core::hint::spin_loop();
    }
    Ok(())
}

extern "C" fn secondary_entry(index: usize) -> ! {
    smp::init_this_cpu();
    sched::attach_cpu(index);

    interrupts::init_this_cpu().expect("interrupt controller setup failed on a CPU");
    timer::init_this_cpu().expect("timer setup failed on a CPU");
    ipi::init_this_cpu().expect("IPI setup failed on a CPU");

    sched::run_cpu()
}
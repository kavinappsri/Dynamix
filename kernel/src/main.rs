#![no_std]
#![no_main]

//! Dynamix's kernel image.

extern crate alloc;

pub mod io;
pub mod keyboard;
pub mod console;
pub mod logo;
pub mod font;
pub mod text_display;
pub mod shell;
mod global;
pub mod selftest;

use core::fmt::Write;
use core::panic::PanicInfo;

#[cfg(feature = "selftest")]
use crate::global::HEAP;
#[cfg(feature = "selftest")]
use crate::selftest::{heap_test, irq_test, mmu_test, sched_test, time_test, timer_test, work_test};
use crate::io::{Broadcast, InputStream, OutputStream, SerialStream, StreamWriter};
use crate::keyboard::KeyboardStream;
use crate::text_display::TextDisplay;
use dx_platform::device::class::framebuffer::Framebuffer;
use dx_base::mem::addr::{PhysAddr, PhysRange};
use dx_base::firmware::boot_info::{BootInfo, HardwareDescription};
use dx_arch::arch::cpu;
use dx_base::util::irq::MAX_CPUS;

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    dx_kcore::runtime::fault::panic(info)
}

/// prints a self-test verdict.
#[cfg(feature = "selftest")]
fn report_selftest<E: core::fmt::Display>(log: &mut impl Write, name: &str, outcome: Result<(), E>) {
    let _ = match outcome {
        Ok(()) => writeln!(log, "[+] {} self-test passed", name),
        Err(why) => writeln!(log, "[!] {} self-test failed: {}", name, why),
    };
}

fn start_smp(hardware: Option<&HardwareDescription<'_>>, log: &mut impl Write) {
    let Some(hardware) = hardware else { return };

    let mut hw_ids = [0u64; MAX_CPUS];
    let count = dx_platform::cpus::startable_hardware_ids(hardware, &mut hw_ids).min(MAX_CPUS);
    if count <= 1 { return };
    match dx_kcore::runtime::smp::start_cpus(&hw_ids[..count]) {
        Ok(started) => {
            let _ = writeln!(log, "[+] CPUs online: {}", started + 1);
        }
        Err(err) => {
            let _ = writeln!(log, "[!] Secondary CPUs not started: {err}");
        }
    }
}

dx_arch::entry!(kernel_main);

fn kernel_main(boot_info: &'static mut BootInfo<'static>) -> ! {
    // exceptions initialized first
    dx_kcore::runtime::fault::init();

    let hardware = boot_info.hardware.as_ref();
    
    if let Some(fb) = boot_info.framebuffer {
        let pixels = PhysRange::new(PhysAddr::new(fb.base()), fb.size());
        if let Ok(address) = dx_arch::arch::mmu::map_normal_nc(pixels) {
            dx_kcore::runtime::fault::set_framebuffer(fb.mapped_at(address));
        }
    }

    // physical memory
    let mut reserved = [PhysRange::EMPTY; 2];
    let mut reserved_count = 0;
    let kernel_image = dx_arch::arch::mmu::kernel_image_range();
    if !kernel_image.is_empty() {
        reserved[reserved_count] = kernel_image;
        reserved_count += 1;
    }
    if let Some(range) = boot_info.hardware_reserved_range {
        reserved[reserved_count] = range;
        reserved_count += 1;
    }
    
    dx_kcore::mem::pmm::init(boot_info.memory_regions.as_slice(), &reserved[..reserved_count])
        .expect("Physical memory manager init failed");
    dx_kcore::runtime::sched::init()
        .expect("Scheduler init failed");
    dx_kcore::runtime::work::start_worker()
        .expect("Work queue worker failed to start");

    let hardware_init = hardware.map(|hardware| dx_platform::device::load(hardware));

    // device initialization
    let device_report = match (hardware, &hardware_init) {
        (Some(hardware), Some(Ok(()))) => Some(dx_platform::device::init(hardware)),
        _ => None,
    };
    
    let uart = dx_platform::device::class::serial::primary().map(SerialStream);
    let display: Option<&'static dyn Framebuffer> = dx_platform::device::class::framebuffer::primary()
        .or_else(|| dx_kcore::runtime::fault::framebuffer().map(|fb| fb as &'static dyn Framebuffer));
    let screen = display.and_then(TextDisplay::new);

    let sinks = [
        uart.as_ref().map(|uart| uart as &dyn OutputStream),
        screen.as_ref().map(|screen| screen as &dyn OutputStream),
    ];
    let output = Broadcast::new(&sinks);
    let mut log = StreamWriter(&output);

    if let (Some(hardware), Some(init)) = (hardware, &hardware_init) {
        let _ = match init {
            Ok(()) => writeln!(log, "[+] Hardware description ready: {}", dx_platform::device::describe(hardware)),
            Err(err) => writeln!(log, "[!] Hardware description failed: {}", err),
        };
    }
    if let Some(report) = &device_report {
        let _ = match report {
            Ok(report) => writeln!(
                log,
                "[+] Devices: {} found, {} bound, {} failed",
                report.devices, report.bound, report.failed
            ),
            Err(err) => writeln!(log, "[!] Device discovery failed: {}", err),
        };
    }

    let memory_regions = boot_info.memory_regions.as_slice().len();
    let _ = writeln!(log, "[{}] Memory map: {} regions", if memory_regions > 0 { '+' } else { '!' }, memory_regions);
    let _ = match dx_kcore::mem::pmm::stats() {
        Ok(stats) => writeln!(log, "[+] Physical memory: {} of {} frames free", stats.frames_free, stats.frames_total),
        Err(err) => writeln!(log, "[!] Physical memory manager unavailable: {:?}", err),
    };

    #[cfg(feature = "selftest")]
    {
        report_selftest(&mut log, "MMU", mmu_test::run());
        report_selftest(&mut log, "Heap", heap_test::run(&HEAP));
        report_selftest(&mut log, "Timer", time_test::run());
    }
    
    if dx_kcore::runtime::interrupts::is_ready() {
        let _ = writeln!(log, "[+] Interrupt controller ready");
        #[cfg(feature = "selftest")]
        report_selftest(&mut log, "Interrupt", irq_test::run());
    } else {
        let _ = writeln!(log, "[!] No interrupt controller");
    }

    #[cfg(feature = "selftest")]
    report_selftest(&mut log, "Work queue", work_test::run());

    #[allow(clippy::collapsible_if)] //false positive
    if let Some(hardware) = hardware {
        if let Err(err) = dx_platform::device::enable(hardware) {
            let _ = writeln!(log, "[!] Hardware description enable failed: {}", err);
        }
    }

    // interrupt-driven timers
    if dx_kcore::runtime::interrupts::is_ready() {
        let timers_ready = match dx_kcore::runtime::timer::init() {
            Ok(()) => {
                let _ = writeln!(log, "[+] Interrupt timer ready");
                true
            }
            Err(err) => {
                let _ = writeln!(log, "[!] Interrupt timer unavailable: {err}");
                false
            }
        };

        if let Err(err) = dx_kcore::runtime::ipi::init() {
            let _ = writeln!(log, "[!] Inter-processor interrupts unavailable: {err}");
        }
        cpu::irq_enable();

        #[cfg(feature = "selftest")]
        if timers_ready {
            report_selftest(&mut log, "Timer callback", timer_test::run());
        }

        // From here tasks are preempted
        if timers_ready {
            match dx_kcore::runtime::sched::start() {
                Ok(()) => {
                    let _ = writeln!(log, "[+] Scheduler running");
                    #[cfg(feature = "selftest")]
                    report_selftest(&mut log, "Scheduler", sched_test::run());

                    start_smp(hardware, &mut log);
                }
                Err(err) => {
                    let _ = writeln!(log, "[!] Scheduler not started: {err}");
                }
            }
        }
    }

    let _ = if dx_kcore::runtime::power::is_available() {
        writeln!(log, "[+] Power control available")
    } else {
        writeln!(log, "[!] Power control unavailable")
    };


    let keyboard = dx_platform::device::class::keyboard::primary().map(KeyboardStream::new);
    let input: Option<&dyn InputStream> = match (&keyboard, &uart) {
        (Some(keyboard), _) => Some(keyboard),
        (None, Some(uart)) => Some(uart),
        (None, None) => None,
    };
    if let Some(input) = input {
        let _ = writeln!(log, "[+] Shell input: {}", if keyboard.is_some() { "keyboard" } else { "serial port" });
        let mut console = console::Console::new(input, &output);
        console.writeln("Dynamix active");

        shell::run(&mut console, display)
    }

    cpu::hlt_frvr()
}
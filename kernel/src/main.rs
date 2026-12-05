#![no_std]
#![no_main]

//! Dynamix's kernel image.

extern crate alloc;

/// Byte streams (UART, screen, ...) that the console reads from and writes to.
pub mod io;
/// Keyboard input as a byte stream.
pub mod keyboard;
/// Line-oriented console over an input stream and an output stream.
pub mod console;
/// Embedded boot-logo rendering.
pub mod logo;
/// The 8x8 bitmap font used for on-screen text.
pub mod font;
/// Text output on a framebuffer.
pub mod text_display;
/// The command shell.
pub mod shell;
mod global;
pub mod selftest;

use core::fmt::Write;
use core::panic::PanicInfo;

use crate::global::*;

use hal::device::class::framebuffer::Framebuffer;
use hal::mem::addr::{PhysAddr, PhysRange};
use hal::firmware::boot_info::BootInfo;
use hal::arch::cpu;
use selftest::{heap_test, irq_test, sched_test, time_test, timer_test, work_test};

use crate::io::{Broadcast, InputStream, OutputStream, SerialStream, StreamWriter};
use crate::keyboard::KeyboardStream;
use crate::text_display::TextDisplay;

/// Every panic ends up in the HAL's fault reporter, which prints the same
/// report as a CPU exception would (message, location, backtrace) and halts.
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    hal::runtime::fault::panic(info)
}

const DEV_AUTO_SHUTDOWN_MS: Option<u64> = None;
const DEV_HEAP_SELFTEST: bool = true;
const DEV_IRQ_SELFTEST: bool = true;
const DEV_TIME_SELFTEST: bool = true;
const DEV_TIMER_CALLBACK_SELFTEST: bool = true;
const DEV_WORK_SELFTEST: bool = true;
const DEV_SCHED_SELFTEST: bool = true;

/// Prints a self-test verdict.
fn report_selftest<E: core::fmt::Display>(log: &mut impl Write, name: &str, outcome: Result<(), E>) {
    let _ = match outcome {
        Ok(()) => writeln!(log, "[+] {} self-test passed", name),
        Err(why) => writeln!(log, "[!] {} self-test failed: {}", name, why),
    };
}

hal::entry!(kernel_main);

fn kernel_main(boot_info: &'static mut BootInfo<'static>) -> ! {
    // Exceptions must be initialized first
    hal::runtime::fault::init();

    hal::mem::mmu::init().expect("MMU init failed");

    let hardware = boot_info.hardware.as_ref();

    // Map the firmware framebuffer first, so a fault can still be reported on screen
    if let Some(fb) = boot_info.framebuffer {
        let window = PhysRange::new(PhysAddr::new(fb.base()), fb.size());
        if hal::mem::mmu::map_normal_nc(window).is_ok() {
            hal::runtime::fault::set_framebuffer(fb);
        }
    }

    // Physical memory: keep the kernel image and the hardware description
    // out of the free pool.
    let mut reserved = [PhysRange::EMPTY; 2];
    let mut reserved_count = 0;

    let kernel_image = hal::mem::mmu::kernel_image_range();
    if !kernel_image.is_empty() {
        reserved[reserved_count] = kernel_image;
        reserved_count += 1;
    }
    if let Some(range) = boot_info.hardware_reserved_range {
        reserved[reserved_count] = range;
        reserved_count += 1;
    }

    hal::mem::pmm::init(boot_info.memory_regions.as_slice(), &reserved[..reserved_count]).expect("Physical memory manager init failed");

    hal::runtime::sched::init().expect("Scheduler init failed");
    hal::runtime::work::start_worker().expect("Work queue worker failed to start");

    let hardware_init = hardware.map(|hardware| hardware.init());

    // Every device the firmware describes gets its driver here: serial ports,
    // the interrupt controller, clocks, power domains and displays alike. The
    // call is the same on every architecture.
    let device_report = match (hardware, &hardware_init) {
        (Some(hardware), Some(Ok(()))) => Some(hal::device::init(hardware)),
        _ => None,
    };

    // The kernel's output: the console serial port (the first one that was
    // bound) and the display, as text. Either may be missing; whatever is
    // there gets every message from here on.
    let uart = hal::device::class::serial::primary().map(SerialStream);
    let display: Option<&'static dyn Framebuffer> = hal::device::class::framebuffer::primary()
        .or_else(|| hal::runtime::fault::framebuffer().map(|fb| fb as &'static dyn Framebuffer));
    let screen = display.and_then(TextDisplay::new);

    let sinks = [
        uart.as_ref().map(|uart| uart as &dyn OutputStream),
        screen.as_ref().map(|screen| screen as &dyn OutputStream),
    ];
    let output = Broadcast::new(&sinks);
    let mut log = StreamWriter(&output);

    if let (Some(hardware), Some(init)) = (hardware, &hardware_init) {
        let _ = match init {
            Ok(()) => writeln!(log, "[+] Hardware description ready: {}", hardware),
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
    let _ = match hal::mem::pmm::stats() {
        Ok(stats) => writeln!(log, "[+] Physical memory: {} of {} frames free", stats.frames_free, stats.frames_total),
        Err(err) => writeln!(log, "[!] Physical memory manager unavailable: {:?}", err),
    };

    if DEV_HEAP_SELFTEST {
        heap_test::run(&HEAP);
        let _ = writeln!(log, "[+] Kernel heap self-test passed: {:?}", HEAP.stats());
    }

    if DEV_TIME_SELFTEST {
        report_selftest(&mut log, "Timer", time_test::run());
    }

    // The interrupt controller was bound with the rest of the devices above,
    // and the interrupt service started as soon as it was (drivers that use an
    // interrupt, like the keyboard's, needed it during their probe).
    if hal::runtime::interrupts::is_ready() {
        let _ = writeln!(log, "[+] Interrupt controller ready");
        if DEV_IRQ_SELFTEST {
            report_selftest(&mut log, "Interrupt", irq_test::run());
        }
    } else {
        let _ = writeln!(log, "[!] No interrupt controller");
    }

    if DEV_WORK_SELFTEST {
        report_selftest(&mut log, "Work queue", work_test::run());
    }

    #[allow(clippy::collapsible_if)] //false positive
    if let Some(hardware) = hardware {
        if let Err(err) = hardware.enable() {
            let _ = writeln!(log, "[!] Hardware description enable failed: {}", err);
        }
    }

    // The interrupt-driven timers
    if hal::runtime::interrupts::is_ready() {
        let timers_ready = match hal::runtime::timer::init() {
            Ok(()) => {
                let _ = writeln!(log, "[+] Interrupt timer ready");
                true
            }
            Err(err) => {
                let _ = writeln!(log, "[!] Interrupt timer unavailable: {err}");
                false
            }
        };
        cpu::irq_enable();
        if timers_ready && DEV_TIMER_CALLBACK_SELFTEST {
            report_selftest(&mut log, "Timer callback", timer_test::run());
        }

        // From here tasks are preempted: the worker runs beside the shell.
        // Without the timer there is no tick, and the worker would only get
        // the CPU when the main thread blocks, so it is not started at all.
        if timers_ready {
            match hal::runtime::sched::start() {
                Ok(()) => {
                    let _ = writeln!(log, "[+] Scheduler running");
                    if DEV_SCHED_SELFTEST {
                        let outcome = sched_test::run();
                        report_selftest(&mut log, "Scheduler", outcome);
                    }
                }
                Err(err) => {
                    let _ = writeln!(log, "[!] Scheduler not started: {err}");
                }
            }
        }
    }

    let _ = if hal::runtime::power::is_available() {
        writeln!(log, "[+] Power control available")
    } else {
        writeln!(log, "[!] Power control unavailable")
    };

    if let Some(ms) = DEV_AUTO_SHUTDOWN_MS {
        hal::runtime::timer::delay_ms(ms);
        hal::runtime::power::system_off();
    }

    // The shell reads from the keyboard if there is one, else from the serial
    // port.
    let keyboard = hal::device::class::keyboard::primary().map(KeyboardStream::new);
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
#![no_std]
#![no_main]

//! Dynamix's kernel image.

extern crate alloc;

pub mod boot;
pub mod console;
pub mod fault;
pub mod font;
mod global;
pub mod io;
pub mod keyboard;
pub mod output;
pub mod selftest;
pub mod shell;
pub mod storage;
pub mod text_display;

use core::panic::PanicInfo;

use dx_arch::arch::cpu;
use dx_base::firmware::boot_info::BootInfo;
use dx_kcore::runtime::klog::Level;
use dx_platform::device::class::{keyboard as keyboards, serial};

use crate::boot::BootError;
use crate::console::Console;
use crate::io::{InputStream, SerialStream};
use crate::keyboard::KeyboardStream;
use crate::output::status;

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    fault::panic(info)
}

dx_arch::entry!(kernel_main);

fn kernel_main(boot_info: &'static mut BootInfo<'static>) -> ! {
    // Exceptions and the firmware's screen come first, so that a failure in
    // anything below can be reported.
    fault::init();
    let framebuffer_mapped = boot_info.framebuffer.is_none_or(boot::map_firmware_framebuffer);

    boot::init_core(boot_info).unwrap_or_else(boot_failed);

    let hardware = boot_info.hardware.as_ref().ok_or(BootError::NoHardwareDescription).unwrap_or_else(boot_failed);
    boot::init_devices(hardware).unwrap_or_else(boot_failed);

    if !framebuffer_mapped {
        status(Level::Warn, format_args!("Firmware framebuffer could not be mapped"));
    }
    boot::report_memory(boot_info.memory_regions.as_slice().len());
    #[cfg(feature = "selftest")]
    boot::early_selftests();

    boot::start_interrupts(hardware).unwrap_or_else(boot_failed);
    boot::start_scheduler().unwrap_or_else(boot_failed);
    boot::start_secondary_cpus(hardware);
    boot::report_power();
    storage::scan();
    storage::mount_root();

    // The shell reads the keyboard, or else the serial port.
    let keyboard = keyboards::primary().map(KeyboardStream::new);
    let uart = serial::primary().map(SerialStream);
    let (input, name): (&dyn InputStream, _) = match (&keyboard, &uart) {
        (Some(keyboard), _) => (keyboard, "keyboard"),
        (None, Some(uart)) => (uart, "serial port"),
        (None, None) => {
            status(Level::Warn, format_args!("No shell input"));
            cpu::hlt_frvr()
        }
    };
    status(Level::Info, format_args!("Shell input: {name}"));

    let mut console = Console::new(input, &output::OUTPUT);
    console.writeln("Dynamix active");
    shell::run(&mut console)
}

fn boot_failed<T>(error: BootError) -> T {
    panic!("boot failed: {error}")
}

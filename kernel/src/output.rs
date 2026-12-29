//! Where the kernel prints: the serial console and the text screen.

use core::fmt;

use dx_arch::sync::StaticCell;
use dx_base::framebuffer::FirmwareFramebuffer;
use dx_kcore::runtime::console;
use dx_kcore::runtime::klog::{self, Level};
use dx_platform::device::class::framebuffer::{self, Framebuffer};

use crate::io::{OutputStream, SerialStream, StreamWriter};
use crate::text_display::TextDisplay;

/// The boot loader's framebuffer, usable before any driver has bound.
static FIRMWARE: StaticCell<FirmwareFramebuffer> = StaticCell::uninit();
/// The framebuffer the screen was started on.
static FRAMEBUFFER: StaticCell<&'static dyn Framebuffer> = StaticCell::uninit();
static SCREEN: StaticCell<TextDisplay<'static>> = StaticCell::uninit();

/// Everything the kernel prints to, as one stream.
pub struct Output;

pub static OUTPUT: Output = Output;

impl OutputStream for Output {
    fn write_byte(&self, byte: u8) {
        if let Some(serial) = console::get() {
            serial.write_byte(byte);
        }
        if let Some(screen) = SCREEN.get() {
            screen.write_byte(byte);
        }
    }

    fn write_str(&self, text: &str) {
        if let Some(serial) = console::get() {
            SerialStream(serial).write_str(text);
        }
        if let Some(screen) = SCREEN.get() {
            screen.write_str(text);
        }
    }
}

/// A [`fmt::Write`] on [`OUTPUT`].
pub fn writer() -> StreamWriter<'static> {
    StreamWriter(&OUTPUT)
}

/// Prints a boot status line, marked by its level, and keeps it in the kernel log.
pub fn status(level: Level, message: fmt::Arguments<'_>) {
    let mark = if level <= Level::Warn { '!' } else { '+' };
    let _ = fmt::Write::write_fmt(&mut writer(), format_args!("[{mark}] {message}\n"));
    klog::log(&klog::KERNEL, level, message);
}

/// Registers the mapped firmware framebuffer. Fault reports use it from here on.
pub fn set_firmware_framebuffer(framebuffer: FirmwareFramebuffer) {
    FIRMWARE.get_or_init(|| framebuffer);
}

/// Starts the text screen on a driver's framebuffer, or else the firmware's.
pub fn start_screen() {
    let Some(framebuffer) = framebuffer::primary().or_else(firmware_framebuffer) else { return };
    let framebuffer = *FRAMEBUFFER.get_or_init(|| framebuffer);
    if let Some(screen) = TextDisplay::new(framebuffer) {
        SCREEN.get_or_init(|| screen);
    }
}

/// The framebuffer in use, if there is one.
pub fn framebuffer() -> Option<&'static dyn Framebuffer> {
    FRAMEBUFFER.get().copied().or_else(firmware_framebuffer)
}

fn firmware_framebuffer() -> Option<&'static dyn Framebuffer> {
    FIRMWARE.get().map(|framebuffer| framebuffer as &dyn Framebuffer)
}

/// The text screen, for writers that must not wait for it.
pub fn screen_if_free() -> Option<impl fmt::Write> {
    struct IfFree(&'static TextDisplay<'static>);

    impl fmt::Write for IfFree {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            if self.0.try_write_str(text) { Ok(()) } else { Err(fmt::Error) }
        }
    }

    SCREEN.get().map(IfFree)
}

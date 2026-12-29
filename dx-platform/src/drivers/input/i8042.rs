//! PC i8042 keyboard driver.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::interrupt_controller::Irq;
use crate::device::class::keyboard::{self, KeyCode, KeyEvent, Keyboard};
use crate::device::Device;
use dx_kcore::runtime::interrupts::{self, IrqError, IrqHandle, IrqStatus};
use dx_kcore::runtime::queue::{EventQueue, QueueStats};
use dx_arch::sync::IrqSpinLock;
use dx_arch::arch::port::{inb, outb};

const DEFAULT_DATA_PORT: u16 = 0x60;
const DEFAULT_COMMAND_PORT: u16 = 0x64;

/// Status register bits.
const STATUS_OUTPUT_FULL: u8 = 1 << 0;
const STATUS_INPUT_FULL: u8 = 1 << 1;
const STATUS_AUX_DATA: u8 = 1 << 5;
const STATUS_ERROR: u8 = (1 << 6) | (1 << 7); // timeout, parity

/// Controller commands.
const CMD_READ_CONFIG: u8 = 0x20;
const CMD_WRITE_CONFIG: u8 = 0x60;
const CMD_DISABLE_KEYBOARD: u8 = 0xAD;
const CMD_ENABLE_KEYBOARD: u8 = 0xAE;

/// Configuration byte bits.
const CONFIG_KEYBOARD_IRQ: u8 = 1 << 0;
const CONFIG_KEYBOARD_CLOCK_OFF: u8 = 1 << 4;
const CONFIG_TRANSLATION: u8 = 1 << 6;

/// Keyboard command: start sending scancodes.
const KEYBOARD_ENABLE_SCANNING: u8 = 0xF4;

/// Status polls before giving up on the controller.
const POLL_LIMIT: u32 = 50_000;
/// Maximum bytes read per drain.
const DRAIN_LIMIT: usize = 64;
/// Buffered keyboard events.
const EVENT_QUEUE_SIZE: usize = 64;

/// State of a multi-byte scancode sequence.
#[derive(Clone, Copy)]
enum Prefix {
    None,
    /// After `0xE0`: the next byte names an extended key.
    Extended,
    /// Inside the Pause key's sequence: this many bytes still to ignore.
    Pause(u8),
}

struct I8042 {
    data: u16,
    command: u16,
    irq_driven: AtomicBool,
    prefix: IrqSpinLock<Prefix>,
    events: EventQueue<KeyEvent, EVENT_QUEUE_SIZE>,
}

impl I8042 {
    fn new(data: u16, command: u16) -> Self {
        Self { data, command, irq_driven: AtomicBool::new(false), prefix: IrqSpinLock::new(Prefix::None), events: EventQueue::new(KeyEvent::NONE) }
    }

    fn status(&self) -> u8 {
        // SAFETY: this is the configured controller command/status port.
        unsafe { inb(self.command) }
    }

    fn read_data(&self) -> u8 {
        // SAFETY: this is the configured controller data port.
        unsafe { inb(self.data) }
    }

    fn wait_input_clear(&self) -> Result<(), ProbeError> {
        for _ in 0..POLL_LIMIT {
            if self.status() & STATUS_INPUT_FULL == 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(ProbeError::NotPresent)
    }

    fn write_command(&self, command: u8) -> Result<(), ProbeError> {
        self.wait_input_clear()?;
        // SAFETY: this is the configured controller command/status port.
        unsafe { outb(self.command, command) };
        Ok(())
    }

    fn write_data(&self, byte: u8) -> Result<(), ProbeError> {
        self.wait_input_clear()?;
        // SAFETY: this is the configured controller data port.
        unsafe { outb(self.data, byte) };
        Ok(())
    }

    fn read_response(&self) -> Result<u8, ProbeError> {
        for _ in 0..POLL_LIMIT {
            if self.status() & STATUS_OUTPUT_FULL != 0 {
                return Ok(self.read_data());
            }
            core::hint::spin_loop();
        }
        Err(ProbeError::NotPresent)
    }

    /// Discards buffered controller output.
    fn flush(&self) {
        for _ in 0..DRAIN_LIMIT {
            if self.status() & STATUS_OUTPUT_FULL == 0 {
                break;
            }
            self.read_data();
        }
    }

    /// Enables the keyboard port, set-1 translation, and optional interrupts.
    fn configure(&self, interrupts: bool) -> Result<(), ProbeError> {
        self.write_command(CMD_DISABLE_KEYBOARD)?;
        self.flush();

        self.write_command(CMD_READ_CONFIG)?;
        let mut config = self.read_response()?;
        config |= CONFIG_TRANSLATION;
        config &= !CONFIG_KEYBOARD_CLOCK_OFF;
        if interrupts {
            config |= CONFIG_KEYBOARD_IRQ;
        } else {
            config &= !CONFIG_KEYBOARD_IRQ;
        }
        self.write_command(CMD_WRITE_CONFIG)?;
        self.write_data(config)?;

        self.write_command(CMD_ENABLE_KEYBOARD)?;

        // Ensure scanning is enabled; ignore a missing acknowledgement.
        if self.write_data(KEYBOARD_ENABLE_SCANNING).is_ok() {
            let _ = self.read_response();
        }
        Ok(())
    }

    /// Drains and decodes available keyboard bytes. Returns the bytes read.
    fn drain(&self) -> usize {
        let mut count = 0;
        for _ in 0..DRAIN_LIMIT {
            let status = self.status();
            if status & STATUS_OUTPUT_FULL == 0 {
                break;
            }
            let byte = self.read_data();
            count += 1;
            // Ignore mouse data and bytes with parity or timeout errors.
            if status & (STATUS_AUX_DATA | STATUS_ERROR) != 0 {
                continue;
            }
            if let Some(event) = self.decode(byte) {
                self.events.push(event);
            }
        }
        count
    }

    /// Feeds one scancode set 1 byte to the decoder.
    fn decode(&self, byte: u8) -> Option<KeyEvent> {
        let mut prefix = self.prefix.lock();
        let code = match *prefix {
            Prefix::Pause(remaining) => {
                *prefix = if remaining > 1 { Prefix::Pause(remaining - 1) } else { Prefix::None };
                return None;
            }
            Prefix::Extended => {
                *prefix = Prefix::None;
                extended(byte & 0x7F)?
            }
            Prefix::None => match byte {
                0xE0 => {
                    *prefix = Prefix::Extended;
                    return None;
                }
                // Pause sends `E1 1D 45`, then repeats it with release bits set.
                0xE1 => {
                    *prefix = Prefix::Pause(2);
                    return None;
                }
                // Set 1's main block matches Linux key codes; ignore unmapped keys and replies.
                _ => match byte & 0x7F {
                    0 | 0x59..=0x7F => return None,
                    code => KeyCode(u16::from(code)),
                },
            },
        };
        Some(KeyEvent { code, pressed: byte & 0x80 == 0 })
    }
}

/// Decodes keys after `0xE0`, ignoring the fake shifts used by some keyboards.
fn extended(code: u8) -> Option<KeyCode> {
    Some(match code {
        0x1C => KeyCode::KP_ENTER,
        0x1D => KeyCode::RIGHT_CTRL,
        0x35 => KeyCode::KP_SLASH,
        0x38 => KeyCode::RIGHT_ALT,
        0x47 => KeyCode::HOME,
        0x48 => KeyCode::UP,
        0x49 => KeyCode::PAGE_UP,
        0x4B => KeyCode::LEFT,
        0x4D => KeyCode::RIGHT,
        0x4F => KeyCode::END,
        0x50 => KeyCode::DOWN,
        0x51 => KeyCode::PAGE_DOWN,
        0x52 => KeyCode::INSERT,
        0x53 => KeyCode::DELETE,
        0x5B => KeyCode::LEFT_META,
        0x5C => KeyCode::RIGHT_META,
        _ => return None,
    })
}

impl I8042 {
    /// Whether reads must poll because no interrupt is available.
    fn needs_polling(&self) -> bool {
        !self.irq_driven.load(Ordering::Acquire)
    }
}

impl Keyboard for I8042 {
    fn read_event(&self) -> KeyEvent {
        self.events.wait_pop(self.needs_polling(), || {
            self.drain();
        })
    }

    fn try_read_event(&self) -> Option<KeyEvent> {
        if self.needs_polling() {
            self.drain();
        }
        self.events.pop()
    }

    fn stats(&self) -> QueueStats {
        self.events.stats()
    }
}

/// Hooks IRQ 1 to `keyboard`.
fn hook_irq(dev: &Device, keyboard: &'static I8042) -> Result<IrqHandle, ProbeError> {
    // ACPI names ISA lines; the MADT and APIC provide their actual wiring.
    let line = dev
        .irq(0)
        .ok()
        .and_then(|spec| u8::try_from(spec.irq.number()).ok())
        .filter(|line| *line < 16)
        .unwrap_or(1);
    let wiring = interrupts::isa_irq(line).ok_or(ProbeError::NotPresent)?;

    let on_irq = move |_irq: Irq| if keyboard.drain() > 0 { IrqStatus::Handled } else { IrqStatus::NotMine };
    interrupts::request_irq(wiring.irq, wiring.trigger, wiring.polarity, on_irq).map_err(|error| match error {
        IrqError::NoController => ProbeError::Defer,
        _ => ProbeError::InitFailed,
    })
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    // Wait for the interrupt service to be ready before probing.
    if !interrupts::is_ready() {
        return Err(ProbeError::Defer);
    }

    let data = dev.io(0).map_or(DEFAULT_DATA_PORT, |ports| ports.base());
    let command = dev.io(1).map_or(DEFAULT_COMMAND_PORT, |ports| ports.base());

    let controller = I8042::new(data, command);
    // A floating bus reads as all ones.
    if controller.status() == 0xFF {
        return Err(ProbeError::NotPresent);
    }
    let keyboard: &'static I8042 = Box::leak(Box::new(controller));

    // Fall back to polling if no usable interrupt is available.
    let handle = match hook_irq(dev, keyboard) {
        Ok(handle) => Some(handle),
        Err(ProbeError::Defer) => return Err(ProbeError::Defer),
        Err(_) => None,
    };

    if let Err(error) = keyboard.configure(handle.is_some()) {
        if let Some(handle) = handle {
            let _ = interrupts::unregister(handle);
        }
        return Err(error);
    }
    keyboard.irq_driven.store(handle.is_some(), Ordering::Release);

    keyboard::register_static(dev, keyboard);
    Ok(())
}

// Common ACPI IDs for PC keyboards.
driver! {
    name: "i8042-keyboard",
    matches: [
        Match::Acpi("PNP0303"),
        Match::Acpi("PNP030B"),
        Match::Acpi("PNP0301"),
        Match::Acpi("PNP0300"),
    ],
    probe: probe,
}

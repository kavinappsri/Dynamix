//! Interrupt-driven receive for UARTs.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::{Device, provider};
use dx_kcore::runtime::interrupts::{self, IrqError, IrqStatus};
use dx_kcore::runtime::queue::EventQueue;

const ID: &str = "dynamix,uart-rx";
/// Received bytes nothing has read yet.
const BUFFER_SIZE: usize = 256;

/// The received bytes of one port.
pub struct RxBuffer {
    bytes: EventQueue<u8, BUFFER_SIZE>,
    irq_driven: AtomicBool,
}

impl RxBuffer {
    pub const fn new() -> Self {
        Self { bytes: EventQueue::new(0), irq_driven: AtomicBool::new(false) }
    }

    /// Adds a received byte; it is dropped if the buffer is full.
    pub fn push(&self, byte: u8) {
        self.bytes.push(byte);
    }

    /// Blocks until there is a byte. `drain` moves bytes from the hardware into
    /// the buffer, and is only called while the port has no interrupt.
    pub fn wait(&self, drain: impl FnMut()) -> u8 {
        self.bytes.wait_pop(!self.irq_driven.load(Ordering::Acquire), drain)
    }
}

impl Default for RxBuffer {
    fn default() -> Self {
        Self::new()
    }
}

/// A UART that can interrupt when it receives.
pub trait InterruptReceiver: Sync {
    fn receive_buffer(&self) -> &RxBuffer;

    /// Makes the device assert its interrupt for received bytes.
    fn enable_receive_interrupt(&self);

    /// Takes the received bytes, if this device raised the interrupt.
    fn handle_interrupt(&self) -> IrqStatus;
}

/// What the parent device provides to its child.
struct Port(&'static dyn InterruptReceiver);

/// Asks for `uart`, the port on `device`, to be made interrupt-driven.
pub fn offer(device: &'static Device, uart: &'static dyn InterruptReceiver) {
    provider::register(device, Port(uart));
    device.spawn("uart-rx", &[ID], &[]);
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    if !interrupts::is_ready() {
        return Err(ProbeError::Defer);
    }
    let parent = dev.parent().ok_or(ProbeError::Firmware)?;
    let uart = provider::get::<Port>(parent)?.0;

    let mut spec = parent.irq(0)?;
    // ACPI names an ISA line; the MADT and APIC provide its actual wiring.
    if parent.acpi().is_some() {
        let line = u8::try_from(spec.irq.number()).ok().filter(|line| *line < 16);
        if let Some(wiring) = line.and_then(interrupts::isa_irq) {
            spec = wiring;
        }
    }

    let handler = move |_| uart.handle_interrupt();
    interrupts::request_irq(spec.irq, spec.trigger, spec.polarity, handler).map_err(|error| match error {
        IrqError::NoController => ProbeError::Defer,
        _ => ProbeError::InitFailed,
    })?;

    // In this order: once the device interrupts, readers no longer poll.
    uart.receive_buffer().irq_driven.store(true, Ordering::Release);
    uart.enable_receive_interrupt();
    Ok(())
}

driver! {
    name: "uart-rx",
    matches: [Match::Spawned(ID)],
    probe: probe,
}

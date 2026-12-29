//! ARM PrimeCell PL011 serial driver.
//!
//! Transmit is polled. Receive is polled until [`uart_rx`] hooks the interrupt.

use alloc::boxed::Box;

use crate::device::class::serial::Serial;
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::serial;
use crate::device::Device;
use crate::drivers::uart_rx::{self, InterruptReceiver, RxBuffer};
use dx_base::util::mmio::Mmio;
use dx_kcore::runtime::interrupts::IrqStatus;

/// A PL011 UART whose registers are directly mapped into the address space.
pub struct Pl011Uart {
    registers: Mmio,
    received: RxBuffer,
}

impl Pl011Uart {
    const DATA: usize = 0x00;
    const FLAG: usize = 0x18;
    const FLAG_RECEIVE_EMPTY: u32 = 1 << 4;
    const FLAG_TRANSMIT_FULL: u32 = 1 << 5;
    const FIFO_LEVEL: usize = 0x34;
    const INTERRUPT_MASK: usize = 0x38;
    const MASKED_STATUS: usize = 0x40;
    const INTERRUPT_CLEAR: usize = 0x44;
    /// The receive FIFO reached its trigger level.
    const INTERRUPT_RECEIVE: u32 = 1 << 4;
    /// Bytes are waiting below the trigger level and no more have arrived.
    const INTERRUPT_TIMEOUT: u32 = 1 << 6;
    /// Framing, parity and break errors in `DATA`.
    const DATA_ERRORS: u32 = 0b111 << 8;
    /// Bytes taken per drain, so a stuck line cannot hang the handler.
    const DRAIN_LIMIT: usize = 64;

    /// Creates a UART from its register window.
    pub const fn new(registers: Mmio) -> Self {
        Self { registers, received: RxBuffer::new() }
    }

    /// Moves what the FIFO holds into the receive buffer.
    fn drain(&self) {
        for _ in 0..Self::DRAIN_LIMIT {
            if self.registers.read32(Self::FLAG) & Self::FLAG_RECEIVE_EMPTY != 0 {
                break;
            }
            let data = self.registers.read32(Self::DATA);
            if data & Self::DATA_ERRORS == 0 {
                self.received.push(data as u8);
            }
        }
    }
}

impl InterruptReceiver for Pl011Uart {
    fn receive_buffer(&self) -> &RxBuffer {
        &self.received
    }

    fn enable_receive_interrupt(&self) {
        // Interrupt at 1/8 full, the earliest, to leave room while it is served.
        let levels = self.registers.read32(Self::FIFO_LEVEL);
        self.registers.write32(Self::FIFO_LEVEL, levels & !(0b111 << 3));
        let mask = self.registers.read32(Self::INTERRUPT_MASK);
        self.registers.write32(Self::INTERRUPT_MASK, mask | Self::INTERRUPT_RECEIVE | Self::INTERRUPT_TIMEOUT);
    }

    fn handle_interrupt(&self) -> IrqStatus {
        let pending = self.registers.read32(Self::MASKED_STATUS)
            & (Self::INTERRUPT_RECEIVE | Self::INTERRUPT_TIMEOUT);
        if pending == 0 {
            return IrqStatus::NotMine;
        }
        // Cleared first, so a byte arriving during the drain raises it again.
        self.registers.write32(Self::INTERRUPT_CLEAR, pending);
        self.drain();
        IrqStatus::Handled
    }
}

impl Serial for Pl011Uart {
    /// Polls until the transmit FIFO has capacity, then transmits `byte`.
    fn write_byte(&self, byte: u8) {
        while self.registers.read32(Self::FLAG) & Self::FLAG_TRANSMIT_FULL != 0 {
            core::hint::spin_loop();
        }
        self.registers.write32(Self::DATA, u32::from(byte));
    }

    /// Blocks until a byte has been received.
    fn read_byte(&self) -> u8 {
        self.received.wait(|| self.drain())
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let registers = dev.mem(0)?.mmio();
    let uart: &'static Pl011Uart = Box::leak(Box::new(Pl011Uart::new(registers)));
    serial::register_static(dev, uart);
    // A port whose interrupt is not described stays polled.
    if dev.fdt().is_some_and(|node| node.property("interrupts").is_some()) {
        uart_rx::offer(dev, uart);
    }
    Ok(())
}

driver! {
    name: "pl011",
    matches: [Match::Fdt("arm,pl011")],
    probe: probe,
}

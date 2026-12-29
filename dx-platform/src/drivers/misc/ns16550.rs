//! 16550-compatible UART over x86 port I/O (the PC's COM ports).
//!
//! Transmit is polled. Receive is polled until [`uart_rx`] hooks the interrupt.

use alloc::boxed::Box;

use crate::device::class::serial::Serial;
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::serial;
use crate::device::{Device, IoPorts};
use crate::drivers::uart_rx::{self, InterruptReceiver, RxBuffer};
use dx_arch::arch::port::{inb, outb};
use dx_kcore::runtime::interrupts::IrqStatus;

/// Bounds transmit polling so a missing UART cannot hang panic output.
const TX_POLL_LIMIT: u32 = 100_000;

/// A 16550 UART whose registers sit in I/O port space.
pub struct Ns16550 {
    base: u16,
    received: RxBuffer,
}

impl Ns16550 {
    const DATA: u16 = 0; // RBR / THR (DLL while DLAB is set)
    const INTERRUPT_ENABLE: u16 = 1; // IER (DLM while DLAB is set)
    const FIFO_CONTROL: u16 = 2;
    const INTERRUPT_ID: u16 = 2; // read side of FCR
    const LINE_CONTROL: u16 = 3;
    const MODEM_CONTROL: u16 = 4;
    const LINE_STATUS: u16 = 5;
    const SCRATCH: u16 = 7;

    const LSR_DATA_READY: u8 = 1 << 0;
    const LSR_TX_EMPTY: u8 = 1 << 5;
    /// Parity, framing and break errors.
    const LSR_ERRORS: u8 = 0b111 << 2;
    const IER_RECEIVE: u8 = 1 << 0;
    /// Set in `INTERRUPT_ID` when nothing is pending.
    const IIR_NONE: u8 = 1 << 0;
    /// Bytes taken per drain, so a stuck line cannot hang the handler.
    const DRAIN_LIMIT: usize = 64;

    /// Creates a UART from the I/O ports the firmware gave it.
    pub const fn new(ports: IoPorts) -> Self {
        Self { base: ports.base(), received: RxBuffer::new() }
    }

    /// Whether something that behaves like a 16550 answers at these ports.
    fn present(&self) -> bool {
        unsafe {
            outb(self.base + Self::SCRATCH, 0xA5);
            if inb(self.base + Self::SCRATCH) != 0xA5 {
                return false;
            }
            outb(self.base + Self::SCRATCH, 0x5A);
            inb(self.base + Self::SCRATCH) == 0x5A
        }
    }

    /// Moves what the FIFO holds into the receive buffer.
    fn drain(&self) {
        for _ in 0..Self::DRAIN_LIMIT {
            // SAFETY: these are this UART's status and data ports.
            let status = unsafe { inb(self.base + Self::LINE_STATUS) };
            if status & Self::LSR_DATA_READY == 0 {
                break;
            }
            // SAFETY: as above.
            let byte = unsafe { inb(self.base + Self::DATA) };
            if status & Self::LSR_ERRORS == 0 {
                self.received.push(byte);
            }
        }
    }

    /// 115200 8N1, FIFOs on, interrupts off.
    fn configure(&self) {
        unsafe {
            outb(self.base + Self::INTERRUPT_ENABLE, 0x00);
            outb(self.base + Self::LINE_CONTROL, 0x80); // DLAB on
            outb(self.base + Self::DATA, 0x01); // divisor 1 -> 115200 baud
            outb(self.base + Self::INTERRUPT_ENABLE, 0x00);
            outb(self.base + Self::LINE_CONTROL, 0x03); // 8 bits, no parity, 1 stop
            outb(self.base + Self::FIFO_CONTROL, 0xC7); // enable and clear FIFOs
            outb(self.base + Self::MODEM_CONTROL, 0x0B); // DTR, RTS, OUT2
        }
    }
}

impl Serial for Ns16550 {
    /// Waits for the transmitter, then sends `byte`; drops it on timeout.
    fn write_byte(&self, byte: u8) {
        unsafe {
            for _ in 0..TX_POLL_LIMIT {
                if inb(self.base + Self::LINE_STATUS) & Self::LSR_TX_EMPTY != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            outb(self.base + Self::DATA, byte);
        }
    }

    /// Blocks until a byte has been received.
    fn read_byte(&self) -> u8 {
        self.received.wait(|| self.drain())
    }
}

impl InterruptReceiver for Ns16550 {
    fn receive_buffer(&self) -> &RxBuffer {
        &self.received
    }

    fn enable_receive_interrupt(&self) {
        // SAFETY: this UART's interrupt enable port; OUT2 is already set.
        unsafe { outb(self.base + Self::INTERRUPT_ENABLE, Self::IER_RECEIVE) };
    }

    fn handle_interrupt(&self) -> IrqStatus {
        // SAFETY: this UART's interrupt identification port.
        if unsafe { inb(self.base + Self::INTERRUPT_ID) } & Self::IIR_NONE != 0 {
            return IrqStatus::NotMine;
        }
        self.drain();
        IrqStatus::Handled
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let uart = Ns16550::new(dev.io(0)?);
    if !uart.present() {
        return Err(ProbeError::NotPresent);
    }
    uart.configure();
    let uart: &'static Ns16550 = Box::leak(Box::new(uart));
    serial::register_static(dev, uart);
    uart_rx::offer(dev, uart);
    Ok(())
}

// ACPI names a 16550 `PNP0501`.
driver! {
    name: "ns16550",
    matches: [Match::Acpi("PNP0501")],
    probe: probe,
}

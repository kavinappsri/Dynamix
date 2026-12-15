//! DesignWare 8250 UART.

use crate::device::class::serial::Serial;
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::serial;
use crate::device::Device;
use dx_base::util::mmio::Mmio;

pub struct Dw8250Uart {
    base: Mmio,
}

impl Dw8250Uart {

    // Register offsets use 32-bit spacing.
    const REG_RBR: usize = 0x00 << 2;
    const REG_THR: usize = 0x00 << 2;
    const REG_DLL: usize = 0x00 << 2;
    const REG_IER: usize = 0x01 << 2;
    const REG_DLM: usize = 0x01 << 2;
    const REG_FCR: usize = 0x02 << 2;
    const REG_LCR: usize = 0x03 << 2;
    const REG_LSR: usize = 0x05 << 2;
    const REG_USR: usize = 0x1F << 2;


    // Bitmasks
    const LCR_DLAB: u32 = 0x80;
    const LCR_8N1: u32 = 0x03;
    const LSR_DR: u32 = 0x01;
    const LSR_THRE: u32 = 0x20;
    const USR_BUSY: u32 = 0x01;
    const FCR_ENABLE: u32 = 0x01;
    const FCR_CLEAR_RCVR: u32 = 0x02;
    const FCR_CLEAR_XMIT: u32 = 0x04;

    fn wait_idle(&self) {
        let mut timeout = 1_000_000;
        while (self.base.read32(Self::REG_USR) & Self::USR_BUSY) != 0 && timeout > 0 {
            core::hint::spin_loop();
            timeout -= 1;
        }
    }

    pub fn new(registers: Mmio, clk_frq: u32, baud_rate: u32) -> Self {
        let uart = Self { base: registers };

        uart.base.write32(Self::REG_IER, 0x00);

        let effective_baud = if baud_rate == 0 { 115200 } else { baud_rate };
        let divisor = if clk_frq == 0 {
            1
        } else {
            ((clk_frq + (8 * effective_baud)) / (16 * effective_baud)).max(1)
        };

        uart.wait_idle();

        uart.base.write32(Self::REG_LCR, Self::LCR_DLAB);

        uart.base.write32(Self::REG_DLL, divisor & 0xFF);
        uart.base.write32(Self::REG_DLM, (divisor >> 8) & 0xFF);

        uart.wait_idle();

        uart.base.write32(Self::REG_LCR, Self::LCR_8N1);

        uart.base.write32(Self::REG_FCR, Self::FCR_ENABLE | Self::FCR_CLEAR_RCVR | Self::FCR_CLEAR_XMIT);

        uart
    }
}

impl Serial for Dw8250Uart {
    fn write_byte(&self, byte: u8) {
        while (self.base.read32(Self::REG_LSR) & Self::LSR_THRE) == 0 {
            core::hint::spin_loop();
        }
        self.base.write32(Self::REG_THR, byte as u32);
    }

    fn read_byte(&self) -> u8 {
        while (self.base.read32(Self::REG_LSR) & Self::LSR_DR) == 0 {
            core::hint::spin_loop();
        }
        (self.base.read32(Self::REG_RBR) & 0xFF) as u8
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let registers = dev.mem(0)?.mmio();
    let clock_hz = dev
        .fdt()
        .and_then(|node| node.property("clock-frequency")?.as_u32())
        .unwrap_or(24_000_000);

    serial::register(dev, Dw8250Uart::new(registers, clock_hz, 115200));
    Ok(())
}

driver! {
    name: "dw-8250",
    matches: [Match::Fdt("rockchip,serial")],
    probe: probe,
}

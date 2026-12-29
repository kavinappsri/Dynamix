//! Virtio over memory-mapped transports.

use alloc::boxed::Box;

use super::{Handler, Port, Transport, child_of};
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::{Device, Resource, provider};
use dx_base::util::mmio::Mmio;
use dx_kcore::mem::pmm;

const MAGIC: usize = 0x000;
const VERSION: usize = 0x004;
const DEVICE_ID: usize = 0x008;
const DEVICE_FEATURES: usize = 0x010;
const DEVICE_FEATURES_SEL: usize = 0x014;
const DRIVER_FEATURES: usize = 0x020;
const DRIVER_FEATURES_SEL: usize = 0x024;
const GUEST_PAGE_SIZE: usize = 0x028;
const QUEUE_SEL: usize = 0x030;
const QUEUE_NUM_MAX: usize = 0x034;
const QUEUE_NUM: usize = 0x038;
const QUEUE_ALIGN: usize = 0x03C;
const QUEUE_PFN: usize = 0x040;
const QUEUE_READY: usize = 0x044;
const QUEUE_NOTIFY: usize = 0x050;
const INTERRUPT_STATUS: usize = 0x060;
const INTERRUPT_ACK: usize = 0x064;
const STATUS: usize = 0x070;
const QUEUE_DESC_LOW: usize = 0x080;
const QUEUE_DRIVER_LOW: usize = 0x090;
const QUEUE_DEVICE_LOW: usize = 0x0A0;
/// Start of the device-specific configuration space.
const CONFIG: usize = 0x100;

const MAGIC_VALUE: u32 = 0x7472_6976; // "virt"

/// A virtio device's register window.
struct MmioTransport {
    regs: Mmio,
    modern: bool,
}

impl Transport for MmioTransport {
    fn is_modern(&self) -> bool {
        self.modern
    }

    fn status(&self) -> u32 {
        self.regs.read32(STATUS)
    }

    fn set_status(&self, status: u32) {
        self.regs.write32(STATUS, status);
    }

    fn device_features(&self, word: u32) -> u32 {
        self.regs.write32(DEVICE_FEATURES_SEL, word);
        self.regs.read32(DEVICE_FEATURES)
    }

    fn set_driver_features(&self, word: u32, features: u32) {
        // A legacy device has one word, and no need to select it.
        if self.modern {
            self.regs.write32(DRIVER_FEATURES_SEL, word);
        }
        self.regs.write32(DRIVER_FEATURES, features);
    }

    fn prepare_legacy(&self) {
        self.regs.write32(GUEST_PAGE_SIZE, pmm::FRAME_SIZE as u32);
    }

    fn queue_max(&self, index: u16) -> u32 {
        self.regs.write32(QUEUE_SEL, u32::from(index));
        self.regs.read32(QUEUE_NUM_MAX)
    }

    fn setup_queue(&self, index: u16, rings: [u64; 3]) -> Result<(), ProbeError> {
        let regs = self.regs;
        regs.write32(QUEUE_SEL, u32::from(index));
        regs.write32(QUEUE_NUM, u32::from(super::QUEUE_SIZE));
        if self.modern {
            for (offset, address) in [QUEUE_DESC_LOW, QUEUE_DRIVER_LOW, QUEUE_DEVICE_LOW].into_iter().zip(rings) {
                regs.write32(offset, address as u32);
                regs.write32(offset + 4, (address >> 32) as u32);
            }
            regs.write32(QUEUE_READY, 1);
        } else {
            // The rings are at fixed offsets from the descriptor table.
            regs.write32(QUEUE_ALIGN, pmm::FRAME_SIZE as u32);
            regs.write32(QUEUE_PFN, (rings[0] >> 12) as u32);
        }
        Ok(())
    }

    fn notify(&self, queue: u16) {
        self.regs.write32(QUEUE_NOTIFY, u32::from(queue));
    }

    fn ack_interrupt(&self) -> u32 {
        let status = self.regs.read32(INTERRUPT_STATUS);
        if status != 0 {
            self.regs.write32(INTERRUPT_ACK, status);
        }
        status
    }

    fn config(&self) -> Mmio {
        self.regs.offset(CONFIG)
    }

    fn request_irq(&self, child: &'static Device, handler: Handler) -> bool {
        child.request_irq(0, move |_| handler()).is_ok()
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let regs = dev.mem(0)?.mmio();
    if regs.read32(MAGIC) != MAGIC_VALUE {
        return Err(ProbeError::NotPresent);
    }
    let modern = match regs.read32(VERSION) {
        1 => false,
        2 => true,
        _ => return Err(ProbeError::Firmware),
    };

    // Empty QEMU `virt` slots are not probe failures.
    let Some((name, id)) = child_of(regs.read32(DEVICE_ID)) else { return Ok(()) };

    // Defer until the interrupt controller is ready.
    let irq = dev.irq(0)?;
    provider::register(dev, Port(Box::leak(Box::new(MmioTransport { regs, modern }))));
    dev.spawn(name, &[id], &[Resource::Irq(irq)]);
    Ok(())
}

driver! {
    name: "virtio-mmio",
    matches: [Match::Fdt("virtio,mmio")],
    probe: probe,
}

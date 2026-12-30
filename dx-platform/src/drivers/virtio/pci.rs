//! Virtio over PCI, the modern (1.0) interface.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::{Handler, Port, QUEUE_SIZE, Transport, child_of};
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::pci::PciInterrupt;
use crate::device::{Device, provider};
use dx_base::util::mmio::Mmio;
use dx_kcore::runtime::pci;

/// Vendor-specific capability, which virtio uses to locate its registers.
const CAPABILITY_VENDOR: u8 = 0x09;
const CONFIG_COMMON: u8 = 1;
const CONFIG_NOTIFY: u8 = 2;
const CONFIG_DEVICE: u8 = 4;

// Common configuration registers
const DEVICE_FEATURE_SELECT: usize = 0x00;
const DEVICE_FEATURE: usize = 0x04;
const DRIVER_FEATURE_SELECT: usize = 0x08;
const DRIVER_FEATURE: usize = 0x0C;
const MSIX_CONFIG: usize = 0x10;
const NUM_QUEUES: usize = 0x12;
const DEVICE_STATUS: usize = 0x14;
const QUEUE_SELECT: usize = 0x16;
const QUEUE_SIZE_REGISTER: usize = 0x18;
const QUEUE_MSIX_VECTOR: usize = 0x1A;
const QUEUE_ENABLE: usize = 0x1C;
const QUEUE_NOTIFY_OFF: usize = 0x1E;
const QUEUE_DESC: usize = 0x20;
const NO_VECTOR: u16 = 0xFFFF;

/// Queues a driver may set up.
const MAX_QUEUES: usize = 4;

struct PciTransport {
    function: &'static Device,
    common: Mmio,
    notify: Mmio,
    notify_multiplier: u32,
    isr: Mmio,
    device: Mmio,
    /// Where each set-up queue is notified, as an offset into `notify`.
    notify_at: [AtomicU32; MAX_QUEUES],
    /// Bit `n`: queue `n` is set up.
    queues: AtomicU32,
    message_signalled: AtomicBool,
}

impl Transport for PciTransport {
    fn is_modern(&self) -> bool {
        true
    }

    fn status(&self) -> u32 {
        u32::from(self.common.read8(DEVICE_STATUS))
    }

    fn set_status(&self, status: u32) {
        self.common.write8(DEVICE_STATUS, status as u8);
    }

    fn device_features(&self, word: u32) -> u32 {
        self.common.write32(DEVICE_FEATURE_SELECT, word);
        self.common.read32(DEVICE_FEATURE)
    }

    fn set_driver_features(&self, word: u32, features: u32) {
        self.common.write32(DRIVER_FEATURE_SELECT, word);
        self.common.write32(DRIVER_FEATURE, features);
    }

    fn queue_max(&self, index: u16) -> u32 {
        if usize::from(index) >= MAX_QUEUES || index >= self.common.read16(NUM_QUEUES) {
            return 0;
        }
        self.common.write16(QUEUE_SELECT, index);
        u32::from(self.common.read16(QUEUE_SIZE_REGISTER))
    }

    fn setup_queue(&self, index: u16, rings: [u64; 3]) -> Result<(), ProbeError> {
        let slot = self.notify_at.get(usize::from(index)).ok_or(ProbeError::InitFailed)?;
        self.common.write16(QUEUE_SELECT, index);
        self.common.write16(QUEUE_SIZE_REGISTER, QUEUE_SIZE);
        for (number, address) in rings.into_iter().enumerate() {
            let offset = QUEUE_DESC + number * 8;
            self.common.write32(offset, address as u32);
            self.common.write32(offset + 4, (address >> 32) as u32);
        }
        let off = u32::from(self.common.read16(QUEUE_NOTIFY_OFF));
        slot.store(off * self.notify_multiplier, Ordering::Relaxed);
        self.queues.fetch_or(1 << index, Ordering::Release);
        Ok(())
    }

    fn enable_queues(&self) {
        let queues = self.queues.load(Ordering::Acquire);
        for index in 0..MAX_QUEUES as u16 {
            if queues & (1 << index) != 0 {
                self.common.write16(QUEUE_SELECT, index);
                if self.message_signalled.load(Ordering::Acquire) {
                    self.common.write16(QUEUE_MSIX_VECTOR, 0);
                }
                self.common.write16(QUEUE_ENABLE, 1);
            }
        }
    }

    fn notify(&self, queue: u16) {
        if let Some(at) = self.notify_at.get(usize::from(queue)) {
            self.notify.write16(at.load(Ordering::Relaxed) as usize, queue);
        }
    }

    fn ack_interrupt(&self) -> u32 {
        // A message is ours alone and has no status to read.
        if self.message_signalled.load(Ordering::Acquire) {
            1
        } else {
            u32::from(self.isr.read8(0))
        }
    }

    fn config(&self) -> Mmio {
        self.device
    }

    fn request_irq(&self, _child: &'static Device, handler: Handler) -> bool {
        match self.function.pci_request_irq(move |_| handler()) {
            Ok(PciInterrupt::MessageX) => {
                // Configuration changes are not listened for.
                self.common.write16(MSIX_CONFIG, NO_VECTOR);
                self.message_signalled.store(true, Ordering::Release);
                true
            }
            Ok(PciInterrupt::Line) => true,
            // Virtio only defines MSI-X and INTx, so poll.
            Ok(PciInterrupt::Message) | Err(_) => false,
        }
    }
}

/// The register blocks the capabilities point at, and the notify multiplier.
fn find_registers(dev: &'static Device) -> Result<([Mmio; 4], u32), ProbeError> {
    let address = dev.pci().ok_or(ProbeError::Firmware)?.address;
    let read8 = |at| pci::read8(address, at).map_err(|_| ProbeError::InitFailed);
    let read32 = |at| pci::read32(address, at).map_err(|_| ProbeError::InitFailed);

    let mut blocks = [None; 4];
    let mut multiplier = 0;
    for (id, at) in dev.pci_capabilities() {
        if id != CAPABILITY_VENDOR {
            continue;
        }
        let kind = read8(at + 3)?;
        if !(CONFIG_COMMON..=CONFIG_DEVICE).contains(&kind) {
            continue;
        }
        // The first capability of a kind is the preferred one.
        let slot = &mut blocks[usize::from(kind - CONFIG_COMMON)];
        if slot.is_some() {
            continue;
        }
        let bar = usize::from(read8(at + 4)?);
        let offset = read32(at + 8)? as usize;
        // An I/O BAR cannot be mapped; a later capability may offer memory.
        let Ok(window) = dev.pci_bar(bar) else { continue };
        if offset >= window.len() {
            return Err(ProbeError::Firmware);
        }
        *slot = Some(window.mmio().offset(offset));
        if kind == CONFIG_NOTIFY {
            multiplier = read32(at + 16)?;
        }
    }
    let [Some(common), Some(notify), Some(isr), Some(device)] = blocks else {
        return Err(ProbeError::MissingResource);
    };
    Ok(([common, notify, isr, device], multiplier))
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    // 0x1040 plus the virtio device kind. A transitional block device keeps its
    // old id, and offers the modern interface too.
    let kind = dev.pci().map(|function| match function.device {
        0x1001 => 2,
        id => u32::from(id.wrapping_sub(0x1040)),
    });
    let Some((name, id)) = kind.and_then(child_of) else { return Err(ProbeError::NotPresent) };

    // The BARs answer only once decoding is on.
    dev.pci_enable()?;
    let ([common, notify, isr, device], notify_multiplier) = find_registers(dev)?;
    let transport = Box::leak(Box::new(PciTransport {
        function: dev,
        common,
        notify,
        notify_multiplier,
        isr,
        device,
        notify_at: [const { AtomicU32::new(0) }; MAX_QUEUES],
        queues: AtomicU32::new(0),
        message_signalled: AtomicBool::new(false),
    }));
    provider::register(dev, Port(transport));
    dev.spawn(name, &[id], &[]);
    Ok(())
}

driver! {
    name: "virtio-pci",
    matches: [
        Match::Pci("pci:1af4:1042"),
        Match::Pci("pci:1af4:1001"),
        Match::Pci("pci:1af4:1052"),
    ],
    probe: probe,
}

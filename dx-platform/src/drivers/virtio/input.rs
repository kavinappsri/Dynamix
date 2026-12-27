//! virtio-input: QEMU's `-device virtio-keyboard-device`.

use dx_base::mem::addr::{PhysAddr, VirtAddr};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, Ordering};

use super::{CONFIG, QUEUE_SIZE, Queue, Transport};
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::keyboard::{self, KeyCode, KeyEvent, Keyboard};
use crate::device::Device;
use dx_kcore::runtime::interrupts::{self, IrqStatus};
use crate::device::provider;
use dx_kcore::runtime::queue::{EventQueue, QueueStats};

const EVENT_SIZE: usize = 8;
/// Buffered keyboard events.
const EVENT_QUEUE_SIZE: usize = 64;
const EV_KEY: u16 = 1;

/// Config space: ask which codes of an event type the device can send.
const CONFIG_SELECT: usize = CONFIG;
const CONFIG_SUBSELECT: usize = CONFIG + 1;
const CONFIG_SIZE: usize = CONFIG + 2;
const CONFIG_BITMAP: usize = CONFIG + 8;
const CONFIG_EV_BITS: u8 = 0x11;
const KEY_A: usize = 30;

struct VirtioKeyboard {
    transport: Transport,
    queue: Queue,
    /// Address of the buffers the device writes its events into.
    buffers: VirtAddr,
    irq_driven: AtomicBool,
    events: EventQueue<KeyEvent, EVENT_QUEUE_SIZE>,
}

impl VirtioKeyboard {
    /// Whether reads must poll because no interrupt is available.
    fn needs_polling(&self) -> bool {
        !self.irq_driven.load(Ordering::Acquire)
    }

    fn poll(&self) {
        self.transport.ack_interrupt();
        self.service();
    }

    /// Queues completed events and returns their buffers to the device.
    fn service(&self) {
        let mut recycled = false;
        while let Some((id, _len)) = self.queue.pop_used() {
            let at = self.buffers.as_usize() + usize::from(id) * EVENT_SIZE;
            // SAFETY: `at` is one of our event buffers, which the device has
            // just finished writing.
            let (kind, code, value) = unsafe {
                (
                    (at as *const u16).read_volatile(),
                    ((at + 2) as *const u16).read_volatile(),
                    ((at + 4) as *const u32).read_volatile(),
                )
            };
            if kind == EV_KEY {
                self.events.push(KeyEvent { code: KeyCode(code), pressed: value != 0 });
            }
            self.queue.submit(id);
            recycled = true;
        }
        if recycled {
            self.queue.notify(&self.transport);
        }
    }
}

impl Keyboard for VirtioKeyboard {
    fn read_event(&self) -> KeyEvent {
        self.events.wait_pop(self.needs_polling(), || self.poll())
    }

    fn try_read_event(&self) -> Option<KeyEvent> {
        if self.needs_polling() {
            self.poll();
        }
        self.events.pop()
    }

    fn stats(&self) -> QueueStats {
        self.events.stats()
    }
}

fn on_irq(keyboard: &VirtioKeyboard) -> IrqStatus {
    if keyboard.transport.ack_interrupt() == 0 {
        return IrqStatus::NotMine;
    }
    keyboard.service();
    IrqStatus::Handled
}

/// Checks whether the device supports letter keys.
fn is_keyboard(transport: &Transport) -> bool {
    let regs = transport.regs();
    regs.write8(CONFIG_SELECT, CONFIG_EV_BITS);
    regs.write8(CONFIG_SUBSELECT, EV_KEY as u8);
    let size = usize::from(regs.read8(CONFIG_SIZE));
    let byte = KEY_A / 8;
    size > byte && regs.read8(CONFIG_BITMAP + byte) & (1 << (KEY_A % 8)) != 0
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    if !interrupts::is_ready() {
        return Err(ProbeError::Defer);
    }
    let transport: Transport = *provider::get::<Transport>(dev.parent().ok_or(ProbeError::Firmware)?)?;

    transport.begin()?;
    if !is_keyboard(&transport) {
        transport.reset();
        return Err(ProbeError::NotPresent);
    }
    let queue = Queue::new(&transport, 0).inspect_err(|_| transport.fail())?;

    let (buffers, device_buffers) = queue.scratch();
    for id in 0..QUEUE_SIZE {
        let buffer = PhysAddr::new(device_buffers.as_usize() + usize::from(id) * EVENT_SIZE);
        queue.set_device_buffer(id, buffer, EVENT_SIZE as u32);
        queue.submit(id);
    }

    let keyboard: &'static VirtioKeyboard =
        Box::leak(Box::new(VirtioKeyboard {
            transport,
            queue,
            buffers,
            irq_driven: AtomicBool::new(false),
            events: EventQueue::new(KeyEvent::NONE),
        }));

    // Fall back to polling if no usable interrupt is available.
    if dev.request_irq(0, move |_irq| on_irq(keyboard)).is_ok() {
        keyboard.irq_driven.store(true, Ordering::Release);
    }

    transport.finish();
    keyboard.queue.notify(&transport);

    keyboard::register_static(dev, keyboard);
    Ok(())
}

driver! {
    name: "virtio-input",
    matches: [Match::Spawned("virtio,input")],
    probe: probe,
}

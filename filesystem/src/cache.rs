//! A write-through block cache with byte addressing.

use alloc::vec;
use alloc::vec::Vec;

use crate::block::{BlockDevice, BlockError};
use crate::sync::Mutex;

struct Slot {
    block: u64,
    /// When the slot was last used.
    used: u64,
    data: Vec<u8>,
}

struct Slots {
    slots: Vec<Slot>,
    clock: u64,
}

pub struct Cache {
    device: &'static dyn BlockDevice,
    capacity: usize,
    slots: Mutex<Slots>,
}

impl Cache {
    /// Caches up to `capacity` blocks (at least one) of `device`.
    pub fn new(device: &'static dyn BlockDevice, capacity: usize) -> Cache {
        Cache { device, capacity: capacity.max(1), slots: Mutex::new(Slots { slots: Vec::new(), clock: 0 }) }
    }

    pub fn device(&self) -> &'static dyn BlockDevice {
        self.device
    }

    /// Fills `buffer` from byte `offset` of the device.
    pub fn read(&self, offset: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check(offset, buffer.len())?;
        let size = self.device.block_size();
        let mut slots = self.slots.lock();
        let mut done = 0;
        while done < buffer.len() {
            let at = offset + done as u64;
            let (block, start) = (at / size as u64, (at % size as u64) as usize);
            let count = (size - start).min(buffer.len() - done);
            let slot = self.load(&mut slots, block)?;
            buffer[done..done + count].copy_from_slice(&slots.slots[slot].data[start..start + count]);
            done += count;
        }
        Ok(())
    }

    /// Writes `data` at byte `offset`, through to the device. Call
    /// [`flush`](Self::flush) to make it durable.
    pub fn write(&self, offset: u64, data: &[u8]) -> Result<(), BlockError> {
        if self.device.is_read_only() {
            return Err(BlockError::ReadOnly);
        }
        self.check(offset, data.len())?;
        let size = self.device.block_size();
        let mut slots = self.slots.lock();
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let (block, start) = (at / size as u64, (at % size as u64) as usize);
            // Whole blocks need no reading first, and go in one request.
            let whole = (data.len() - done) / size * size;
            if start == 0 && whole > 0 {
                let run = block..block + (whole / size) as u64;
                // Dropped first, so a failed write leaves nothing stale.
                slots.slots.retain(|slot| !run.contains(&slot.block));
                self.device.write_blocks(block, &data[done..done + whole])?;
                done += whole;
                continue;
            }
            let count = (size - start).min(data.len() - done);
            let slot = self.load(&mut slots, block)?;
            slots.slots[slot].data[start..start + count].copy_from_slice(&data[done..done + count]);
            if let Err(error) = self.device.write_blocks(block, &slots.slots[slot].data) {
                // What the device holds is now unknown.
                slots.slots.swap_remove(slot);
                return Err(error);
            }
            done += count;
        }
        Ok(())
    }

    pub fn flush(&self) -> Result<(), BlockError> {
        self.device.flush()
    }

    fn check(&self, offset: u64, length: usize) -> Result<(), BlockError> {
        let size = self.device.block_count().saturating_mul(self.device.block_size() as u64);
        match offset.checked_add(length as u64) {
            Some(end) if end <= size => Ok(()),
            _ => Err(BlockError::OutOfRange),
        }
    }

    /// Returns the index of the slot holding `block`, reading it if needed.
    fn load(&self, slots: &mut Slots, block: u64) -> Result<usize, BlockError> {
        slots.clock += 1;
        let now = slots.clock;
        if let Some(index) = slots.slots.iter().position(|slot| slot.block == block) {
            slots.slots[index].used = now;
            return Ok(index);
        }

        let mut data = vec![0; self.device.block_size()];
        self.device.read_blocks(block, &mut data)?;
        let slot = Slot { block, used: now, data };

        if slots.slots.len() < self.capacity {
            slots.slots.push(slot);
            return Ok(slots.slots.len() - 1);
        }
        // Evict the least recently used.
        let mut oldest = 0;
        for (index, candidate) in slots.slots.iter().enumerate() {
            if candidate.used < slots.slots[oldest].used {
                oldest = index;
            }
        }
        slots.slots[oldest] = slot;
        Ok(oldest)
    }
}

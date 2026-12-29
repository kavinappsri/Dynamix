//! PCI configuration space.
//!
//! Accesses go through ECAM, a memory window holding 4 KiB per function, for
//! the buses the platform has described with [`add_ecam`]. On x86, the first 256
//! bytes of segment 0 are also reachable through ports before, or without, that.
//!
//! Registers are accessed at their own width: widening a write would also write
//! back neighbouring write-1-to-clear bits.

use core::fmt;

use dx_arch::arch::mmu;
use dx_arch::sync::IrqSpinLock;
use dx_base::mem::addr::{PhysAddr, PhysRange};
use dx_base::util::error::impl_error;
use dx_base::util::mmio::Mmio;

/// A PCI function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address {
    pub segment: u16,
    pub bus: u8,
    /// 0..32
    pub device: u8,
    /// 0..8
    pub function: u8,
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { segment, bus, device, function } = *self;
        write!(f, "{segment:04x}:{bus:02x}:{device:02x}.{function}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Nothing here reaches this register.
    NoAccess,
    /// Out of range, or not aligned to the access width.
    BadAddress,
    /// The ECAM window could not be mapped.
    Mapping,
    TooManyRegions,
}

impl_error!(Error {
    Self::NoAccess => "PCI configuration space is not reachable",
    Self::BadAddress => "PCI location or register out of range",
    Self::Mapping => "cannot map the PCI configuration window",
    Self::TooManyRegions => "too many PCI configuration windows",
});

/// The ECAM window of a range of buses.
#[derive(Clone, Copy)]
struct Region {
    segment: u16,
    first_bus: u8,
    last_bus: u8,
    /// Where `first_bus` starts.
    base: PhysAddr,
}

const MAX_REGIONS: usize = 8;
const BUS_SIZE: usize = 1 << 20;
const CONFIG_SIZE: u16 = 4096;

static REGIONS: IrqSpinLock<[Option<Region>; MAX_REGIONS]> = IrqSpinLock::new([None; MAX_REGIONS]);

/// Describes the ECAM window of `first_bus..=last_bus`, which starts at `base`.
pub fn add_ecam(segment: u16, first_bus: u8, last_bus: u8, base: PhysAddr) -> Result<(), Error> {
    if first_bus > last_bus {
        return Err(Error::BadAddress);
    }
    let mut regions = REGIONS.lock();
    let slot = regions.iter_mut().find(|slot| slot.is_none()).ok_or(Error::TooManyRegions)?;
    *slot = Some(Region { segment, first_bus, last_bus, base });
    Ok(())
}

fn region_of(address: Address) -> Option<Region> {
    REGIONS.lock().iter().flatten().copied().find(|region| {
        region.segment == address.segment && (region.first_bus..=region.last_bus).contains(&address.bus)
    })
}

/// Where `offset` of `address` is in its ECAM window, if it has one.
fn ecam(address: Address, offset: u16) -> Result<Option<(Mmio, usize)>, Error> {
    let Some(region) = region_of(address) else { return Ok(None) };
    // One bus at a time: a whole window can be 256 MiB.
    let bus = region.base.as_usize() + usize::from(address.bus - region.first_bus) * BUS_SIZE;
    let mapped = mmu::map_device(PhysRange::new(PhysAddr::new(bus), BUS_SIZE)).map_err(|_| Error::Mapping)?;
    let function = (usize::from(address.device) << 15) | (usize::from(address.function) << 12);
    // SAFETY: the bus's configuration window was just mapped as device memory.
    let window = unsafe { Mmio::new(mapped.as_usize()) };
    Ok(Some((window, function + usize::from(offset))))
}

fn check(address: Address, offset: u16, width: u16) -> Result<(), Error> {
    let fits = offset.is_multiple_of(width) && offset <= CONFIG_SIZE - width;
    if fits && address.device < 32 && address.function < 8 {
        Ok(())
    } else {
        Err(Error::BadAddress)
    }
}

macro_rules! accessors {
    ($read:ident, $write:ident, $type:ty, $width:literal) => {
        pub fn $read(address: Address, offset: u16) -> Result<$type, Error> {
            check(address, offset, $width)?;
            match ecam(address, offset)? {
                Some((window, at)) => Ok(window.$read(at)),
                None => legacy::read(address, offset, $width).map(|value| value as $type),
            }
        }

        pub fn $write(address: Address, offset: u16, value: $type) -> Result<(), Error> {
            check(address, offset, $width)?;
            match ecam(address, offset)? {
                Some((window, at)) => {
                    window.$write(at, value);
                    Ok(())
                }
                None => legacy::write(address, offset, $width, u32::from(value)),
            }
        }
    };
}

accessors!(read8, write8, u8, 1);
accessors!(read16, write16, u16, 2);
accessors!(read32, write32, u32, 4);

/// x86 configuration mechanism #1.
#[cfg(target_arch = "x86_64")]
mod legacy {
    use super::{Address, Error};
    use dx_arch::arch::port;
    use dx_arch::sync::IrqSpinLock;

    const CONFIG_ADDRESS: u16 = 0xCF8;
    const CONFIG_DATA: u16 = 0xCFC;

    /// Serializes the address/data port pair.
    static LOCK: IrqSpinLock<()> = IrqSpinLock::new(());

    fn select(address: Address, offset: u16) -> Result<u32, Error> {
        if address.segment != 0 || offset > 0xFF {
            return Err(Error::NoAccess);
        }
        Ok(0x8000_0000
            | u32::from(address.bus) << 16
            | u32::from(address.device) << 11
            | u32::from(address.function) << 8
            | u32::from(offset & 0xFC))
    }

    pub(super) fn read(address: Address, offset: u16, width: u16) -> Result<u32, Error> {
        let select = select(address, offset)?;
        let data = CONFIG_DATA + (offset & 3);
        let _guard = LOCK.lock();
        // SAFETY: the standard configuration ports.
        unsafe {
            port::outl(CONFIG_ADDRESS, select);
            Ok(match width {
                1 => u32::from(port::inb(data)),
                2 => u32::from(port::inw(data)),
                _ => port::inl(data),
            })
        }
    }

    pub(super) fn write(address: Address, offset: u16, width: u16, value: u32) -> Result<(), Error> {
        let select = select(address, offset)?;
        let data = CONFIG_DATA + (offset & 3);
        let _guard = LOCK.lock();
        // SAFETY: the standard configuration ports.
        unsafe {
            port::outl(CONFIG_ADDRESS, select);
            match width {
                1 => port::outb(data, value as u8),
                2 => port::outw(data, value as u16),
                _ => port::outl(data, value),
            }
        }
        Ok(())
    }
}

/// Only ECAM exists here.
#[cfg(not(target_arch = "x86_64"))]
mod legacy {
    use super::{Address, Error};

    pub(super) fn read(_: Address, _: u16, _: u16) -> Result<u32, Error> {
        Err(Error::NoAccess)
    }

    pub(super) fn write(_: Address, _: u16, _: u16, _: u32) -> Result<(), Error> {
        Err(Error::NoAccess)
    }
}

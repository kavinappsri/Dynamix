//! GICv2 and GICv3 common elements

use crate::device::class::interrupt_controller::{Irq, IrqError, IrqSpec, Polarity, Trigger};

pub(super) const SGI_COUNT: u32 = 16;
pub(super) const FIRST_SPI: u32 = 32;
/// Interrupt ids at and above this are special (spurious).
pub(super) const FIRST_SPECIAL_ID: u32 = 1020;
/// Default interrupt priority, more urgent than the priority mask.
pub(super) const DEFAULT_PRIORITY: u32 = 0xA0;
pub(super) const PRIORITY_MASK: u32 = 0xF0;

/// Decodes `<type number flags>` cells. Type 0 is an SPI, type 1 a PPI; the low
/// four flag bits specify polarity and trigger mode. A fourth cell (GICv3 PPI
/// partitions) is ignored.
pub(super) fn translate(cells: &[u32]) -> Result<IrqSpec, IrqError> {
    let &[kind, number, flags, ..] = cells else {
        return Err(IrqError::Unsupported);
    };
    let id = match kind {
        0 => number.checked_add(FIRST_SPI),
        1 => number.checked_add(SGI_COUNT),
        _ => None,
    }
    .ok_or(IrqError::Unsupported)?;

    let (trigger, polarity) = match flags & 0xF {
        0b0001 => (Trigger::Edge, Polarity::ActiveHigh),
        0b0010 => (Trigger::Edge, Polarity::ActiveLow),
        0b0100 => (Trigger::Level, Polarity::ActiveHigh),
        0b1000 => (Trigger::Level, Polarity::ActiveLow),
        _ => return Err(IrqError::Unsupported),
    };
    Ok(IrqSpec { irq: Irq(id), trigger, polarity })
}

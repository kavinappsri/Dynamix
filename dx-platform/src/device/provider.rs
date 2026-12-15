//! Typed instances shared between drivers.

use alloc::boxed::Box;
use core::any::{Any, TypeId};

use crate::device::driver::ProbeError;
use crate::device::{Device, State};
use dx_base::util::append_list::AppendList;

struct Entry {
    device: &'static Device,
    type_id: TypeId,
    instance: &'static (dyn Any + Send + Sync),
}

static PROVIDERS: AppendList<Entry> = AppendList::new();

/// Registers an instance for `device` and returns its permanent reference.
pub fn register<T: Any + Send + Sync>(device: &'static Device, instance: T) -> &'static T {
    let instance: &'static T = Box::leak(Box::new(instance));
    PROVIDERS.push(Entry { device, type_id: TypeId::of::<T>(), instance });
    instance
}

/// Gets the `T` provided by `device`.
pub fn get<T: Any + Send + Sync>(device: &Device) -> Result<&'static T, ProbeError> {
    let wanted = TypeId::of::<T>();
    let found = PROVIDERS
        .iter()
        .find(|entry| entry.device.id() == device.id() && entry.type_id == wanted)
        .and_then(|entry| entry.instance.downcast_ref::<T>());
    if let Some(found) = found {
        return Ok(found);
    }

    match device.state() {
        State::Pending | State::Deferred(_) => Err(ProbeError::Defer),
        State::NoDriver | State::Failed(..) | State::Bound(_) => Err(ProbeError::NotPresent),
    }
}

/// The first `T` registered by any device.
pub fn first<T: Any + Send + Sync>() -> Option<&'static T> {
    let wanted = TypeId::of::<T>();
    PROVIDERS
        .iter()
        .filter(|entry| entry.type_id == wanted)
        .find_map(|entry| entry.instance.downcast_ref::<T>())
}

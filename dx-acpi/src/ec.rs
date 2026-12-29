//! Polling driver for the ACPI embedded controller.
//!
//! TODO: burst mode, GPIO `_GPE`, non-I/O ECDT ports, work-queue overflow,
//! and support for multiple ECs.


use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use acpica_sys as sys;

use super::namespace::{Device, Namespace};
use super::raw::check;
use super::resource::Resource;
use super::table::{Pod, Table, TableKind, read_pod};
use super::AcpiError;
use dx_kcore::runtime::klog::{self, Level, Source};

use dx_arch::sync::StaticCell;
use dx_kcore::runtime::sched::{self, WaitQueue};
use dx_kcore::runtime::timer;
use dx_kcore::runtime::work;
use super::io::{self, Width};

/// Log source for the embedded controller driver.
static EC_LOG: Source = Source::new("ec");

// SAFETY: plain-old-data C struct (a generic address: integers only).
unsafe impl Pod for sys::ACPI_GENERIC_ADDRESS {}

/// ACPI's address space id for the embedded controller (`ACPI_ADR_SPACE_EC`).
const ADDRESS_SPACE_EC: u8 = 3;
/// `SpaceId` of a generic address that is plain I/O ports.
const GAS_SYSTEM_IO: u8 = 1;

/// Handler function codes (`ACPI_READ`, `ACPI_WRITE`); the low bit tells them apart.
const FUNCTION_WRITE: u32 = 1;

const STATUS_OBF: u8 = 0x01;
const STATUS_IBF: u8 = 0x02;
const STATUS_SCI_EVT: u8 = 0x20;

const COMMAND_READ: u8 = 0x80;
const COMMAND_WRITE: u8 = 0x81;
const COMMAND_QUERY: u8 = 0x84;

/// `ACPI_GPE_EDGE_TRIGGERED`: ACPICA clears the status before our handler runs.
const GPE_EDGE_TRIGGERED: u32 = 0x00;

/// Maximum events handled in one pass.
const MAX_EVENTS_PER_PASS: usize = 64;

/// Maximum wait for one EC operation, in nanoseconds.
const WAIT_LIMIT_NS: u64 = 500_000_000;

const REGISTER_COUNT: u64 = 0x100;

/// Maximum EC failures logged.
const MAX_LOGGED_FAILURES: u32 = 8;

struct EcdtKind;

impl TableKind for EcdtKind {
    const SIGNATURE: &'static [u8; 5] = sys::ACPI_SIG_ECDT;
}

/// EC details from the ECDT.
struct Ecdt {
    command: Option<u16>,
    data: Option<u16>,
    gpe: u8,
    path: String,
}

impl Ecdt {
    fn get() -> Option<Self> {
        let table = Table::<EcdtKind>::get(1).ok()?;
        let bytes = table.bytes();
        // The table has a flexible ID, so read its fixed fields individually.
        let control: sys::ACPI_GENERIC_ADDRESS = read_pod(bytes, offset_of!(sys::ACPI_TABLE_ECDT, Control))?;
        let data: sys::ACPI_GENERIC_ADDRESS = read_pod(bytes, offset_of!(sys::ACPI_TABLE_ECDT, Data))?;
        let gpe = *bytes.get(offset_of!(sys::ACPI_TABLE_ECDT, Gpe))?;

        let port = |address: sys::ACPI_GENERIC_ADDRESS| {
            (address.SpaceId == GAS_SYSTEM_IO).then(|| u16::try_from(address.Address).ok()).flatten()
        };
        // The NUL-terminated namespace path follows the fixed fields.
        let id = bytes.get(offset_of!(sys::ACPI_TABLE_ECDT, Id)..)?;
        let id = id.split(|byte| *byte == 0).next()?;

        Some(Self {
            command: port(control),
            data: port(data),
            gpe,
            path: String::from(core::str::from_utf8(id).ok()?),
        })
    }
}

/// The embedded controller, ready to be read and written.
pub struct EmbeddedController {
    device: Device,
    command: u16,
    data: u16,
    gpe: Option<u32>,
    /// Held for one whole transaction
    busy: AtomicBool,
    waiters: WaitQueue,
}

/// Exclusive use of the EC's ports until dropped.
struct Transaction<'a>(&'a EmbeddedController);

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
        self.0.waiters.notify_one();
    }
}

impl EmbeddedController {
    /// The command/status port (usually 0x66).
    pub fn command_port(&self) -> u16 {
        self.command
    }

    /// The data port (usually 0x62).
    pub fn data_port(&self) -> u16 {
        self.data
    }

    /// The GPE the EC raises its events on.
    pub fn gpe(&self) -> Option<u32> {
        self.gpe
    }

    /// Waits for the transaction in progress, if any, and claims the ports.
    ///
    /// A caller that cannot sleep polls for a limited time, since the owner may
    /// be a task it has preempted.
    fn begin(&self) -> Result<Transaction<'_>, AcpiError> {
        let claim = || self.busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok();
        if sched::can_block() {
            self.waiters.wait_until(claim);
        } else {
            let start = timer::now_ns();
            while !claim() {
                if timer::now_ns().wrapping_sub(start) > WAIT_LIMIT_NS {
                    return Err(AcpiError::Timeout);
                }
                core::hint::spin_loop();
            }
        }
        Ok(Transaction(self))
    }

    /// Reads one of the EC's 256 registers.
    pub fn read(&self, register: u8) -> Result<u8, AcpiError> {
        let _transaction = self.begin()?;
        self.flush_output();
        self.wait_input_empty()?;
        self.send_command(COMMAND_READ);
        self.wait_input_empty()?;
        self.send_data(register);
        self.wait_output_full()?;
        Ok(self.receive_data())
    }

    /// Writes one of the EC's 256 registers.
    pub fn write(&self, register: u8, value: u8) -> Result<(), AcpiError> {
        let _transaction = self.begin()?;
        self.flush_output();
        self.wait_input_empty()?;
        self.send_command(COMMAND_WRITE);
        self.wait_input_empty()?;
        self.send_data(register);
        self.wait_input_empty()?;
        self.send_data(value);
        // The EC has taken the value once it empties the input buffer.
        self.wait_input_empty()
    }

    /// Asks the EC which event it wants attention for. `0` means none.
    fn query(&self) -> Result<u8, AcpiError> {
        let _transaction = self.begin()?;
        self.flush_output();
        self.wait_input_empty()?;
        self.send_command(COMMAND_QUERY);
        self.wait_output_full()?;
        Ok(self.receive_data())
    }

    /// Handles every event the EC has queued.
    fn service_events(&self) {
        for _ in 0..MAX_EVENTS_PER_PASS {
            if self.status() & STATUS_SCI_EVT == 0 {
                break;
            }
            let event = match self.query() {
                Ok(0) => break,
                Ok(event) => event,
                Err(err) => {
                    klog::log(&EC_LOG, Level::Warn, format_args!("event query failed: {err}"));
                    break;
                }
            };

            // `_Qxx`, with xx the event number in uppercase hex.
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            let name = [b'_', b'Q', HEX[usize::from(event >> 4)], HEX[usize::from(event & 0xF)]];
            let Ok(name) = core::str::from_utf8(&name) else { break };
            match self.device.evaluate(name) {
                Ok(()) => klog::log(&EC_LOG, Level::Info, format_args!("event {event:#04x}: ran {name}")),
                Err(AcpiError::NotFound) => {
                    klog::log(&EC_LOG, Level::Warn, format_args!("event {event:#04x}: firmware has no {name}"))
                }
                Err(err) => {
                    klog::log(&EC_LOG, Level::Warn, format_args!("event {event:#04x}: {name} failed: {err}"))
                }
            }
        }
    }

    // Without port I/O `init` never makes an `Ec`, so these cannot fail in
    // practice; a failed read looks like an absent device (all ones).

    fn status(&self) -> u8 {
        // SAFETY: the EC's own status port, as firmware described it.
        unsafe { io::port_read(self.command, Width::W8) }.map_or(0xFF, |byte| byte as u8)
    }

    fn send_command(&self, command: u8) {
        // SAFETY: as above.
        let _ = unsafe { io::port_write(self.command, Width::W8, u32::from(command)) };
    }

    fn send_data(&self, byte: u8) {
        // SAFETY: the EC's data port.
        let _ = unsafe { io::port_write(self.data, Width::W8, u32::from(byte)) };
    }

    fn receive_data(&self) -> u8 {
        // SAFETY: as above.
        unsafe { io::port_read(self.data, Width::W8) }.map_or(0xFF, |byte| byte as u8)
    }

    /// Discards stale output before issuing a command.
    fn flush_output(&self) {
        for _ in 0..8 {
            if self.status() & STATUS_OBF == 0 {
                break;
            }
            let _ = self.receive_data();
        }
    }

    fn wait_input_empty(&self) -> Result<(), AcpiError> {
        self.wait(|status| status & STATUS_IBF == 0)
    }

    fn wait_output_full(&self) -> Result<(), AcpiError> {
        self.wait(|status| status & STATUS_OBF != 0)
    }

    /// Polls the status register until `done` likes it, or time runs out.
    fn wait(&self, done: impl Fn(u8) -> bool) -> Result<(), AcpiError> {
        let start = timer::now_ns();
        loop {
            if done(self.status()) {
                return Ok(());
            }
            if timer::now_ns().wrapping_sub(start) > WAIT_LIMIT_NS {
                return Err(AcpiError::Timeout);
            }
            // Other tasks may run while the EC thinks.
            if sched::can_block() {
                sched::yield_now();
            } else {
                core::hint::spin_loop();
            }
        }
    }
}

static EC: StaticCell<EmbeddedController> = StaticCell::uninit();

/// The embedded controller, if one was found and its handler installed.
pub fn get() -> Option<&'static EmbeddedController> {
    EC.get()
}

static FAILURES: AtomicU32 = AtomicU32::new(0);

/// Set when the GPE handler is installed.
static EVENTS_INSTALLED: AtomicBool = AtomicBool::new(false);

/// ACPICA's address-space handler for `EmbeddedControl` regions.
///
/// Accesses EC registers bytewise, starting at the lowest register.
///
/// # Safety
/// Called by ACPICA with the `context` we registered (the `&'static
/// EmbeddedController`) and a `value` valid to read and write.
unsafe extern "C" fn space_handler(
    function: u32,
    address: u64,
    bit_width: u32,
    value: *mut u64,
    context: *mut c_void,
    _region_context: *mut c_void,
) -> sys::ACPI_STATUS {
    if value.is_null() || context.is_null() || bit_width == 0 || !bit_width.is_multiple_of(8) || bit_width > 64 {
        return sys::AE_BAD_PARAMETER;
    }
    let bytes = u64::from(bit_width / 8);
    if address.checked_add(bytes).is_none_or(|end| end > REGISTER_COUNT) {
        return sys::AE_BAD_ADDRESS;
    }

    // SAFETY: per this function's contract.
    let ec = unsafe { &*context.cast::<EmbeddedController>() };

    let result = (|| -> Result<(), AcpiError> {
        if function & 1 == FUNCTION_WRITE {
            // SAFETY: `value` is valid per the contract.
            let data = unsafe { *value };
            for index in 0..bytes {
                ec.write((address + index) as u8, (data >> (8 * index)) as u8)?;
            }
        } else {
            let mut data = 0u64;
            for index in 0..bytes {
                data |= u64::from(ec.read((address + index) as u8)?) << (8 * index);
            }
            // SAFETY: `value` is valid per the contract.
            unsafe { *value = data };
        }
        Ok(())
    })();

    match result {
        Ok(()) => sys::AE_OK,
        Err(err) => {
            if FAILURES.fetch_add(1, Ordering::Relaxed) < MAX_LOGGED_FAILURES {
                klog::log(
                    &EC_LOG,
                    Level::Warn,
                    format_args!("register {address:#04x} ({bit_width} bits) access failed: {err}"),
                );
            }
            if err == AcpiError::Timeout { sys::AE_TIME } else { sys::AE_ERROR }
        }
    }
}

/// Queues event work when the EC's GPE fires. ACPICA has disabled the GPE
/// until [`events_work`] finishes.
unsafe extern "C" fn gpe_handler(_device: sys::ACPI_HANDLE, _gpe: u32, _context: *mut c_void) -> u32 {
    if work::submit(|| events_work(true)).is_err() {
        klog::log(&EC_LOG, Level::Error, format_args!("Work queue full, EC events are off until reboot"));
    }
    sys::ACPI_INTERRUPT_HANDLED
}

/// Drains EC events and re-enables the GPE when called from its handler.
fn events_work(from_gpe: bool) {
    let Some(ec) = EC.get() else { return };
    ec.service_events();

    #[allow(clippy::collapsible_if)] // false positive
    if from_gpe {
        if let Some(gpe) = ec.gpe {
            // SAFETY: a GPE on the FADT blocks (null device) that ACPICA handed us.
            if let Err(err) = check(unsafe { sys::AcpiFinishGpe(core::ptr::null_mut(), gpe) }) {
                klog::log(&EC_LOG, Level::Error, format_args!("Could not re-enable the EC's GPE {gpe:#x}: {err}"));
            }
        }
    }
}

/// Enables the EC's GPE and queues an initial event pass.
pub(super) fn start_events() {
    if !EVENTS_INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let Some(ec) = EC.get() else { return };
    let Some(gpe) = ec.gpe else { return };

    // SAFETY: a GPE on the FADT blocks (null device) with a handler installed.
    if let Err(err) = check(unsafe { sys::AcpiEnableGpe(core::ptr::null_mut(), gpe) }) {
        klog::log(&EC_LOG, Level::Warn, format_args!("Could not enable the EC's GPE {gpe:#x}: {err}"));
        return;
    }
    if work::submit(|| events_work(false)).is_err() {
        klog::log(&EC_LOG, Level::Warn, format_args!("Work queue full, skipping the first EC event pass"));
    }
}

/// EC ports and device discovered from firmware.
enum Found {
    /// The namespace's `PNP0C09` device and its `_CRS`.
    Namespace { device: Device, command: u16, data: u16 },
    /// The ECDT (and the device at its path).
    Ecdt { device: Device, command: u16, data: u16, gpe: u8 },
}

/// Returns the data and command/status ports from `_CRS`.
fn crs_ports(device: &Device) -> Option<(u16, u16)> {
    let ports: Vec<u16> = device
        .resources()
        .ok()?
        .into_iter()
        .filter_map(|resource| match resource {
            Resource::Io { min, .. } => Some(min),
            Resource::FixedIo { base, .. } => Some(base),
            _ => None,
        })
        .collect();
    match ports.as_slice() {
        [data, command, ..] => Some((*data, *command)),
        _ => None,
    }
}

fn find(namespace: &Namespace<'_>) -> Option<Found> {
    let device = namespace.devices("PNP0C09").ok().and_then(|devices| devices.first().copied());

    if let Some(device) = device {
        if let Some((data, command)) = crs_ports(&device) {
            return Some(Found::Namespace { device, command, data });
        }
        klog::log(&EC_LOG, Level::Warn, format_args!("PNP0C09 has no usable _CRS, trying the ECDT"));
    }

    let ecdt = Ecdt::get()?;
    let (Some(command), Some(data)) = (ecdt.command, ecdt.data) else {
        klog::log(&EC_LOG, Level::Warn, format_args!("ECDT does not describe I/O ports, ignoring it"));
        return None;
    };
    let device = device.or_else(|| namespace.device_at(&ecdt.path).ok())?;
    Some(Found::Ecdt { device, command, data, gpe: ecdt.gpe })
}

/// Finds the EC and registers the address-space handler for it.
pub(super) fn init(namespace: &Namespace<'_>) {
    // This driver supports only port-mapped ECs.
    if !io::PORT_IO {
        klog::log(&EC_LOG, Level::Info, format_args!("No port I/O on this architecture, skipping the embedded controller"));
        return;
    }
    let Some(found) = find(namespace) else {
        klog::log(&EC_LOG, Level::Info, format_args!("No embedded controller found"));
        return;
    };
    let (device, command, data, gpe, origin) = match found {
        Found::Namespace { device, command, data } => {
            // Only plain integer `_GPE` values on the FADT blocks are supported.
            let gpe = device.evaluate_integer("_GPE").ok().and_then(|gpe| u32::try_from(gpe).ok());
            (device, command, data, gpe, "_CRS")
        },
        Found::Ecdt { device, command, data, gpe } => (device, command, data, Some(u32::from(gpe)), "ECDT"),
    };

    let ec = EC.get_or_init(|| EmbeddedController { device, command, data, gpe, busy: AtomicBool::new(false), waiters: WaitQueue::new() });

    // SAFETY: the device handle is a valid namespace node; `space_handler`
    // matches the handler signature and only uses the context we pass,
    // which is `'static`.
    let installed = check(unsafe {
        sys::AcpiInstallAddressSpaceHandler(
            device.handle.as_ptr(),
            ADDRESS_SPACE_EC,
            Some(space_handler),
            None,
            core::ptr::from_ref(ec).cast_mut().cast(),
        )
    });
    match installed {
        Ok(()) => klog::log(
            &EC_LOG,
            Level::Info,
            format_args!("Embedded controller: command port {command:#x}, data port {data:#x} (from {origin})"),
        ),
        Err(err) => klog::log(&EC_LOG, Level::Warn, format_args!("Could not install the EC handler: {err}")),
    }

    let Some(gpe) = gpe else {
        klog::log(&EC_LOG, Level::Info, format_args!("no plain _GPE number, so no EC events"));
        return;
    };
    // SAFETY: a GPE on the FADT blocks (null device); the handler matches the
    // signature ACPICA wants and uses no context.
    let handler = check(unsafe {
        sys::AcpiInstallGpeHandler(core::ptr::null_mut(), gpe, GPE_EDGE_TRIGGERED, Some(gpe_handler), core::ptr::null_mut())
    });
    match handler {
        Ok(()) => {
            EVENTS_INSTALLED.store(true, Ordering::Release);
            klog::log(&EC_LOG, Level::Info, format_args!("Event GPE {gpe:#x}"));
        }
        Err(err) => klog::log(&EC_LOG, Level::Warn, format_args!("Could not install the EC's GPE handler: {err}")),
    }
}

const _: () = assert!(size_of::<sys::ACPI_GENERIC_ADDRESS>() == 12);

use core::fmt;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use acpica_sys as sys;

use super::madt::Madt;
use super::namespace::Namespace;
use super::raw::check;
use super::sleep::SleepState;
use super::AcpiError;
use crate::osl;
use dx_base::mem::addr::PhysAddr;
use dx_arch::arch::cpu;
use crate::ACPI_LOG;
use dx_kcore::runtime::klog::{Level, self};
use dx_arch::sync::StaticCell;
use crate::ec::EmbeddedController;

/// ACPICA initialization level; later levels include earlier ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AcpiLevel {
    /// Tables loaded, but the AML namespace did not.
    Tables = 1,
    /// Namespace loaded.
    Namespace = 2,
    /// ACPI mode enabled and initialization methods run.
    Enabled = 3,
}

impl AcpiLevel {
    fn from_raw(raw: u8) -> Self {
        match raw {
            3 => AcpiLevel::Enabled,
            2 => AcpiLevel::Namespace,
            _ => AcpiLevel::Tables,
        }
    }
}

impl fmt::Display for AcpiLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AcpiLevel::Tables => "tables only",
            AcpiLevel::Namespace => "namespace loaded",
            AcpiLevel::Enabled => "enabled",
        })
    }
}

/// Initial ACPICA table descriptor count.
const INITIAL_TABLE_COUNT: u32 = 16;

static STARTED: AtomicBool = AtomicBool::new(false);
static ENABLING: AtomicBool = AtomicBool::new(false);
static ACPI: StaticCell<Acpi> = StaticCell::uninit();

/// Running ACPICA instance. ACPICA uses global state, so there is only one.
pub struct Acpi {
    rsdp: PhysAddr,
    level: AtomicU8,
}

impl Acpi {
    /// Returns ACPICA after successful initialization.
    pub fn get() -> Option<&'static Acpi> {
        ACPI.get()
    }

    /// Starts ACPICA and loads the namespace.
    pub(super) fn start(rsdp: PhysAddr) -> Result<(), AcpiError> {
        if STARTED.swap(true, Ordering::AcqRel) {
            return Err(AcpiError::AlreadyStarted);
        }
        osl::init(rsdp.as_usize() as u64);

        // SAFETY: called once on the boot core, with the heap and final page tables ready.
        let level = match unsafe { bring_up() } {
            Ok(level) => level,
            Err(err) => {
                // SAFETY: ACPICA was initialized or failed cleanly.
                let _ = unsafe { sys::AcpiTerminate() };
                return Err(err);
            }
        };
        ACPI.get_or_init(|| Acpi { rsdp, level: AtomicU8::new(level as u8) });
        Ok(())
    }

    /// RSDP address ACPICA was started with.
    pub fn rsdp(&self) -> PhysAddr {
        self.rsdp
    }

    /// Current initialization level.
    pub fn level(&self) -> AcpiLevel {
        AcpiLevel::from_raw(self.level.load(Ordering::Acquire))
    }

    fn require(&self, level: AcpiLevel) -> Result<(), AcpiError> {
        if self.level() >= level { Ok(()) } else { Err(AcpiError::NotReady) }
    }

    /// The MADT.
    pub fn madt(&self) -> Result<Madt, AcpiError> {
        Madt::get()
    }

    /// ECAM windows from the MCFG. `NotFound` if the machine has no such table.
    pub fn ecam_regions(&self) -> Result<alloc::vec::Vec<super::EcamRegion>, AcpiError> {
        super::mcfg::regions()
    }

    /// Firmware console serial port from the SPCR.
    /// `NotFound` if the machine has no such table.
    pub fn console_serial(&self) -> Result<super::SerialAddress, AcpiError> {
        super::spcr::console_serial()
    }

    /// Embedded controller, if present.
    pub fn embedded_controller(&self) -> Option<&'static EmbeddedController> {
        super::ec::get()
    }

    /// Loaded namespace.
    pub fn namespace(&self) -> Result<Namespace<'_>, AcpiError> {
        self.require(AcpiLevel::Namespace)?;
        Ok(Namespace::new(self))
    }

    /// Firmware's `SLP_TYPa` and `SLP_TYPb` values for `state`.
    pub fn sleep_type_data(&self, state: SleepState) -> Result<(u8, u8), AcpiError> {
        self.require(AcpiLevel::Namespace)?;
        let (mut typ_a, mut typ_b) = (0u8, 0u8);
        // SAFETY: valid out-pointers.
        check(unsafe { sys::AcpiGetSleepTypeData(state as u8, &mut typ_a, &mut typ_b) })?;
        Ok((typ_a, typ_b))
    }

    /// Enters `state`; successful S5 entry does not return.
    pub fn enter_sleep(&self, state: SleepState) -> Result<(), AcpiError> {
        self.require(AcpiLevel::Namespace)?;
        // SAFETY: ACPICA requires interrupts masked for the second call.
        unsafe {
            check(sys::AcpiEnterSleepStatePrep(state as u8))?;
            let saved = cpu::irq_save();
            let result = check(sys::AcpiEnterSleepState(state as u8));
            // Reached only if the machine did not enter the sleep state.
            cpu::irq_restore(saved);
            result
        }
    }

    /// Resets the machine through the FADT reset register; returns on failure.
    pub fn reset(&self) -> Result<(), AcpiError> {
        self.require(AcpiLevel::Tables)?;
        // SAFETY: plain ACPICA call.
        check(unsafe { sys::AcpiReset() })
    }

    /// Enables ACPI mode and initializes its devices and events.
    pub(super) fn enable(&self) -> Result<(), AcpiError> {
        match self.level() {
            AcpiLevel::Enabled => return Ok(()),
            AcpiLevel::Tables => return Err(AcpiError::NotReady),
            AcpiLevel::Namespace => {}
        }
        if ENABLING.swap(true, Ordering::AcqRel) {
            return Err(AcpiError::AlreadyStarted);
        }

        // SAFETY: the namespace is loaded (checked above), single boot core.
        unsafe {
            if let Err(err) = check(sys::AcpiEnableSubsystem(sys::ACPI_FULL_INITIALIZATION)) {
                ENABLING.store(false, Ordering::Release);
                return Err(err);
            }
            self.level.store(AcpiLevel::Enabled as u8, Ordering::Release);

            // Install other address-space handlers here, before `_REG` runs.

            super::events::install_notify_logger();
            if let Ok(namespace) = self.namespace() {
                super::ec::init(&namespace);
            }

            let objects = check(sys::AcpiInitializeObjects(sys::ACPI_FULL_INITIALIZATION));

            // Enable events after namespace initialization.
            if let Err(err) = super::events::enable_gpes() {
                klog::log(&ACPI_LOG, Level::Warn, format_args!("Could not enable GPEs: {err}"));
            }
            super::ec::start_events();

            objects
        }
    }
}

/// Starts ACPICA through namespace loading.
///
/// # Safety
/// Call once, with the heap and final page tables available.
unsafe fn bring_up() -> Result<AcpiLevel, AcpiError> {
    // SAFETY: per this function's contract.
    unsafe {
        check(sys::AcpiInitializeSubsystem())?;
        // ACPICA allocates and grows the table list.
        check(sys::AcpiInitializeTables(ptr::null_mut(), INITIAL_TABLE_COUNT, 1))?;
        // AML load failure leaves the static tables usable.
        match check(sys::AcpiLoadTables()) {
            Ok(()) => Ok(AcpiLevel::Namespace),
            Err(_) => Ok(AcpiLevel::Tables),
        }
    }
}

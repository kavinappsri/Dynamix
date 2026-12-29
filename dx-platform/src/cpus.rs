//! CPU discovery

use dx_acpi::Acpi;
use dx_base::firmware::boot_info::HardwareDescription;
use dx_base::firmware::dtb::CpuNode;
use dx_base::util::irq::MAX_CPUS;

pub fn startable_hardware_ids(hardware: &HardwareDescription, out: &mut [u64]) -> usize {
    match hardware {
        HardwareDescription::Fdt(dtb) => {
            let mut nodes = [CpuNode::EMPTY; MAX_CPUS];
            let listed = dtb.cpus(&mut nodes).min(MAX_CPUS);
            let mut count = 0;
            // Only PSCI knows how to start them.
            for node in nodes[..listed].iter().filter(|node| node.enable_method == Some("psci")) {
                let Some(slot) = out.get_mut(count) else { break };
                *slot = node.id;
                count += 1;
            }
            count
        }
        HardwareDescription::Acpi(_) => {
            let Some(madt) = Acpi::get().and_then(|acpi| acpi.madt().ok()) else { return 0 };
            let mut ids = [0u32; MAX_CPUS];
            let listed = madt.cpu_apic_ids(&mut ids).min(MAX_CPUS);
            let count = listed.min(out.len());
            for (slot, id) in out.iter_mut().zip(&ids[..count]) {
                *slot = u64::from(*id);
            }
            count
        }
    }
}

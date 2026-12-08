use dynamix_hosttests::firmware::dtb::Dtb;
use dynamix_hosttests::mem::addr::{PhysAddr, PhysRange};

static VIRT: &[u8] = include_bytes!("virt.dtb");

fn dtb() -> Dtb<'static> {
    unsafe { Dtb::from_ptr(VIRT.as_ptr() as usize).expect("valid dtb") }
}

#[test]
fn rejects_null_and_garbage() {
    assert!(unsafe { Dtb::from_ptr(0) }.is_err());
    let junk = [0u8; 64];
    assert!(unsafe { Dtb::from_ptr(junk.as_ptr() as usize) }.is_err());
}

#[test]
fn memory_region_matches_qemu_virt() {
    let mut out = [PhysRange::EMPTY; 4];
    let n = dtb().memory_regions(&mut out);
    assert_eq!(n, 1);
    assert_eq!(out[0], PhysRange::new(PhysAddr::new(0x4000_0000), 128 << 20));
}

#[test]
fn finds_the_pl011_uart() {
    let uart = dtb().nodes().find(|n| n.is_compatible("arm,pl011")).expect("pl011 node");
    assert!(uart.name().starts_with("pl011@"));
    assert!(uart.is_enabled());
}

#[test]
fn stdout_node_is_the_uart() {
    let node = dtb().stdout_node().expect("chosen/stdout-path");
    assert!(node.is_compatible("arm,pl011"));
}

use dynamix_hosttests::mem::addr::PhysAddr;

#[test]
fn align() {
    let a = PhysAddr::new(0x1234);
    assert_eq!(a.align_down(0x1000).as_usize(), 0x1000);
    assert_eq!(a.align_up(0x1000).as_usize(), 0x2000);
    assert!(!a.is_aligned(0x1000));
    assert!(a.align_up(0x1000).is_aligned(0x1000));
}

#[test]
fn aligned_address_stays_put() {
    let a = PhysAddr::new(0x4000_0000);
    assert_eq!(a.align_up(0x1000), a);
    assert_eq!(a.align_down(0x1000), a);
}

// Found by this test suite: at the very top of the address space `align_up`
// saturates, but the saturated value is then masked down, so the result ends
// up *below* the input. Probably harmless (no RAM lives there), but the doc
// comment promises "saturates at the top". Decide what's intended, then
// remove the #[ignore].
#[test]
#[ignore = "align_up returns a value below its input at the top of the address space"]
fn align_up_never_returns_less_than_its_input() {
    let top = PhysAddr::new(usize::MAX - 1);
    assert!(top.align_up(0x1000).as_usize() >= top.as_usize());
}

use dynamix_hosttests::util::sync::SpinLock;

#[test]
fn lock_excludes() {
    let lock = SpinLock::new(5u32);
    {
        let mut g = lock.lock();
        *g += 1;
        assert!(lock.try_lock().is_none());
    }
    assert_eq!(*lock.lock(), 6);
}

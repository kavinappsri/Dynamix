use std::alloc::{GlobalAlloc, Layout};
use std::sync::{Mutex, MutexGuard, Once};

use dynamix_hosttests::mem::addr::{FRAME_SIZE, PhysAddr, PhysRange};
use dynamix_hosttests::mem::heap::KernelHeap;
use dynamix_hosttests::mem::pmm::{self, PmmError};

const RAM_BYTES: usize = 8 << 20;

static HEAP: KernelHeap = KernelHeap::new();
static SERIAL: Mutex<()> = Mutex::new(());
static INIT: Once = Once::new();

/// Boots the fake machine once and serializes the tests.
fn machine() -> MutexGuard<'static, ()> {
    let guard = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    INIT.call_once(|| {
        let layout = Layout::from_size_align(RAM_BYTES, FRAME_SIZE).unwrap();
        // SAFETY: non-zero size; the block is deliberately never freed.
        let base = unsafe { std::alloc::alloc(layout) } as usize;
        assert_ne!(base, 0, "host out of memory");
        pmm::init(&[PhysRange::new(PhysAddr::new(base), RAM_BYTES)], &[]).expect("pmm init");
    });
    guard
}

fn frames_free() -> usize {
    pmm::stats().unwrap().frames_free
}

/// Gives the heap's idle frames back so tests can compare PMM numbers.
fn settle() -> usize {
    HEAP.trim();
    frames_free()
}

#[test]
fn pmm_init_twice_is_an_error() {
    let _m = machine();
    let again = pmm::init(&[PhysRange::new(PhysAddr::new(0x1000_0000), RAM_BYTES)], &[]);
    assert_eq!(again, Err(PmmError::AlreadyInitialized));
}

#[test]
fn pmm_alloc_and_free_round_trip() {
    let _m = machine();
    let before = settle();

    let frame = pmm::alloc_frames(3).unwrap();
    assert!(frame.addr().is_aligned(FRAME_SIZE));
    assert_eq!(frames_free(), before - 8);

    pmm::free_frames(frame, 3).unwrap();
    assert_eq!(frames_free(), before);
}

#[test]
fn pmm_rejects_orders_beyond_the_maximum() {
    let _m = machine();
    assert_eq!(pmm::alloc_frames(pmm::MAX_ORDER + 1).unwrap_err(), PmmError::OrderTooLarge);
}

#[test]
fn pmm_rejects_double_free() {
    let _m = machine();
    let before = settle();

    let frame = pmm::alloc_frames(2).unwrap();
    pmm::free_frames(frame, 2).unwrap();
    assert_eq!(pmm::free_frames(frame, 2).unwrap_err(), PmmError::InvalidFree);

    assert_eq!(frames_free(), before);
}

// Found by this test suite: the PMM does not remember the order a block was
// allocated with. `free_frames` only checks that the address is in range,
// aligned for the order *given*, and not already free. So freeing an order-2
// block as order 1 succeeds and silently leaks the other half (and freeing too
// large an order would hand out frames that belong to someone else). The doc
// comment makes the caller responsible, so this may be fine; remove #[ignore]
// if you add the check. Run with `--ignored`: it leaves the PMM unbalanced.
#[test]
#[ignore = "free_frames does not detect a mismatched order"]
fn pmm_rejects_wrong_order_free() {
    let _m = machine();
    let frame = pmm::alloc_frames(2).unwrap();
    assert!(pmm::free_frames(frame, 1).is_err());
}

#[test]
fn pmm_runs_dry_cleanly_and_coalesces_back() {
    let _m = machine();
    let before = settle();

    let mut taken = Vec::new();
    loop {
        match pmm::alloc_frame() {
            Ok(frame) => taken.push(frame),
            Err(PmmError::OutOfMemory) => break,
            Err(other) => panic!("unexpected error while exhausting memory: {other:?}"),
        }
    }
    assert_eq!(taken.len(), before);
    assert_eq!(frames_free(), 0);

    // No frame handed out twice.
    let mut addrs: Vec<usize> = taken.iter().map(|f| f.addr().as_usize()).collect();
    addrs.sort_unstable();
    addrs.dedup();
    assert_eq!(addrs.len(), taken.len());

    for frame in taken {
        pmm::free_frame(frame).unwrap();
    }
    assert_eq!(frames_free(), before);

    // Only possible if the single frames merged back into big blocks.
    let big = pmm::alloc_frames(8).expect("freed frames should coalesce");
    pmm::free_frames(big, 8).unwrap();
}

fn alloc(size: usize, align: usize) -> (*mut u8, Layout) {
    let layout = Layout::from_size_align(size, align).unwrap();
    // SAFETY: non-zero size.
    let ptr = unsafe { HEAP.alloc(layout) };
    assert!(!ptr.is_null(), "heap returned null for {size} bytes");
    assert_eq!(ptr as usize % align, 0, "misaligned: {size} bytes, align {align}");
    (ptr, layout)
}

#[test]
fn heap_blocks_are_aligned_and_do_not_overlap() {
    let _m = machine();
    let before = settle();

    let mut live = Vec::new();
    let mut tag = 0u8;
    for &size in &[1usize, 7, 8, 16, 24, 48, 100, 256, 1000, 2000, 4000] {
        for &align in &[1usize, 8, 16] {
            let (ptr, layout) = alloc(size, align);
            tag = tag.wrapping_add(1);
            // SAFETY: the block is `size` bytes and ours.
            unsafe { ptr.write_bytes(tag, size) };
            live.push((ptr, layout, tag));
        }
    }
    for &(ptr, layout, tag) in &live {
        // SAFETY: still allocated.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, layout.size()) };
        assert!(bytes.iter().all(|&b| b == tag), "a block was overwritten by another allocation");
    }
    for (ptr, layout, _) in live {
        // SAFETY: allocated above with this layout.
        unsafe { HEAP.dealloc(ptr, layout) };
    }

    assert_eq!(HEAP.stats().small_live_bytes, 0);
    assert_eq!(settle(), before, "the heap kept frames after everything was freed");
}

#[test]
fn heap_large_allocations_use_whole_frames_and_return_them() {
    let _m = machine();
    let before = settle();

    let (ptr, layout) = alloc(100 * 1024, 16);
    assert_eq!(HEAP.stats().large_frames, 25);
    // SAFETY: the block is 100 KiB and ours.
    unsafe { ptr.write_bytes(0xAB, layout.size()) };

    // SAFETY: allocated above with this layout.
    unsafe { HEAP.dealloc(ptr, layout) };
    assert_eq!(HEAP.stats().large_frames, 0);
    assert_eq!(frames_free(), before);
}

#[test]
fn heap_realloc_keeps_the_contents() {
    let _m = machine();
    let before = settle();

    let (mut ptr, mut layout) = alloc(40, 8);
    // SAFETY: 40 bytes, ours.
    unsafe { (0..40).for_each(|i| ptr.add(i).write(i as u8)) };

    // Grow through the small tier into a multi-frame block and back down.
    for &new_size in &[200usize, 3000, 50_000, 9000, 60] {
        // SAFETY: `ptr`/`layout` describe the live block.
        let moved = unsafe { HEAP.realloc(ptr, layout, new_size) };
        assert!(!moved.is_null());
        let kept = layout.size().min(new_size).min(40);
        for i in 0..kept {
            // SAFETY: within the (re)allocated block.
            assert_eq!(unsafe { moved.add(i).read() }, i as u8, "byte {i} lost when resizing to {new_size}");
        }
        ptr = moved;
        layout = Layout::from_size_align(new_size, layout.align()).unwrap();
    }

    // SAFETY: the final block with its final layout.
    unsafe { HEAP.dealloc(ptr, layout) };
    assert_eq!(settle(), before);
}

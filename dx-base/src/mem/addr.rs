//! Physical and virtual address primitives

/// Size of a physical frame and the smallest page, in bytes.
pub const FRAME_SIZE: usize = 4096;
/// Base-two logarithm of [`FRAME_SIZE`].
pub const FRAME_SHIFT: usize = 12;

/// A physical address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhysAddr(usize);

impl PhysAddr {
    #[inline]
    pub const fn new(addr: usize) -> Self {
        Self(addr)
    }

    #[inline]
    pub const fn as_usize(self) -> usize {
        self.0
    }

    /// `align` must be a power of two.
    #[inline]
    pub const fn align_down(self, align: usize) -> Self {
        Self(self.0 & !(align - 1))
    }

    /// `align` must be a power of two. Saturates at the top of the address space.
    #[inline]
    pub const fn align_up(self, align: usize) -> Self {
        Self(self.0.saturating_add(align - 1) & !(align - 1))
    }

    #[inline]
    pub const fn is_aligned(self, align: usize) -> bool {
        self.0 & (align - 1) == 0
    }
}

/// A kernel virtual address: what the CPU dereferences.
///
/// Devices and page tables take a [`PhysAddr`] instead. `dx_arch::arch::mmu`
/// converts between the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VirtAddr(usize);

impl VirtAddr {
    #[inline]
    pub const fn new(addr: usize) -> Self {
        Self(addr)
    }

    #[inline]
    pub fn from_ptr<T: ?Sized>(ptr: *const T) -> Self {
        Self(ptr.cast::<u8>() as usize)
    }

    #[inline]
    pub const fn as_usize(self) -> usize {
        self.0
    }

    #[inline]
    pub const fn as_ptr<T>(self) -> *const T {
        self.0 as *const T
    }

    #[inline]
    pub const fn as_mut_ptr<T>(self) -> *mut T {
        self.0 as *mut T
    }

    /// The address `bytes` higher.
    #[inline]
    pub const fn add(self, bytes: usize) -> Self {
        Self(self.0 + bytes)
    }
}


/// A contiguous physical range, `[start, start + len)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysRange {
    start: PhysAddr,
    len: usize,
}


impl PhysRange {
    pub const EMPTY: PhysRange = PhysRange { start: PhysAddr(0), len: 0 };

    #[inline]
    pub const fn new(start: PhysAddr, len: usize) -> Self {
        Self { start, len }
    }

    /// The range `[start, end)`, or empty when `end <= start`.
    #[inline]
    pub const fn from_bounds(start: PhysAddr, end: PhysAddr) -> Self {
        Self { start, len: end.0.saturating_sub(start.0) }
    }

    #[inline]
    pub const fn start(self) -> PhysAddr {
        self.start
    }

    /// Address one past the last byte, saturating at the top of the address space.
    #[inline]
    pub const fn end(self) -> PhysAddr {
        PhysAddr(self.start.0.saturating_add(self.len))
    }

    #[inline]
    pub const fn len(self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn contains(self, addr: PhysAddr) -> bool {
        addr.0 >= self.start.0 && addr.0 < self.end().0
    }

    /// Whether the two ranges share at least one byte.
    #[inline]
    pub const fn overlaps(self, other: PhysRange) -> bool {
        !self.is_empty() && !other.is_empty() && self.start.0 < other.end().0 && other.start.0 < self.end().0
    }

    /// The smallest `align`-aligned range that contains `self`.
    #[inline]
    pub const fn round_out(self, align: usize) -> PhysRange {
        PhysRange::from_bounds(self.start.align_down(align), self.end().align_up(align))
    }

    /// The largest `align`-aligned range contained in `self`, possibly empty.
    #[inline]
    pub const fn round_in(self, align: usize) -> PhysRange {
        PhysRange::from_bounds(self.start.align_up(align), self.end().align_down(align))
    }
}

/// A physical frame: a [`FRAME_SIZE`]-aligned address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysFrame(PhysAddr);

impl PhysFrame {
    /// `addr` must be aligned to [`FRAME_SIZE`].
    #[inline]
    pub const fn from_addr(addr: PhysAddr) -> Self {
        debug_assert!(addr.is_aligned(FRAME_SIZE));
        Self(addr)
    }

    #[inline]
    pub const fn addr(self) -> PhysAddr {
        self.0
    }

    /// Frame number, `addr / FRAME_SIZE`.
    #[inline]
    pub const fn index(self) -> usize {
        self.0.as_usize() >> FRAME_SHIFT
    }

    /// The frame `count` frames after this one.
    #[inline]
    pub const fn offset(self, count: usize) -> Self {
        Self(PhysAddr(self.0.as_usize() + count * FRAME_SIZE))
    }
}

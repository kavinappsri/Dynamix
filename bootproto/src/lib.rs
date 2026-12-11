//! Connection crate b/w UEFI loader and kernel

#![no_std]

pub const MAGIC: u64 = u64::from_le_bytes(*b"DYNAMIX!");
pub const VERSION: u32 = 1;
pub const MAX_MEMORY_REGIONS: usize = 32;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct BootHandoff {
    /// Always `MAGIC`.
    pub magic: u64,
    pub version: u32,
    pub size: u32,
    pub kernel: KernelImage,
    pub rsdp: u64,
    pub framebuffer: Framebuffer,
    pub memory_region_count: u32,
    pub _reserved: u32,
    /// Free RAM
    pub memory_regions: [MemoryRegion; MAX_MEMORY_REGIONS],
}

impl BootHandoff {
    pub const fn empty() -> Self {
        Self {
            magic: MAGIC,
            version: VERSION,
            size: size_of::<Self>() as u32,
            kernel: KernelImage { phys_base: 0, virt_base: 0, size: 0 },
            rsdp: 0,
            framebuffer: Framebuffer::NONE,
            memory_region_count: 0,
            _reserved: 0,
            memory_regions: [MemoryRegion { start: 0, len: 0 }; MAX_MEMORY_REGIONS],
        }
    }

    pub fn validate(&self) -> Result<(), HandoffError> {
        if self.magic != MAGIC {
            return Err(HandoffError::BadMagic);
        }
        if self.version != VERSION {
            return Err(HandoffError::VersionMismatch { loader: self.version });
        }
        if self.size as usize != size_of::<Self>() {
            return Err(HandoffError::SizeMismatch);
        }
        if self.memory_region_count as usize > MAX_MEMORY_REGIONS {
            return Err(HandoffError::TooManyRegions);
        }
        if self.kernel.size == 0 || !self.kernel.phys_base.is_multiple_of(4096) || !self.kernel.virt_base.is_multiple_of(4096) {
            return Err(HandoffError::BadKernelImage);
        }
        Ok(())
    }

    /// valid memory regions.
    pub fn memory_regions(&self) -> &[MemoryRegion] {
        &self.memory_regions[..(self.memory_region_count as usize).min(MAX_MEMORY_REGIONS)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffError {
    BadMagic,
    VersionMismatch { loader: u32 },
    SizeMismatch,
    TooManyRegions,
    BadKernelImage,
}

impl core::fmt::Display for HandoffError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadMagic => f.write_str("not a boot handoff (bad magic)"),
            Self::VersionMismatch { loader } => {
                write!(f, "loader handoff version: {loader}, kernel needs {VERSION}")
            }
            Self::SizeMismatch => f.write_str("handoff size mismatch"),
            Self::TooManyRegions => f.write_str("handoff claims too many memory regions"),
            Self::BadKernelImage => f.write_str("handoff describes an invalid kernel image"),
        }
    }
}

impl core::error::Error for HandoffError {}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KernelImage {
    pub phys_base: u64,
    pub virt_base: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryRegion {
    pub start: u64,
    pub len: u64,
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// No framebuffer.
    None = 0,
    Rgbx8 = 1,
    Bgrx8 = 2,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Framebuffer {
    pub base: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    /// pixels in a row
    pub stride: u32,
    pub format: PixelFormat,
}

impl Framebuffer {
    pub const NONE: Self = Self { base: 0, size: 0, width: 0, height: 0, stride: 0, format: PixelFormat::None };

    pub const fn is_present(&self) -> bool {
        self.base != 0 && !matches!(self.format, PixelFormat::None)
    }
}
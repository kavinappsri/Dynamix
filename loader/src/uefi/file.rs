//! File Reading Protocol

use core::ffi::c_void;
use core::ptr;
use crate::uefi::{impl_error, pages};
use crate::uefi::pages::{AllocError, PAGE_SIZE};
#[rustfmt::skip] // Thy shall not harm the cat
use crate::uefi::types::{efi_is_error, EfiBootServices, EfiHandle, EfiLoadedImageProtocol, EfiStatus,
/*   /\____/\         */ EFI_LOADED_IMAGE_PROTOCOL_GUID, EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID,
/*  (  o . o )  ~meow */ EfiSimpleFileSystemProtocol, EfiFileProtocol, EFI_FILE_MODE_READ, EFI_LOADER_DATA,
/*   >  ^  <          */ EFI_OUT_OF_RESOURCES};

const MAX_PATH: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileError {
    BadPath,
    NoLoadedImage,
    NoFileSystem,
    OpenVolume(EfiStatus),
    Open(EfiStatus),
    Size(EfiStatus),
    Empty,
    Allocation(AllocError),
    Read(EfiStatus),
}

impl_error!(FileError {
    Self::BadPath => "the file path is not valid",
    Self::NoLoadedImage => "the loader's own device is unknown",
    Self::NoFileSystem => "the loader's device has no file system",
    Self::OpenVolume(status) => "opening the volume failed with status {status:#x}",
    Self::Open(status) => "opening the file failed with status {status:#x}",
    Self::Size(status) => "getting the file size failed with status {status:#x}",
    Self::Empty => "the file is empty",
    Self::Allocation(error) => "no memory for the file: {error}",
    Self::Read(status) => "reading the file failed with status {status:#x}",
});

pub struct LoadedFile {
    base: u64,
    pages: usize,
    len: usize,
}

impl LoadedFile {
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `read_file` allocated `pages` pages at `base` and filled the first `len` bytes.
        unsafe { core::slice::from_raw_parts(self.base as *const u8, self.len) }
    }

    /// Gives the memory back to firmware.
    ///
    /// # Safety
    /// Boot Services must still be valid, and nothing may use the bytes / this `LoadedFile` after.
    pub unsafe fn release(self, boot_services: *mut EfiBootServices) {
        // SAFETY: upheld by the caller.
        unsafe { pages::free(boot_services, self.base, self.pages) };
    }
}

/// Physical range firmware loaded this image into, as `(start, end)`
///
/// # Safety
/// `image_handle` must be what `efi_main` was given and `boot_services` must be valid.
pub unsafe fn own_image_range(image_handle: EfiHandle, boot_services: *mut EfiBootServices) -> Option<(u64, u64)> {
    let mut image: *mut c_void = ptr::null_mut();
    // SAFETY: upheld by the caller; the pointer is checked before use.
    unsafe {
        let status = ((*boot_services).handle_protocol)(image_handle, &EFI_LOADED_IMAGE_PROTOCOL_GUID, &mut image);
        let image = image.cast::<EfiLoadedImageProtocol>();
        if efi_is_error(status) || image.is_null() || (*image).image_base.is_null() || (*image).image_size == 0 {
            return None;
        }
        let start = (*image).image_base as u64;
        Some((start, start.checked_add((*image).image_size)?))
    }
}

/// Reads `path` from the volume `image_handle` was loaded from.
///
/// # Safety
/// `image_handle` must be what `efi_main` was given and `boot_services` must be valid.
pub unsafe fn read_file(
    image_handle: EfiHandle,
    boot_services: *mut EfiBootServices,
    path: &str,
) -> Result<LoadedFile, FileError> {
    let wide = to_ucs2(path)?;

    // SAFETY: upheld by the caller; every protocol pointer is
    // checked for null before it is used.
    unsafe {
        let handle_protocol = (*boot_services).handle_protocol;

        let mut image: *mut c_void = ptr::null_mut();
        let status = handle_protocol(image_handle, &EFI_LOADED_IMAGE_PROTOCOL_GUID, &mut image);
        let image = image.cast::<EfiLoadedImageProtocol>();
        if efi_is_error(status) || image.is_null() || (*image).device_handle.is_null() {
            return Err(FileError::NoLoadedImage);
        }

        let mut fs: *mut c_void = ptr::null_mut();
        let status = handle_protocol((*image).device_handle, &EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID, &mut fs);
        let fs = fs.cast::<EfiSimpleFileSystemProtocol>();
        if efi_is_error(status) || fs.is_null() {
            return Err(FileError::NoFileSystem);
        }

        let mut root: *mut EfiFileProtocol = ptr::null_mut();
        let status = ((*fs).open_volume)(fs, &mut root);
        if efi_is_error(status) || root.is_null() {
            return Err(FileError::OpenVolume(status));
        }

        let result = read_from(boot_services, root, &wide);
        ((*root).close)(root);
        result
    }
}

/// # Safety
/// `root` must be an open directory and `boot_services` valid.
unsafe fn read_from(
    boot_services: *mut EfiBootServices,
    root: *mut EfiFileProtocol,
    path: &[u16; MAX_PATH],
) -> Result<LoadedFile, FileError> {
    // SAFETY: upheld by the caller.
    unsafe {
        let mut file: *mut EfiFileProtocol = ptr::null_mut();
        let status = ((*root).open)(root, &mut file, path.as_ptr(), EFI_FILE_MODE_READ, 0);
        if efi_is_error(status) || file.is_null() {
            return Err(FileError::Open(status));
        }

        let result = read_open(boot_services, file);
        ((*file).close)(file);
        result
    }
}

/// # Safety
/// `file` must be an open file and `boot_services` valid.
unsafe fn read_open(boot_services: *mut EfiBootServices, file: *mut EfiFileProtocol) -> Result<LoadedFile, FileError> {
    // SAFETY: upheld by the caller.
    unsafe {
        // seeking to maximum position.
        let status = ((*file).set_position)(file, u64::MAX);
        let mut size = 0u64;
        let status = if efi_is_error(status) { status } else { ((*file).get_position)(file, &mut size) };
        if efi_is_error(status) {
            return Err(FileError::Size(status));
        }
        let status = ((*file).set_position)(file, 0);
        if efi_is_error(status) {
            return Err(FileError::Size(status));
        }
        if size == 0 {
            return Err(FileError::Empty);
        }
        let len = usize::try_from(size).map_err(|_| FileError::Size(EFI_OUT_OF_RESOURCES))?;

        let page_count = size.div_ceil(PAGE_SIZE) as usize;
        let base = pages::allocate(boot_services, EFI_LOADER_DATA, page_count).map_err(FileError::Allocation)?;

        let mut read = len;
        let status = ((*file).read)(file, &mut read, base as *mut c_void);
        if efi_is_error(status) || read != len {
            pages::free(boot_services, base, page_count);
            return Err(FileError::Read(status));
        }
        Ok(LoadedFile { base, pages: page_count, len })
    }
}

fn to_ucs2(path: &str) -> Result<[u16; MAX_PATH], FileError> {
    if path.is_empty() || path.len() >= MAX_PATH || !path.is_ascii() {
        return Err(FileError::BadPath);
    }
    let mut wide = [0u16; MAX_PATH];
    for (slot, byte) in wide.iter_mut().zip(path.bytes()) {
        *slot = byte as u16;
    }
    Ok(wide)
}
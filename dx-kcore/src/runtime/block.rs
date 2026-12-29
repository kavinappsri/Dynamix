//! Block devices: storage addressed in fixed-size blocks.

use dx_base::util::error::impl_error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockError {
    OutOfRange,
    BadBuffer,
    ReadOnly,
    Io,
    Timeout,
    Unsupported,
}

impl_error!(BlockError {
    Self::OutOfRange => "block out of range",
    Self::BadBuffer => "buffer is not a whole number of blocks",
    Self::ReadOnly => "device is read-only",
    Self::Io => "device I/O error",
    Self::Timeout => "device did not answer",
    Self::Unsupported => "operation not supported",
});

pub trait BlockDevice: Send + Sync {
    /// Bytes per block: a power of two, at least 512.
    fn block_size(&self) -> usize;

    fn block_count(&self) -> u64;

    fn is_read_only(&self) -> bool;
    
    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError>;
    
    fn write_blocks(&self, first: u64, data: &[u8]) -> Result<(), BlockError>;

    /// Returns once completed writes are on stable storage.
    fn flush(&self) -> Result<(), BlockError>;

    /// Checks a transfer of `length` bytes at block `first` against the size of
    /// the device. For implementations.
    fn check_range(&self, first: u64, length: usize) -> Result<(), BlockError> {
        if !length.is_multiple_of(self.block_size()) {
            return Err(BlockError::BadBuffer);
        }
        let blocks = (length / self.block_size()) as u64;
        match first.checked_add(blocks) {
            Some(end) if end <= self.block_count() => Ok(()),
            _ => Err(BlockError::OutOfRange),
        }
    }
}

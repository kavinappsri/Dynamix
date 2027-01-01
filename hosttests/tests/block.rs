use filesystem::block::{BlockDevice, BlockError};

/// Eight blocks of 512 bytes, to check the trait's provided methods.
struct Disk;

impl BlockDevice for Disk {
    fn block_size(&self) -> usize {
        512
    }

    fn block_count(&self) -> u64 {
        8
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(first, buffer.len())
    }

    fn write_blocks(&self, _first: u64, _data: &[u8]) -> Result<(), BlockError> {
        Err(BlockError::ReadOnly)
    }

    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

#[test]
fn transfers_inside_the_device_are_accepted() {
    assert_eq!(Disk.check_range(0, 8 * 512), Ok(()));
    assert_eq!(Disk.check_range(7, 512), Ok(()));
    assert_eq!(Disk.check_range(8, 0), Ok(()));
}

#[test]
fn partial_blocks_are_refused() {
    assert_eq!(Disk.check_range(0, 511), Err(BlockError::BadBuffer));
}

#[test]
fn transfers_past_the_end_are_refused() {
    assert_eq!(Disk.check_range(7, 1024), Err(BlockError::OutOfRange));
    assert_eq!(Disk.check_range(u64::MAX, 512), Err(BlockError::OutOfRange));
}

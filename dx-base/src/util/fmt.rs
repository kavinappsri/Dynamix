//! Formatting helpers.

use core::fmt::{self, Display};

/// Formats a pointer-sized value as zero-padded hexadecimal.
pub struct Hex(pub usize);

impl Display for Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#0w$x}", self.0, w = 2 + 2 * size_of::<usize>())
    }
}

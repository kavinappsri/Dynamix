use core::fmt;

#[derive(Copy, Clone, Debug)]
pub struct CpuStart {
    pub entry: u64,
    pub context: u64,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SmpUnsupported;

impl fmt::Display for SmpUnsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("starting secondary CPUs is not supported here")
    }
}
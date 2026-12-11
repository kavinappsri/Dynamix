//! Bare minimum elf64 reader. Just to load the kernel

use crate::uefi::impl_error;

const ELF_MAGIC: [u8; 4] = *b"\x7FELF";
const CLASS_64: u8 = 2;
const DATA_LITTLE_ENDIAN: u8 = 1;

const TYPE_EXEC: u16 = 2;
const MACHINE_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;

const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;

const HIGHER_HALF: u64 = 0xFFFF_8000_0000_0000;

const PAGE: u64 = 4096;

/// Most `PT_LOAD` segments accepted.
pub const MAX_SEGMENTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    Truncated,
    NotElf,
    WrongArchitecture,
    NotExecutable,
    NothingToLoad,
    TooManySegments,
    BadSegment,
    BadEntry,
}

impl_error!(ElfError {
    Self::Truncated => "the kernel file is truncated",
    Self::NotElf => "the kernel file is not an ELF file",
    Self::WrongArchitecture => "the kernel is not a 64-bit little-endian x86_64 ELF",
    Self::NotExecutable => "the kernel is not a fixed-address executable (ET_EXEC)",
    Self::NothingToLoad => "the kernel has no loadable segments",
    Self::TooManySegments => "the kernel has too many loadable segments",
    Self::BadSegment => "the kernel has an invalid loadable segment",
    Self::BadEntry => "the kernel's entry point is not inside its image",
});

/// One `PT_LOAD` segment.
#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub file_offset: usize,
    pub file_size: usize,
    pub vaddr: u64,
    pub mem_size: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct LoadPlan {
    pub entry: u64,
    /// Lowest virtual address of the image
    pub virt_base: u64,
    /// Bytes from `virt_base` to the end of the last segment
    pub span: u64,
    segments: [Segment; MAX_SEGMENTS],
    count: usize,
}

impl LoadPlan {
    pub fn segments(&self) -> &[Segment] {
        &self.segments[..self.count]
    }
}

fn u16_at(file: &[u8], at: usize) -> Result<u16, ElfError> {
    Ok(u16::from_le_bytes(file.get(at..at + 2).ok_or(ElfError::Truncated)?.try_into().unwrap()))
}

fn u32_at(file: &[u8], at: usize) -> Result<u32, ElfError> {
    Ok(u32::from_le_bytes(file.get(at..at + 4).ok_or(ElfError::Truncated)?.try_into().unwrap()))
}

fn u64_at(file: &[u8], at: usize) -> Result<u64, ElfError> {
    Ok(u64::from_le_bytes(file.get(at..at + 8).ok_or(ElfError::Truncated)?.try_into().unwrap()))
}

pub fn parse(file: &[u8]) -> Result<LoadPlan, ElfError> {
    if file.len() < EHDR_SIZE {
        return Err(ElfError::Truncated);
    }
    if file[..4] != ELF_MAGIC {
        return Err(ElfError::NotElf);
    }
    if file[4] != CLASS_64 || file[5] != DATA_LITTLE_ENDIAN || u16_at(file, 18)? != MACHINE_X86_64 {
        return Err(ElfError::WrongArchitecture);
    }
    if u16_at(file, 16)? != TYPE_EXEC {
        return Err(ElfError::NotExecutable);
    }

    let entry = u64_at(file, 24)?;
    let phoff = usize::try_from(u64_at(file, 32)?).map_err(|_| ElfError::Truncated)?;
    let phentsize = u16_at(file, 54)? as usize;
    let phnum = u16_at(file, 56)? as usize;
    if phentsize != PHDR_SIZE {
        return Err(ElfError::Truncated);
    }

    let empty = Segment { file_offset: 0, file_size: 0, vaddr: 0, mem_size: 0 };
    let mut segments = [empty; MAX_SEGMENTS];
    let mut count = 0;
    let (mut low, mut high) = (u64::MAX, 0u64);

    for index in 0..phnum {
        let at = index
            .checked_mul(PHDR_SIZE)
            .and_then(|offset| offset.checked_add(phoff))
            .ok_or(ElfError::Truncated)?;
        if u32_at(file, at)? != PT_LOAD {
            continue;
        }
        let file_offset = usize::try_from(u64_at(file, at + 8)?).map_err(|_| ElfError::Truncated)?;
        let vaddr = u64_at(file, at + 16)?;
        let file_size = usize::try_from(u64_at(file, at + 32)?).map_err(|_| ElfError::Truncated)?;
        let mem_size = u64_at(file, at + 40)?;

        if mem_size == 0 {
            continue;
        }
        if vaddr < HIGHER_HALF || file_size as u64 > mem_size || vaddr.checked_add(mem_size).is_none() {
            return Err(ElfError::BadSegment);
        }
        if file_offset.checked_add(file_size).is_none_or(|end| end > file.len()) {
            return Err(ElfError::Truncated);
        }
        if count == MAX_SEGMENTS {
            return Err(ElfError::TooManySegments);
        }
        segments[count] = Segment { file_offset, file_size, vaddr, mem_size };
        count += 1;
        low = low.min(vaddr);
        high = high.max(vaddr + mem_size);
    }

    if count == 0 {
        return Err(ElfError::NothingToLoad);
    }

    let virt_base = low & !(PAGE - 1);
    let end = high.checked_add(PAGE - 1).ok_or(ElfError::BadSegment)? & !(PAGE - 1);
    let in_segment = segments[..count].iter().any(|s| entry >= s.vaddr && entry < s.vaddr + s.mem_size);
    if !in_segment {
        return Err(ElfError::BadEntry);
    }

    Ok(LoadPlan { entry, virt_base, span: end - virt_base, segments, count })
}

//! Kernel log ring.
//!
//! # Record Format
//!
//! ```text
//! offset  size  field
//!      0     2  text length
//!      2     1  source  (see [`Source`])
//!      3     1  level   (see [`Level`])
//!      4     1  record version (currently 1)
//!      5     3  zero
//!      8     8  sequence number
//!     16     8  timestamp, nanoseconds since the clock started
//! ```
//!
//! All numbers are little-endian.

use core::fmt;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};

use crate::runtime::console;
use dx_arch::sync::{IrqSpinLock, IrqSpinLockGuard};
use crate::runtime::timer;

pub const CAPACITY: usize = 64 * 1024;

/// Maximum text bytes in one record.
pub const LINE_CAPACITY: usize = 256;

const HEADER_LEN: usize = 24;
const RECORD_VERSION: u8 = 1;

/// The most distinct log sources. Sources registered after these are logged as `kernel`.
pub const MAX_SOURCES: usize = 8;

const UNASSIGNED: u8 = u8::MAX;

/// A log source: a name shown on each line, such as `kernel` or `acpi`.
///
/// Declare one as a `static` where it is used and pass a reference to
/// [`log`]. It gets its record id the first time it logs.
pub struct Source {
    name: &'static str,
    id: AtomicU8,
}

/// The kernel's own messages. Always id 0.
pub static KERNEL: Source = Source { name: "kernel", id: AtomicU8::new(0) };

/// Source by id; slot 0 is unused because [`KERNEL`] is found directly.
static SOURCES: [AtomicPtr<Source>; MAX_SOURCES] = [const { AtomicPtr::new(ptr::null_mut()) }; MAX_SOURCES];

/// The next free source id. Taking it also serializes id assignment between cores.
static NEXT_SOURCE: IrqSpinLock<usize> = IrqSpinLock::new(1);

impl Source {
    pub const fn new(name: &'static str) -> Self {
        Self { name, id: AtomicU8::new(UNASSIGNED) }
    }

    /// Short name, as `dmesg` prints it.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The id stored in records, assigning one on first use.
    fn index(&'static self) -> usize {
        let id = self.id.load(Ordering::Acquire);
        if id != UNASSIGNED {
            return usize::from(id);
        }
        let mut next = NEXT_SOURCE.lock();
        // Another core may have assigned it while this one waited.
        let id = self.id.load(Ordering::Acquire);
        if id != UNASSIGNED {
            return usize::from(id);
        }
        if *next >= MAX_SOURCES {
            self.id.store(0, Ordering::Release);
            return 0;
        }
        let index = *next;
        *next += 1;
        SOURCES[index].store(ptr::from_ref(self).cast_mut(), Ordering::Release);
        self.id.store(index as u8, Ordering::Release);
        index
    }

    /// The source for a record's id; unknown ids read as [`KERNEL`].
    fn from_raw(raw: u8) -> &'static Source {
        SOURCES
            .get(usize::from(raw))
            // SAFETY: slots hold null or a pointer made from a `&'static Source` in `index`.
            .and_then(|slot| unsafe { slot.load(Ordering::Acquire).as_ref() })
            .unwrap_or(&KERNEL)
    }
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self, other)
    }
}

impl Eq for Source {}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Source({})", self.name)
    }
}

/// Severity of a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
}

impl Level {
    fn from_raw(raw: u8) -> Level {
        match raw {
            0 => Level::Error,
            1 => Level::Warn,
            3 => Level::Debug,
            _ => Level::Info,
        }
    }
}

/// Metadata for a record read from the ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u64,
    pub time_ns: u64,
    pub source: &'static Source,
    pub level: Level,
    /// Text bytes copied to the caller's buffer.
    pub len: usize,
}

/// Result of [`read_from`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    /// Requested record or oldest stored; `None` if no later record exists.
    pub record: Option<Record>,
    pub next_seq: u64,
    /// Records overwritten before the returned record.
    pub lost: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub capacity: usize,
    /// Bytes in use.
    pub used: usize,
    /// Sequence number of the oldest record still stored.
    pub first_seq: u64,
    /// Sequence number the next record will get.
    pub next_seq: u64,
    /// Records overwritten since boot.
    pub dropped: u64,
}

/// A line being put together from fragments.
struct Line {
    len: usize,
    level: Level,
    text: [u8; LINE_CAPACITY],
}

impl Line {
    const fn new() -> Self {
        Self { len: 0, level: Level::Info, text: [0; LINE_CAPACITY] }
    }
}

struct Log<const N: usize> {
    data: [u8; N],
    /// Monotonic byte positions; ring offsets are positions modulo `N`.
    head: u64,
    end: u64,
    first_seq: u64,
    next_seq: u64,
    dropped: u64,
    /// Cached position for sequential reads.
    hint_seq: u64,
    hint_pos: u64,
    lines: [Line; MAX_SOURCES],
}

impl<const N: usize> Log<N> {
    const fn new() -> Self {
        Self {
            data: [0; N],
            head: 0,
            end: 0,
            first_seq: 0,
            next_seq: 0,
            dropped: 0,
            hint_seq: 0,
            hint_pos: 0,
            lines: [const { Line::new() }; MAX_SOURCES],
        }
    }

    fn at(position: u64) -> usize {
        (position % N as u64) as usize
    }

    fn used(&self) -> usize {
        (self.end - self.head) as usize
    }

    fn copy_in(&mut self, position: u64, bytes: &[u8]) {
        for (offset, byte) in bytes.iter().enumerate() {
            self.data[Self::at(position + offset as u64)] = *byte;
        }
    }

    fn copy_out(&self, position: u64, bytes: &mut [u8]) {
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = self.data[Self::at(position + offset as u64)];
        }
    }

    fn read_u64(&self, position: u64) -> u64 {
        let mut bytes = [0u8; 8];
        self.copy_out(position, &mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn text_len(&self, position: u64) -> usize {
        let mut bytes = [0u8; 2];
        self.copy_out(position, &mut bytes);
        usize::from(u16::from_le_bytes(bytes))
    }

    fn evict_oldest(&mut self) -> bool {
        if self.head == self.end {
            return false;
        }
        self.head += (HEADER_LEN + self.text_len(self.head)) as u64;
        self.first_seq += 1;
        self.dropped += 1;
        true
    }

    fn append(&mut self, source: &'static Source, level: Level, text: &[u8]) {
        let size = HEADER_LEN + text.len();
        while N - self.used() < size {
            if !self.evict_oldest() {
                return;
            }
        }

        let mut header = [0u8; HEADER_LEN];
        header[0..2].copy_from_slice(&(text.len() as u16).to_le_bytes());
        header[2] = source.index() as u8;
        header[3] = level as u8;
        header[4] = RECORD_VERSION;
        header[8..16].copy_from_slice(&self.next_seq.to_le_bytes());
        header[16..24].copy_from_slice(&timer::now_ns().to_le_bytes());

        let start = self.end;
        self.copy_in(start, &header);
        self.copy_in(start + HEADER_LEN as u64, text);
        self.end += size as u64;
        self.next_seq += 1;
    }

    fn commit(&mut self, source: &'static Source) {
        let index = source.index();
        let len = self.lines[index].len;
        if len == 0 {
            return;
        }
        let level = self.lines[index].level;
        let mut text = [0u8; LINE_CAPACITY];
        text[..len].copy_from_slice(&self.lines[index].text[..len]);
        self.lines[index].len = 0;

        self.append(source, level, &text[..len]);
        echo(source, &text[..len]);
    }

    fn push(&mut self, source: &'static Source, level: Level, bytes: &[u8]) {
        let index = source.index();
        for &byte in bytes {
            match byte {
                b'\n' => self.commit(source),
                b'\r' => {}
                _ => {
                    if self.lines[index].len == 0 {
                        self.lines[index].level = level;
                    }
                    if self.lines[index].len == LINE_CAPACITY {
                        self.commit(source);
                        self.lines[index].level = level;
                    }
                    let at = self.lines[index].len;
                    self.lines[index].text[at] = byte;
                    self.lines[index].len = at + 1;
                }
            }
        }
    }

    fn stats(&self) -> Stats {
        Stats {
            capacity: N,
            used: self.used(),
            first_seq: self.first_seq,
            next_seq: self.next_seq,
            dropped: self.dropped,
        }
    }

    fn read_from(&mut self, seq: u64, text: &mut [u8]) -> Read {
        let mut wanted = seq;
        let mut lost = 0;
        if wanted < self.first_seq {
            lost = self.first_seq - wanted;
            wanted = self.first_seq;
        }
        if wanted >= self.next_seq {
            return Read { record: None, next_seq: self.next_seq.max(seq), lost };
        }

        // Reuse the cached position when it is still valid.
        let (mut at_seq, mut position) = if self.hint_seq >= self.first_seq && self.hint_seq <= wanted {
            (self.hint_seq, self.hint_pos)
        } else {
            (self.first_seq, self.head)
        };
        while at_seq < wanted {
            position += (HEADER_LEN + self.text_len(position)) as u64;
            at_seq += 1;
        }
        self.hint_seq = wanted;
        self.hint_pos = position;

        let full_len = self.text_len(position);
        let mut header = [0u8; HEADER_LEN];
        self.copy_out(position, &mut header);
        let copied = full_len.min(text.len());
        self.copy_out(position + HEADER_LEN as u64, &mut text[..copied]);

        Read {
            record: Some(Record {
                seq: self.read_u64(position + 8),
                time_ns: self.read_u64(position + 16),
                source: Source::from_raw(header[2]),
                level: Level::from_raw(header[3]),
                len: copied,
            }),
            next_seq: wanted + 1,
            lost,
        }
    }
}

static LOG: IrqSpinLock<Log<CAPACITY>> = IrqSpinLock::new(Log::new());

static ECHO: [AtomicBool; MAX_SOURCES] = [const { AtomicBool::new(false) }; MAX_SOURCES];

/// Echoes completed lines from `source` to serial when available.
pub fn set_echo(source: &'static Source, on: bool) {
    ECHO[source.index()].store(on, Ordering::Relaxed);
}

fn echo(source: &'static Source, text: &[u8]) {
    if !ECHO[source.index()].load(Ordering::Relaxed) {
        return;
    }
    // One line at a time, so concurrent loggers do not interleave.
    console::with_exclusive(|uart| {
        for byte in source.name().bytes().chain(": ".bytes()).chain(text.iter().copied()).chain("\r\n".bytes()) {
            uart.write_byte(byte);
        }
    });
}

/// Appends bytes to a line, committing on `\n` or at [`LINE_CAPACITY`].
pub fn write_fragment(source: &'static Source, level: Level, bytes: &[u8]) {
    // Assign the id before taking the log lock.
    source.index();
    LOG.lock().push(source, level, bytes);
}

/// Logs one line.
pub fn log(source: &'static Source, level: Level, args: fmt::Arguments<'_>) {
    struct Fragments(&'static Source, Level);

    impl fmt::Write for Fragments {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            write_fragment(self.0, self.1, text.as_bytes());
            Ok(())
        }
    }

    let _ = fmt::write(&mut Fragments(source, level), args);
    write_fragment(source, level, b"\n");
}

/// Returns ring statistics.
pub fn stats() -> Stats {
    LOG.lock().stats()
}

/// Copies the record at `seq`, or the oldest stored record after it.
pub fn read_from(seq: u64, text: &mut [u8]) -> Read {
    LOG.lock().read_from(seq, text)
}

/// Formats one log record.
fn print_record(out: &mut dyn fmt::Write, record: &Record, text: &[u8]) -> fmt::Result {
    let micros = record.time_ns / 1_000;
    write!(out, "[{:>5}.{:06}] {}: ", micros / 1_000_000, micros % 1_000_000, record.source.name())?;
    for &byte in text {
        // Firmware text is ASCII; anything else would only garble the console.
        out.write_char(if byte == b'\t' || (0x20..0x7F).contains(&byte) { byte as char } else { '?' })?;
    }
    out.write_char('\n')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dump {
    /// Sequence number to resume from.
    pub next_seq: u64,
    /// Records overwritten before printing.
    pub lost: u64,
}

/// Prints records from `from_seq` onward, oldest first, without holding the lock.
pub fn dump(out: &mut dyn fmt::Write, from_seq: u64) -> Dump {
    let mut text = [0u8; LINE_CAPACITY];
    let mut cursor = from_seq;
    let mut lost = 0;
    loop {
        let read = read_from(cursor, &mut text);
        lost += read.lost;
        cursor = read.next_seq;
        let Some(record) = read.record else { break };
        if print_record(out, &record, &text[..record.len]).is_err() {
            break;
        }
    }
    Dump { next_seq: cursor, lost }
}

/// Prints the last `count` records without waiting for the lock.
pub fn dump_tail_nowait(out: &mut dyn fmt::Write, count: u64) {
    let mut text = [0u8; LINE_CAPACITY];
    let mut cursor = match LOG.try_lock() {
        Some(log) => log.next_seq.saturating_sub(count).max(log.first_seq),
        None => return,
    };
    loop {
        let read = {
            let Some(mut log): Option<IrqSpinLockGuard<'_, Log<CAPACITY>>> = LOG.try_lock() else { return };
            log.read_from(cursor, &mut text)
        };
        cursor = read.next_seq;
        let Some(record) = read.record else { break };
        if print_record(out, &record, &text[..record.len]).is_err() {
            break;
        }
    }
}

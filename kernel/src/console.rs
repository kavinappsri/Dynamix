//! Console over `InputStream` & `OutputStream`

use alloc::string::String;

use crate::io::{InputStream, OutputStream};

/// The longest line [`Console::read_line`] accepts.
const MAX_LINE: usize = 256;

/// Where `read_line` is within a terminal escape sequence.
#[derive(Clone, Copy)]
enum Escape {
    None,
    Started,
    Sequence,
}

/// Basic text and line input I/O over borrowed streams.
pub struct Console<'a> {
    input: &'a dyn InputStream,
    output: &'a dyn OutputStream,
}

impl<'a> Console<'a> {
    /// Creates a console
    pub const fn new(input: &'a dyn InputStream, output: &'a dyn OutputStream) -> Self {
        Self { input, output }
    }

    /// Writes `text` without `\n`
    pub fn write(&self, text: &str) {
        self.output.write_str(text);
    }

    /// Writes `text` followed `\n`
    pub fn writeln(&self, text: &str) {
        self.output.write_str(text);
        self.output.write_str("\n");
    }

    /// Reads one line into `buffer`.
    ///
    /// Only printable ASCII is kept, up to [`MAX_LINE`] characters. Terminal
    /// escape sequences, such as arrow keys, are swallowed.
    pub fn read_line(&mut self, buffer: &mut String) {
        let mut escape = Escape::None;
        loop {
            let byte = self.input.read_byte();

            escape = match (escape, byte) {
                (Escape::Started, b'[' | b'O') => Escape::Sequence,
                (Escape::Sequence, 0x40..=0x7E) => Escape::None,
                (Escape::Sequence, _) => Escape::Sequence,
                (_, 0x1B) => Escape::Started,
                _ => {
                    match byte {
                        b'\n' | b'\r' => {
                            self.output.write_byte(b'\n');
                            return;
                        }
                        b'\x08' | b'\x7F' => {
                            if buffer.pop().is_some() {
                                self.write("\x08 \x08");
                            }
                        }
                        b'\t' | b' '..=b'~' if buffer.len() < MAX_LINE => {
                            let byte = if byte == b'\t' { b' ' } else { byte };
                            buffer.push(char::from(byte));
                            self.output.write_byte(byte);
                        }
                        _ => {}
                    }
                    Escape::None
                }
            };
        }
    }
}

impl<'a> core::fmt::Write for Console<'a> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.output.write_str(s);
        Ok(())
    }
}
//! Text output on a framebuffer.

use dx_arch::sync::IrqSpinLock;
use dx_platform::device::class::framebuffer::Framebuffer;

use crate::font::{self, GLYPH_HEIGHT, GLYPH_WIDTH};
use crate::io::OutputStream;

/// Colors are `0x00RRGGBB`
const FOREGROUND: u32 = 0x00_E0_E0_E0;
const BACKGROUND: u32 = 0x00_00_00_00;

const MAX_SCALE: usize = 4;
const MAX_CELL_WIDTH: usize = GLYPH_WIDTH * MAX_SCALE;

const TAB_WIDTH: usize = 8;

/// text grid and cursor
struct Grid<'a> {
    framebuffer: &'a dyn Framebuffer,
    /// Pixels per glyph pixel, both directions.
    scale: usize,
    cols: usize,
    rows: usize,
    /// Pixel position of the top-left cell
    origin_x: usize,
    origin_y: usize,
    /// Cursor cell. `col == cols` means the line is full
    col: usize,
    row: usize,
    background: u32,
    overflow: Overflow,
    /// Off to measure text: the cursor moves, unbounded, and nothing is drawn.
    draw: bool,
}

/// What happens to text below the last row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Overflow {
    /// Clear the screen and carry on from the top.
    Restart,
    /// Drop it, keeping what was written first.
    Discard,
}

impl<'a> Grid<'a> {
    /// `None` if the framebuffer is too small
    fn new(framebuffer: &'a dyn Framebuffer, background: u32, overflow: Overflow) -> Option<Self> {
        let (width, height) = framebuffer.dimensions();

        // At least 80 columns and 25 rows
        let scale = (width / 640).min(height / 400).clamp(1, MAX_SCALE);
        let (cell_width, cell_height) = (GLYPH_WIDTH * scale, GLYPH_HEIGHT * scale);
        let (cols, rows) = (width / cell_width, height / cell_height);
        if cols == 0 || rows == 0 {
            return None;
        }

        let mut display = Self {
            framebuffer,
            scale,
            cols,
            rows,
            origin_x: (width - cols * cell_width) / 2,
            origin_y: (height - rows * cell_height) / 2,
            col: 0,
            row: 0,
            background,
            overflow,
            draw: true,
        };
        display.clear();
        Some(display)
    }

    fn clear(&mut self) {
        self.framebuffer.fill(self.background);
        self.col = 0;
        self.row = 0;
    }

    /// Interprets one byte of terminal output.
    /// 
    /// Currently, UTF-8 is drawn as a single `?`
    fn put_byte(&mut self, byte: u8) {
        match byte {
            b'\n' => self.newline(),
            b'\r' => self.col = 0,
            0x08 => self.backspace(),
            b'\t' => loop {
                self.put_glyph(b' ');
                if self.col.is_multiple_of(TAB_WIDTH) {
                    break;
                }
            },
            0x20..=0x7E => self.put_glyph(byte),
            // continuation bytes of a utf-8 sequence
            0x80..=0xBF => {}
            0xC0..=0xFF => self.put_glyph(b'?'),
            _ => {}
        }
    }

    fn newline(&mut self) {
        self.col = 0;
        self.row += 1;
        if self.row >= self.rows && self.overflow == Overflow::Restart {
            self.clear();
        }
    }

    /// Moves the cursor one cell back, without erasing.
    fn backspace(&mut self) {
        if self.col > 0 {
            self.col -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.cols - 1;
        }
    }

    fn put_glyph(&mut self, byte: u8) {
        if self.col >= self.cols {
            self.newline();
        }
        if self.draw && self.row >= self.rows {
            return;
        }
        if let Some(glyph) = font::glyph(byte) {
            self.draw_cell(glyph);
        }
        self.col += 1;
    }

    /// Draws `glyph` in the cursor's cell.
    ///
    /// One pixel row at a time: fault reports are drawn on stacks as small as 4 KiB.
    fn draw_cell(&self, glyph: &[u8; GLYPH_HEIGHT]) {
        if !self.draw {
            return;
        }
        let scale = self.scale;
        let (cell_width, cell_height) = (GLYPH_WIDTH * scale, GLYPH_HEIGHT * scale);
        let x = self.origin_x + self.col * cell_width;
        let y = self.origin_y + self.row * cell_height;

        for (glyph_y, &bits) in glyph.iter().enumerate() {
            let mut line = [self.background; MAX_CELL_WIDTH];
            for glyph_x in 0..GLYPH_WIDTH {
                // Bit 0 is the leftmost pixel of the row.
                if (bits >> glyph_x) & 1 != 0 {
                    line[glyph_x * scale..][..scale].fill(FOREGROUND);
                }
            }
            for dy in 0..scale {
                // The cell lies inside the grid, which lies inside the screen, so this cannot fail.
                let _ = self.framebuffer.blit_xrgb8888(x, y + glyph_y * scale + dy, &line[..cell_width], cell_width, 1);
            }
        }
    }

    fn put_str(&mut self, text: &str) {
        for byte in text.bytes() {
            self.put_byte(byte);
        }
    }
}

/// A [`Framebuffer`] used as a text screen.
pub struct TextDisplay<'a> {
    grid: IrqSpinLock<Grid<'a>>,
}

impl<'a> TextDisplay<'a> {
    pub fn new(framebuffer: &'a dyn Framebuffer) -> Option<Self> {
        let grid = Grid::new(framebuffer, BACKGROUND, Overflow::Restart)?;
        Some(Self { grid: IrqSpinLock::new(grid) })
    }

    /// Writes `text` unless the screen is in use. Returns whether it was written.
    pub fn try_write_str(&self, text: &str) -> bool {
        self.grid.try_lock().map(|mut grid| grid.put_str(text)).is_some()
    }
}

impl OutputStream for TextDisplay<'_> {
    fn write_byte(&self, byte: u8) {
        self.grid.lock().put_byte(byte);
    }

    /// Takes the lock once for the whole string instead of per byte.
    fn write_str(&self, text: &str) {
        self.grid.lock().put_str(text);
    }
}

/// A screen for a fatal report. It has its own cursor and takes no lock, since
/// the fault may have happened while [`TextDisplay`]'s was held.
pub struct FaultScreen<'a>(Grid<'a>);

impl<'a> FaultScreen<'a> {
    /// Clears the screen to `background`. `None` if the framebuffer is too small.
    pub fn new(framebuffer: &'a dyn Framebuffer, background: u32) -> Option<Self> {
        Grid::new(framebuffer, background, Overflow::Discard).map(Self)
    }
}

impl FaultScreen<'_> {
    pub fn rows_left(&self) -> usize {
        self.0.rows.saturating_sub(self.0.row)
    }

    /// How many rows the output of `write` would take from here. Draws nothing.
    pub fn measure(&self, write: impl FnOnce(&mut dyn core::fmt::Write)) -> usize {
        let mut probe = FaultScreen(Grid { draw: false, ..self.0 });
        write(&mut probe);
        probe.0.row - self.0.row
    }
}

impl core::fmt::Write for FaultScreen<'_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        self.0.put_str(text);
        Ok(())
    }
}

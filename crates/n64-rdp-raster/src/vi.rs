//! The VI's registers: which image they show, and where its dots are.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `hle/rt64_vi.cpp`. Where the dots are is as `docs/hw/rdp.md` describes it for `n64-rdp`, and
//! not as the base places them in its window.

use n64_rdp::Parity;

use crate::modes::{SIZ_16, SIZ_32};
use crate::{Picture, ViRegisters};

/// What the registers show, at the console's size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub origin: u32,
    /// Pixels from one line of the image to the next.
    pub width: u32,
    pub siz: u8,
    pub serrate: bool,
    pub gamma: bool,
    /// Random low bits go into each dot, and `noise` makes them others in each field.
    pub dither: bool,
    pub noise: u32,
    /// The first dot and row, on the television's whole picture.
    pub at: [u32; 2],
    pub size: [u32; 2],
    pub whole_height: u32,
    /// The image's pixel at the first dot, and how far it is to the next one.
    pub first: [f32; 2],
    pub step: [f32; 2],
    pub field: Option<Parity>,
}

/// The dots at the start and at the end of a line that the VI does not show.
const HIDDEN: [i32; 2] = [8, 7];
const COLUMNS: i32 = 640;

impl View {
    /// Nothing when the VI is off or shows no dot.
    pub fn new(registers: &ViRegisters, field: u64) -> Option<View> {
        let r = &registers.0;
        let siz = match r[0] & 3 {
            2 => SIZ_16,
            3 => SIZ_32,
            _ => return None,
        };
        let serrate = r[0] & (1 << 6) != 0;
        // PAL has 625 half lines in a field, and NTSC and MPAL have 525.
        let pal = r[6] & 0x3FF > 550;
        let (first_column, first_row, rows) = if pal { (128, 44, 288) } else { (108, 34, 240) };

        let start = ((r[9] >> 16) & 0x3FF) as i32 - first_column;
        let end = (r[9] & 0x3FF) as i32 - first_column;
        let left = if start < 0 { 0 } else { start + HIDDEN[0] };
        let right = if end > COLUMNS { COLUMNS } else { end - HIDDEN[1] };
        let row_start = (((r[10] >> 16) & 0x3FF) as i32 - first_row).div_euclid(2);
        let row_end =
            row_start + ((r[10] & 0x3FF) as i32 - ((r[10] >> 16) & 0x3FF) as i32).div_euclid(2);
        let (top, bottom) = (row_start.max(0), row_end.min(rows));
        let width = r[2] & 0xFFF;
        if right <= left || bottom <= top || width == 0 {
            return None;
        }

        let step = [r[12] & 0xFFF, r[13] & 0xFFF].map(|v| v as f32 / 1024.0);
        let offset = [(r[12] >> 16) & 0xFFF, (r[13] >> 16) & 0xFFF].map(|v| v as f32 / 1024.0);
        Some(View {
            origin: r[1] & 0xFF_FFFF,
            width,
            siz,
            serrate,
            gamma: r[0] & (1 << 3) != 0,
            dither: r[0] & (1 << 2) != 0,
            noise: field as u32,
            at: [left as u32, top as u32],
            size: [(right - left) as u32, (bottom - top) as u32],
            whole_height: rows as u32,
            first: [
                offset[0] + (left - start) as f32 * step[0],
                offset[1] + (top - row_start) as f32 * step[1],
            ],
            step,
            // As the exact RDP has it: a test compares the two.
            field: serrate.then_some(if r[4] & 1 != 0 { Parity::Even } else { Parity::Odd }),
        })
    }

    /// The rows of the image that the picture takes something from, counted from the origin.
    pub fn rows(&self) -> u32 {
        (self.first[1] + (self.size[1] - 1) as f32 * self.step[1]).max(0.0) as u32 + 2
    }

    pub fn picture(&self, scale: u32) -> Picture {
        Picture {
            width: self.size[0] * scale,
            height: self.size[1] * scale,
            field: self.field,
            whole: [COLUMNS as u32 * scale, self.whole_height * scale],
            at: self.at.map(|v| v * scale),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 320 by 237 pixels of 16 bits, as many games set the VI up.
    fn usual() -> ViRegisters {
        ViRegisters([
            0x0000_320E,
            0x0010_0280,
            320,
            2,
            0,
            0x03E5_2239,
            525,
            0xC15,
            0x0C15_0C15,
            0x006C_02EC,
            0x0025_01FF,
            0x000E_0204,
            0x200,
            0x400,
        ])
    }

    #[test]
    fn a_usual_picture_has_625_by_237_dots() {
        let view = View::new(&usual(), 0).unwrap();
        assert_eq!((view.size, view.at, view.whole_height), ([625, 237], [8, 1], 240));
        assert_eq!((view.first, view.step), ([4.0, 0.0], [0.5, 1.0]));
        assert_eq!((view.siz, view.rows(), view.field), (SIZ_16, 238, None));
        let picture = view.picture(2);
        assert_eq!((picture.width, picture.height, picture.whole), (1250, 474, [1280, 480]));
    }

    #[test]
    fn a_line_that_is_cut_off_keeps_its_ends() {
        let mut registers = usual();
        registers.0[9] = 100 << 16 | 760;
        let view = View::new(&registers, 0).unwrap();
        assert_eq!((view.size[0], view.at[0], view.first[0]), (640, 0, 4.0));
    }

    #[test]
    fn a_vi_that_is_off_shows_nothing() {
        let mut registers = usual();
        registers.0[0] = 0;
        assert_eq!(View::new(&registers, 0), None);
        let mut registers = usual();
        registers.0[9] = 0;
        assert_eq!(View::new(&registers, 0), None);
    }
}

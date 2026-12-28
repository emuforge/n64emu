//! The RDP, and the VI's filters, on Vulkan.
//!
//! **The interface is emuforge's, and what is behind it is a port of paraLLEl-RDP** (MIT, by Themaister; `ATTRIBUTION.md`), which comments
//! here call the base.
//! It knows no time, no registers of the command interface and no console: it gets commands, RDRAM and the VI's registers,
//! and gives back RDRAM and a picture. **How long the GPU takes is never seen,** and neither is when a shader was compiled. The console
//! decides from its own time when a command's results are there, and calls [`Rdp::finish`] before anything can see them.
//!
//! # Memory
//! [`Rdram`] owns ordinary bytes, and the GPU has its own copy. Only changed pages are copied, at fixed points of the list of commands and in
//! [`Rdp::finish`]. So a call to `finish` that is missing gives old or wrong bytes, the same each time, and never undefined behavior.
//!
//! # Errors
//! After an [`Error`], nothing here panics and [`Memory::bytes`] can still be read, but RDRAM is **not** what the RDP would have left. The console
//! stops and says so, or goes on with a new [`Rdp`] and a whole state. It never goes on from that memory.
#![deny(unsafe_code)]

mod batch;
mod compile;
mod memory;
#[cfg(any(target_os = "android", target_os = "macos"))]
mod pictures;
mod rdp;
mod renderer;
mod shaders;
#[cfg(unix)]
mod share;
mod vi;
mod vulkan;

pub use batch::Overlaps;
pub use memory::{Memory, PAGE, Rdram};
#[cfg(any(target_os = "android", target_os = "macos"))]
pub use pictures::Shown;
pub use rdp::{Rdp, RdpState};
use renderer::Why;
#[cfg(unix)]
pub use share::{DmabufEvent, DmabufFrame, Shared, SharedBuffer, SharedPicture};
pub use vulkan::{Device, FrontEnd, Gpu, load_entry};

/// The VI's registers, in their order from 04400000.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViRegisters(pub [u32; 14]);

/// Which rows of the whole interlaced picture a field has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parity {
    /// Rows 0, 2, 4 and so on.
    Even,
    /// Rows 1, 3, 5 and so on.
    Odd,
}

/// What [`Rdp::picture`] made: **only the dots that the VI shows,** each with alpha 255, without a border. The default one has no pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    /// Pixels in a row.
    pub width: u32,
    /// Rows in the picture. Interlaced, these are only the rows of this field.
    pub height: u32,
    /// The field, if the picture is interlaced. The console weaves the fields, and nothing here keeps the last one.
    pub field: Option<Parity>,
    /// **The whole picture that a television shows, in the same dots,** of which this is a part: 640 by 240 (288 on PAL) for each field, times
    /// the scale. It has the shape of the television's picture, 4:3, so a front end shows the dots at that shape. The rest of it is never
    /// shown by the VI, and is not made.
    pub whole: [u32; 2],
    /// Where this picture is in the whole one: its first column and row.
    pub at: [u32; 2],
}

/// **For developers:** how often this process waited for the GPU for one reason, and for how long. Only numbers, in no state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wait {
    /// How often.
    pub count: u64,
    /// The host's time, in nanoseconds, only while [`Rdp::time_waits`] is on.
    pub nanos: u64,
}

/// **For developers:** why this process waited for the GPU, since the [`Rdp`] was made. It changes no result, and is in no state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Waits {
    /// [`Rdp::finish`], also inside of a picture or a state: what the GPU wrote, copied back to RDRAM.
    pub finish: Wait,
    /// A picture's own result.
    pub picture: Wait,
    /// [`Rdp::save`]'s TMEM, and [`Rdp::load`] or [`Rdp::reset`].
    pub state: Wait,
    /// The GPU was so many submissions behind that the oldest one was waited for.
    pub full: Wait,
}

impl Waits {
    /// All of them, by name.
    #[must_use]
    pub fn all(&self) -> [(&'static str, Wait); 4] {
        [
            ("finish", self.finish),
            ("picture", self.picture),
            ("state", self.state),
            ("full", self.full),
        ]
    }

    /// The host's time in all of them, in nanoseconds.
    #[must_use]
    pub fn nanos(&self) -> u64 {
        self.all().iter().map(|(_, wait)| wait.nanos).sum()
    }
}

/// What went wrong with Vulkan, or with how a function was called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// The device was lost (`VK_ERROR_DEVICE_LOST`). It cannot be used again: a new one has to be opened.
    pub device_lost: bool,
    /// What failed, in words for a log.
    pub message: String,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// How many 64-bit words the command that starts with `first` has: 1, 2, or 4 to 22 for a triangle.
///
/// From the command formats: a triangle has 4 words for its edges, 8 more for color, 8 more for texture coordinates and 2 more for depth.
/// A texture rectangle has 2. All others have 1, and so do numbers that are no command.
#[must_use]
pub const fn length(first: u64) -> usize {
    let command = (first >> 56) & 0x3F;
    match command {
        0x08..=0x0F => {
            (4 + (command >> 2 & 1) * 8 + (command >> 1 & 1) * 8 + (command & 1) * 2) as usize
        }
        0x24 | 0x25 => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::length;

    #[test]
    fn each_kind_of_triangle_has_the_length_of_its_parts() {
        let lengths: Vec<usize> = (0x08..0x10).map(|command: u64| length(command << 56)).collect();
        assert_eq!(lengths, [4, 6, 12, 14, 12, 14, 20, 22]);
    }

    #[test]
    fn all_other_commands_have_one_word_and_texture_rectangles_have_two() {
        for command in (0..0x40u64).filter(|c| !(0x08..0x10).contains(c)) {
            let expected = if matches!(command, 0x24 | 0x25) { 2 } else { 1 };
            // The two highest bits are not part of the command.
            for high in 0..4 {
                assert_eq!(length((high << 6 | command) << 56), expected, "{command:#x}");
            }
        }
    }
}

//! The Nintendo 64 as a library.
//!
//! The app (`apps/n64emu`, forge-app's standalone mode) uses it through emuforge's
//! own interface, and so do the lab, `n64emu-dev` and the tests.
//! The core has no window, sound device, gamepad, clock or file dialog: a mode
//! gives it input and shows what it makes. The same settings, game and input
//! give the same output on every machine.
//!
//! **What a front end does:**
//! 1. [`Console::new`] with a game's file and [`Options`], which have what was kept. **A save that cannot be read is an error of its
//!    own, [`StartError::Save`]. Nobody writes over that file.**
//! 2. [`Console::run_frame`] with what is held, for each frame. Then [`Console::picture`] and [`Console::sound`], if they are
//!    wanted. **Neither changes the console,** so a frame that nobody looks at leaves the same state.
//! 3. [`Weaver`], to put the fields of interlaced pictures together.
//! 4. [`Console::battery`] and [`Console::pak`], when their numbers of changes are others than before, and at the end. Before that,
//!    [`Loaded`] has what a state replaced.
//!
//! `docs/architecture.md` says how it is put together.
#![forbid(unsafe_code)]

mod ai;
mod bus;
mod calls;
mod console;
mod dpc;
mod joined;
mod machine;
mod memory;
mod mi;
mod no_rdp;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod packet_rdp;
mod parts;
mod pi;
#[doc(hidden)]
pub mod programs;
mod rcp;
mod rdram;
#[cfg(not(target_arch = "wasm32"))]
mod real_rdp;
mod settings;
mod si;
#[cfg(test)]
mod tests;
mod time;
mod timing;
mod trial;
mod vi;
mod weaver;

use forge_state::state_enum;

pub use ai::SOUND_RATE;
pub use bus::{Access, Chip, Probe, Stops};
#[cfg(target_arch = "wasm32")]
pub use calls::CallStats;
pub use calls::{CallsEnded, PartCalls};
#[cfg(not(target_arch = "wasm32"))]
pub use console::PacketConsole;
pub use console::{
    ChosenBy, Cic, Console, GENERAL, Graphics, Guesses, Loaded, NinthBits, OddRegisterWrites,
    Options, Snapshot, StartError,
};
pub use joined::{Exception, Unknown};
pub use memory::{RdpCounts, USERS, User};
#[cfg(not(target_arch = "wasm32"))]
pub use n64_jit::CallStats;
pub use n64_vr4300::WaitCounts;
#[cfg(target_arch = "wasm32")]
pub use packet_rdp::{GraphicsDevice, graphics_devices};
pub use parts::RspCounts;
pub use rdram::ChipState;
#[cfg(not(target_arch = "wasm32"))]
pub use real_rdp::{GraphicsDevice, graphics_devices};
pub use settings::{BUTTONS, Button, PLAYER_SETTINGS, SETTINGS, STICK, Setting};
pub use weaver::Weaver;

/// What has to be the same for two runs to be the same, besides the game, the settings and the input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerOn {
    /// What every byte of RAM holds when the console is turned on. **What it really holds is not known, so this is a choice.** The ninth
    /// bits are as the RDP's crate has them.
    pub ram_fill: u8,
    /// What the console's random numbers, if it has any, start from.
    pub seed: u64,
    /// The player's time when the console is turned on, for a cartridge with a clock. From then on, the clock goes on with the
    /// console's own time. Without it, it goes on from where it was when the save was made. **The core never asks the computer for it.**
    pub time: Option<LocalTime>,
}

/// The player's date and time of day: seconds since the start of 1970, **in local time.**
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalTime(pub i64);

/// Which console it is. The picture's and the sound's clocks depend on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Region {
    /// North America, Japan and others.
    #[default]
    Ntsc,
    /// Europe and Australia.
    Pal,
    /// Brazil.
    Mpal,
}
state_enum!(Region { Ntsc, Pal, Mpal });

/// What is held on one controller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pad {
    /// A bit for each of [`BUTTONS`], with the first one in bit 0.
    pub buttons: u16,
    /// The stick. To the right is positive.
    pub x: i8,
    /// Up is positive.
    pub y: i8,
}

/// What is plugged into a controller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Pak {
    /// Nothing.
    #[default]
    None,
    /// A Controller Pak with this data, which keeps saves. It has 32 KB, and what is missing is 0.
    Memory(Vec<u8>),
    /// A Rumble Pak.
    Rumble,
}

/// Which rows of a whole interlaced picture a field has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parity {
    /// Rows 0, 2, 4 and so on.
    Even,
    /// Rows 1, 3, 5 and so on.
    Odd,
}

/// What [`Console::shared_picture`] gave: a picture that a front end reads straight from the GPU's memory, with no copy.
#[cfg(unix)]
#[derive(Debug, Default)]
pub struct SharedFrame {
    /// When this is not empty, the front end drops every buffer that it had, without signaling them, after the GPU is done with them, and
    /// imports these before it uses `picture` (`n64-rdp`'s `Shared` says how, and forge-app's `Screen` does it).
    pub buffers: Vec<SharedBuffer>,
    /// The picture that the call before started, or `None` when it started none or the VI showed nothing.
    pub picture: Option<SharedPicture>,
}

/// A picture in a [`SharedBuffer`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedPicture {
    /// Its buffer's id.
    pub id: u32,
    /// As [`Console::picture`] gives it, but **woven**: interlaced, `height` has the rows of both fields, while `whole` and `at` count a
    /// field's rows.
    pub picture: Picture,
    /// Bytes from one row to the next, a multiple of 4, with 4 bytes for each dot, red first. Rows go from the top down.
    pub stride: u32,
    /// Where the first row starts in the buffer.
    pub offset: u64,
}

/// A linear DMA-BUF picture rendered directly by the GPU for zero-copy streaming hosts.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufPicture {
    /// Monotonic non-zero ring slot id (unique across reallocations).
    pub id: u64,
    /// Borrowed Linux DRM PRIME DMA-BUF file descriptor (`DRM_FORMAT_ABGR8888`, linear).
    pub fd: std::os::fd::RawFd,
    /// Woven picture metadata.
    pub picture: Picture,
    /// Bytes from one row to the next (aligned to 256 bytes).
    pub stride: u32,
    /// Byte offset of row 0 in the DMA-BUF.
    pub offset: u64,
}

/// Callback event emitted by [`Console::dmabuf_picture`] for a streaming host.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmabufEvent {
    /// Wait until the host encoder has finished reading slot `id` (`0` = all in-flight slots).
    Wait(u64),
    /// Present the completed previous frame's DMA-BUF, or `None` during warmup / blank VI.
    Present(Option<DmabufPicture>),
}

#[cfg(unix)]
pub use n64_rdp::SharedBuffer;

/// What [`Console::show_picture`] gives.
#[cfg(any(target_os = "android", target_os = "macos"))]
#[derive(Debug)]
pub enum GpuPicture {
    /// A picture for the system to show, and what it is: **woven,** as in [`SharedPicture::picture`].
    New(forge_gpu_picture::Frame, Picture),
    /// There is no new one, and the one before it stays.
    Same,
    /// The VI shows nothing.
    Blank,
    /// The GPU cannot give its pictures so, and why. The console goes on, and gives pixels.
    Gone(String),
}

/// What [`Console::picture`] gave.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    /// Dots in a row.
    pub width: u32,
    /// How many rows there are. When it is interlaced, these are only this field's.
    pub height: u32,
    /// Which field it is, when it is interlaced.
    pub field: Option<Parity>,
    /// **The whole picture of a television, in the same dots,** of which this is the part that the VI shows: 640 by 240 (288 on PAL) for
    /// each field. It has a television's shape, 4:3, so a dot's width is to its height as `4 * whole[1]` is to `3 * whole[0]` (with two
    /// fields woven, `whole[1]` counts twice). The picture is shown at `4 * width / whole[0]` by `3 * height / whole[1]`. The VI shows
    /// nothing in the rest, which is not made.
    pub whole: [u32; 2],
    /// Where this picture is in the whole one: its first column and row.
    pub at: [u32; 2],
}

/// How often something happened whose meaning is not clear, so that it can be counted in games. It is in no state, and
/// changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counter {
    /// What it was.
    pub name: &'static str,
    /// How often.
    pub count: u64,
}

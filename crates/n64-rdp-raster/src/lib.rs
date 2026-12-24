//! Pictures of what the RDP draws, made with the GPU's triangle hardware, at 1, 2 or 4 times the size.
//!
//! **The interface is emuforge's, and what is behind it is a port of RT64's renderer** (MIT, by the RT64 contributors; `ATTRIBUTION.md`),
//! which comments here call the base.
//!
//! **It only makes pictures.** `n64-rdp` still does every command exactly and owns RDRAM, TMEM and states, so nothing that a game can see
//! depends on this crate. It gets the same commands, reads RDRAM, and never writes there.
//!
//! # Memory
//! [`Source`] is valid only during the call that has it: what a later pass needs is copied before the call returns. The framebuffers that
//! commands drew are kept here at the larger size. RDRAM is asked only for what commands did not draw, or what something else changed since.
//!
//! # Errors
//! After an [`Error`] the console drops the [`Raster`] and shows the exact pictures. Nothing here panics or stops a game.
#![deny(unsafe_code)]

use std::ops::Range;

pub use n64_rdp::{Error, Picture, ViRegisters};
#[cfg(unix)]
pub use n64_rdp::{DmabufEvent, Shared};

/// RDRAM, as the console has it.
pub trait Source {
    /// The bytes as they are now, without waiting. Where the exact RDP is not done yet, they are those from before its commands.
    fn now(&mut self, range: Range<u32>) -> &[u8];
    /// The bytes after all commands of the calls before this one. **It can wait for the exact RDP's GPU,** so it is only for bytes that
    /// commands drew and that this crate has no framebuffer for.
    ///
    /// # Errors
    /// The exact RDP failed.
    fn exact(&mut self, range: Range<u32>) -> Result<&[u8], Error>;
}

/// The renderer, on a Vulkan device of its own.
#[derive(Debug)]
pub struct Raster {}

fn missing<T>() -> Result<T, Error> {
    Err(Error { device_lost: false, message: "the raster renderer is not ported yet".into() })
}

impl Raster {
    /// A renderer on the device with this UUID ([`n64_rdp::Gpu::uuids`]), for a console with `rdram_size` bytes of RDRAM.
    ///
    /// # Errors
    /// The device is not there, or it lacks something that the renderer needs.
    pub fn new(_device: [u8; 16], _rdram_size: u32) -> Result<Self, Error> {
        missing()
    }

    /// 1, 2 or 4 times the size, from the next command on.
    ///
    /// # Errors
    /// Another scale, or the GPU has no memory for it.
    pub fn set_scale(&mut self, _scale: u32) -> Result<(), Error> {
        missing()
    }

    /// Whole commands, in order, before the exact RDP gets the same ones.
    ///
    /// # Errors
    /// The GPU failed.
    pub fn commands(&mut self, _words: &[u64], _memory: &mut dyn Source) -> Result<(), Error> {
        missing()
    }

    /// Something other than the RDP wrote here: the processor, or a DMA. **It is called for each write,** some as small as 8 bytes, so it
    /// only notes the range. The bytes are there by the next commands or picture.
    pub fn written(&mut self, _range: Range<u32>) {}

    /// A state was loaded or the console was reset: all framebuffers are forgotten, and TMEM is this. What commands set is unknown until
    /// the game sets it again, which it does for each frame.
    pub fn restart(&mut self, _tmem: &[u8]) {}

    /// Starts the picture that the VI shows with these registers, and does not wait for it. A framebuffer that no command drew is taken
    /// from `memory`. The dots are placed as [`n64_rdp::Rdp::picture_scaled`] has them.
    ///
    /// # Errors
    /// The GPU failed.
    pub fn start_picture(
        &mut self,
        _registers: &ViRegisters,
        _field: u64,
        _memory: &mut dyn Source,
    ) -> Result<(), Error> {
        missing()
    }

    /// The picture that was started last, when the GPU is done with it, or nothing.
    ///
    /// # Errors
    /// The GPU failed.
    pub fn take_picture(&mut self, _rgba: &mut Vec<u8>) -> Result<Option<Picture>, Error> {
        missing()
    }

    /// Turns shared pictures on or off, with the rules of [`n64_rdp::Rdp::share`].
    ///
    /// # Errors
    /// The device cannot export its memory. The renderer goes on, and gives pixels.
    #[cfg(unix)]
    pub fn share(&mut self, _on: bool) -> Result<(), Error> {
        missing()
    }

    /// As [`n64_rdp::Rdp::shared_picture`], with this renderer's picture.
    ///
    /// # Errors
    /// The GPU failed, or sharing is off.
    #[cfg(unix)]
    pub fn shared_picture(
        &mut self,
        _registers: &ViRegisters,
        _field: u64,
        _memory: &mut dyn Source,
        _follows: bool,
    ) -> Result<Shared, Error> {
        missing()
    }

    /// As [`n64_rdp::Rdp::dmabuf_picture`], with this renderer's picture. Its slot ids start above `1 << 32`, so that a host that saw the
    /// exact RDP's slots never takes one for the other.
    ///
    /// # Errors
    /// The GPU failed, or it cannot export its pictures.
    #[cfg(unix)]
    pub fn dmabuf_picture<E>(
        &mut self,
        _registers: &ViRegisters,
        _field: u64,
        _memory: &mut dyn Source,
        _follows: bool,
        _f: impl FnMut(DmabufEvent) -> Result<(), E>,
    ) -> Result<Result<(), E>, Error> {
        missing()
    }
}

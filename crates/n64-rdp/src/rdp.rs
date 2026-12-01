//! The RDP as the console uses it.

use std::ops::Range;
use std::sync::Arc;

use forge_state::StateIo;

use crate::{Error, Picture, Rdram, ViRegisters};

/// The RDP and the VI's filters, with their state.
#[derive(Debug)]
pub struct Rdp {
    owner: Arc<()>,
    pending: Vec<Range<u32>>,
    pending_writes: Vec<Range<u32>>,
}

impl Rdp {
    /// Not there yet: the port is being written, so everything that needs the GPU gives this error.
    fn missing<T>(&self, memory: &Rdram) -> Result<T, Error> {
        let message = if Arc::ptr_eq(&self.owner, &memory.owner) {
            "the port is not there yet"
        } else {
            "this RDRAM belongs to another Rdp"
        };
        Err(Error { device_lost: false, message: message.into() })
    }

    /// Takes whole commands, in order. The console cuts them with [`crate::length`]. What is left at the end, if it is no whole command, is ignored.
    ///
    /// # Errors
    /// Vulkan failed, or `memory` belongs to another [`Rdp`].
    pub fn commands(&mut self, words: &[u64], memory: &mut Rdram) -> Result<(), Error> {
        let _ = words;
        self.missing(memory)
    }

    /// Waits for all commands. Then `memory` is as the RDP left it, and nothing is pending.
    ///
    /// # Errors
    /// Vulkan failed, or `memory` belongs to another [`Rdp`].
    pub fn finish(&mut self, memory: &mut Rdram) -> Result<(), Error> {
        self.missing(memory)
    }

    /// Whole pages of RDRAM that commands since the last [`Rdp::finish`] could read or write. It may be too much, and never too little.
    /// The console calls `finish` before it writes there, the ninth bits of these bytes too.
    #[must_use]
    pub fn pending(&self) -> &[Range<u32>] {
        &self.pending
    }

    /// The part of [`Rdp::pending`] that they could write. The console calls `finish` before it reads there.
    #[must_use]
    pub fn pending_writes(&self) -> &[Range<u32>] {
        &self.pending_writes
    }

    /// Makes the VI's picture in `rgba`, with its filters: 4 bytes for each pixel, after a [`Rdp::finish`] of its own. `field` counts the fields since power-on.
    ///
    /// **It depends only on its inputs, RDRAM with its ninth bits, and this RDP's saved state,** and not on what was in `rgba` or on
    /// earlier calls. Leaving out calls changes nothing later.
    ///
    /// # Errors
    /// Vulkan failed, or `memory` belongs to another [`Rdp`]. Then `rgba` has no picture.
    pub fn picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, Error> {
        let _ = (registers, field);
        rgba.clear();
        self.missing(memory)
    }

    /// Saves or loads every register that commands set, TMEM and the ninth bits, after a [`Rdp::finish`] of its own. **RDRAM's bytes
    /// are the console's to save.** A state that was saved with one GPU works on another. See [`StateIo::failed`] for a bad one.
    ///
    /// # Errors
    /// Vulkan failed, or `memory` belongs to another [`Rdp`].
    pub fn state(&mut self, memory: &mut Rdram, io: &mut StateIo) -> Result<(), Error> {
        let _ = io;
        self.missing(memory)
    }

    /// The RDP as it is at power-on. RDRAM and its ninth bits stay as they are.
    ///
    /// # Errors
    /// Vulkan failed, or `memory` belongs to another [`Rdp`].
    pub fn reset(&mut self, memory: &mut Rdram) -> Result<(), Error> {
        self.missing(memory)
    }
}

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
//!
//! # What a GPU needs
//! Vulkan 1.1 with `VK_EXT_descriptor_indexing` (and of it `runtimeDescriptorArray`, `shaderSampledImageArrayNonUniformIndexing`,
//! `descriptorBindingPartiallyBound`, `descriptorBindingSampledImageUpdateAfterBind`, `descriptorBindingUpdateUnusedWhilePending` and at least
//! 256 sampled images), 5 storage buffers for a shader, `dualSrcBlend`, `depthClamp`, `robustBufferAccess`, and `D32_SFLOAT` images that can be sampled. [`Raster::new`]
//! says what is missing.
//!
//! # Shaders
//! `shaders/` has their sources and the SPIR-V that is built into the crate. `shaders/build.sh` makes it, with `glslc` and `spirv-val`.
#![deny(unsafe_code)]

mod framebuffers;
mod gpu;
mod memory;
mod modes;
mod rdp;
mod rect;
#[cfg(test)]
mod tests;
mod tmem;
mod triangle;
mod vi;
mod workload;

use std::ops::Range;

use crate::gpu::Renderer;
use crate::memory::{Drawn, Memory};
use crate::rdp::Rdp;
use crate::rect::Ranges;
use crate::vi::View;

#[cfg(any(target_os = "android", target_os = "macos"))]
pub use n64_rdp::Shown;
#[cfg(unix)]
pub use n64_rdp::{DmabufEvent, Shared};
pub use n64_rdp::{Error, Picture, ViRegisters};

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
pub struct Raster {
    rdp: Rdp,
    renderer: Renderer,
    drawn: Drawn,
    /// What something other than commands wrote since the last call.
    written: Ranges,
    rdram_size: u32,
}

impl Raster {
    /// A renderer on the device with this UUID ([`n64_rdp::Gpu::uuids`]), for a console with `rdram_size` bytes of RDRAM.
    ///
    /// # Errors
    /// The device is not there, or it lacks something that the renderer needs.
    pub fn new(device: [u8; 16], rdram_size: u32) -> Result<Self, Error> {
        Ok(Raster {
            rdp: Rdp::new(),
            renderer: Renderer::new(device, true)?,
            drawn: Drawn::default(),
            written: Ranges::default(),
            rdram_size,
        })
    }

    /// 1, 2 or 4 times the size, from the next command on.
    ///
    /// # Errors
    /// Another scale, or the GPU has no memory for it.
    pub fn set_scale(&mut self, scale: u32) -> Result<(), Error> {
        if !matches!(scale, 1 | 2 | 4) {
            return Err(Error {
                device_lost: false,
                message: format!("the raster renderer: a scale of {scale}, and not 1, 2 or 4"),
            });
        }
        self.renderer.set_scale(scale);
        Ok(())
    }

    /// Whole commands, in order, before the exact RDP gets the same ones.
    ///
    /// # Errors
    /// The GPU failed.
    pub fn commands(&mut self, words: &[u64], memory: &mut dyn Source) -> Result<(), Error> {
        self.drawn.next_call();
        self.take_written(memory, true)?;
        let mut memory = Memory { source: memory, drawn: &mut self.drawn, size: self.rdram_size };
        let mut rest = words;
        while let Some(&first) = rest.first() {
            let Some((command, after)) = rest.split_at_checked(n64_rdp::length(first)) else {
                break;
            };
            rest = after;
            if self.rdp.command(command, &mut memory) {
                draw(&mut self.rdp, &mut self.renderer, &mut memory)?;
                self.rdp.framebuffers.end_frame();
                self.renderer.submit()?;
            }
        }
        draw(&mut self.rdp, &mut self.renderer, &mut memory)
    }

    /// Something other than the RDP wrote here: the processor, or a DMA. **It is called for each write,** some as small as 8 bytes, so it
    /// only notes the range. The bytes are there by the next commands or picture.
    pub fn written(&mut self, range: Range<u32>) {
        self.written.add(range.start, range.end);
    }

    /// A state was loaded or the console was reset: all framebuffers are forgotten, and TMEM is this. What commands set is unknown until
    /// the game sets it again, which it does for each frame.
    pub fn restart(&mut self, tmem: &[u8]) {
        self.rdp.restart(tmem);
        self.renderer.restart();
        self.drawn.clear();
        self.written.clear();
    }

    /// Starts the picture that the VI shows with these registers, and does not wait for it. A framebuffer that no command drew is taken
    /// from `memory`. The dots are placed as [`n64_rdp::Rdp::picture_scaled`] has them. `field` counts fields, and the VI's noise is
    /// another one in each.
    ///
    /// # Errors
    /// The GPU failed.
    pub fn start_picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut dyn Source,
    ) -> Result<(), Error> {
        let (view, address) = self.view(registers, field, memory)?;
        let mut memory = Memory { source: memory, drawn: &mut self.drawn, size: self.rdram_size };
        self.renderer.start_picture(view.as_ref(), address, &mut memory)
    }

    /// The picture that was started last, when the GPU is done with it, or nothing.
    ///
    /// # Errors
    /// The GPU failed.
    pub fn take_picture(&mut self, rgba: &mut Vec<u8>) -> Result<Option<Picture>, Error> {
        self.renderer.take_picture(rgba)
    }

    /// Turns shared pictures on or off, with the rules of [`n64_rdp::Rdp::share`].
    ///
    /// # Errors
    /// The device cannot export its memory. The renderer goes on, and gives pixels.
    #[cfg(unix)]
    pub fn share(&mut self, on: bool) -> Result<(), Error> {
        self.renderer.share(on)
    }

    /// As [`n64_rdp::Rdp::shared_picture`], with this renderer's picture.
    ///
    /// # Errors
    /// The GPU failed, or sharing is off.
    #[cfg(unix)]
    pub fn shared_picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut dyn Source,
        follows: bool,
    ) -> Result<Shared, Error> {
        let (view, address) = self.view(registers, field, memory)?;
        let mut memory = Memory { source: memory, drawn: &mut self.drawn, size: self.rdram_size };
        self.renderer.shared_picture(view.as_ref(), address, &mut memory, follows)
    }

    /// As [`n64_rdp::Rdp::dmabuf_picture`], with this renderer's picture. Its slot ids start above `1 << 32`, so that a host that saw the
    /// exact RDP's slots never takes one for the other.
    ///
    /// # Errors
    /// The GPU failed, or it cannot export its pictures.
    #[cfg(unix)]
    pub fn dmabuf_picture<E>(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut dyn Source,
        follows: bool,
        f: impl FnMut(DmabufEvent) -> Result<(), E>,
    ) -> Result<Result<(), E>, Error> {
        let (view, address) = self.view(registers, field, memory)?;
        let mut memory = Memory { source: memory, drawn: &mut self.drawn, size: self.rdram_size };
        self.renderer.dmabuf_picture(view.as_ref(), address, &mut memory, follows, f)
    }

    /// As [`n64_rdp::Rdp::shows_pictures`].
    #[cfg(any(target_os = "android", target_os = "macos"))]
    #[must_use]
    pub fn shows_pictures(&self) -> bool {
        self.renderer.shows_pictures()
    }

    /// As [`n64_rdp::Rdp::show_picture`], with this renderer's picture.
    ///
    /// # Errors
    /// The GPU failed.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub fn show_picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut dyn Source,
        follows: bool,
    ) -> Result<Shown, Error> {
        let (view, address) = self.view(registers, field, memory)?;
        let mut memory = Memory { source: memory, drawn: &mut self.drawn, size: self.rdram_size };
        self.renderer.show_picture(view.as_ref(), address, &mut memory, follows)
    }

    /// Brings framebuffers up to date with what something else wrote. With `discard`, one that was mostly written over is forgotten.
    fn take_written(&mut self, source: &mut dyn Source, discard: bool) -> Result<(), Error> {
        if self.written.is_empty() {
            return Ok(());
        }
        let written = std::mem::take(&mut self.written);
        for (start, end) in written.iter() {
            self.drawn.written(start, end);
        }
        let mut gone = Vec::new();
        let mut memory = Memory { source, drawn: &mut self.drawn, size: self.rdram_size };
        for fb in self.rdp.framebuffers.iter_mut() {
            let mut inside = Ranges::default();
            let mut bytes = 0;
            for (start, end) in written.iter() {
                let start = start.max(fb.start);
                let end = end.min(fb.start + fb.ram_bytes);
                if start < end {
                    inside.add(start - fb.start, end - fb.start);
                    bytes += end - start;
                }
            }
            if bytes == 0 {
                continue;
            }
            fb.modified = fb.modified.saturating_add(bytes);
            if discard && fb.modified >= fb.ram_bytes / 4 {
                gone.push(fb.start);
            } else {
                self.renderer.write_changes(fb, &inside, &mut memory)?;
            }
        }
        for address in gone {
            self.rdp.framebuffers.remove(address);
            self.renderer.forget(address);
        }
        Ok(())
    }

    /// What the registers show, and the framebuffer that has it. All framebuffers are up to date after it.
    fn view(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut dyn Source,
    ) -> Result<(Option<View>, Option<u32>), Error> {
        self.drawn.next_call();
        self.take_written(memory, false)?;
        let view = View::new(registers, field);
        let address = view.as_ref().and_then(|v| self.shown(v));
        Ok((view, address))
    }

    /// The framebuffer that a view shows, if commands drew it.
    fn shown(&mut self, view: &View) -> Option<u32> {
        let (address, y) = {
            let fb = self.rdp.framebuffers.shown(view.origin, |fb| {
                let lines = if view.serrate { 2 } else { 1 };
                fb.siz == view.siz && (fb.width == view.width || fb.width * lines == view.width)
            })?;
            (fb.start, (view.origin - fb.start) / fb.row_bytes(fb.width).max(1))
        };
        if let Some(fb) = self.rdp.framebuffers.find_mut(address) {
            // What the view needs below what was drawn is taken from RDRAM, and followed from now on.
            let rows = y + view.rows() * (view.width / fb.width).max(1);
            fb.ram_bytes = fb.ram_bytes.max(fb.row_bytes(fb.width) * rows.min(1024));
        }
        Some(address)
    }
}

/// Draws what the commands so far came to.
fn draw(rdp: &mut Rdp, renderer: &mut Renderer, memory: &mut Memory) -> Result<(), Error> {
    rdp.finish(memory)?;
    renderer.run(&rdp.workload, memory)?;
    rdp.next_workload();
    Ok(())
}

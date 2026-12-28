//! The RDP as the console uses it.

use std::ops::Range;
use std::sync::Arc;

use forge_state::{StateIo, Stateful};

use crate::batch::{Batch, Overlaps, Registers, STATIC_STATES, Taken, Target, take};
use crate::memory::{PageSet, Rdram};
use crate::renderer::{RasterizerMode, Renderer, TMEM, Work};
use crate::vi::{Out, Slot, Vi};
use crate::{Error, Gpu, Memory, Picture, ViRegisters, length};

/// The two sizes of RDRAM that a console can have.
const SIZES: [u32; 2] = [0x40_0000, 0x80_0000];

/// Everything that the RDP keeps, as plain data: the ninth bits of RDRAM, TMEM and what commands set. **RDRAM's bytes are not in it:** they are
/// the console's. It does not depend on the GPU. The default one is for no size of RDRAM, and cannot be loaded into an [`Rdp`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RdpState {
    ninth: Vec<u8>,
    tmem: Vec<u8>,
    registers: Registers,
}

impl RdpState {
    /// TMEM's bytes, in the N64's order.
    #[must_use]
    pub fn tmem(&self) -> &[u8] {
        &self.tmem
    }

    fn fits(&self, size: u32) -> bool {
        self.ninth.len() == size as usize / 8 && self.tmem.len() == TMEM
    }
}

impl Stateful for RdpState {
    /// A section "RDP " of version 1. If a size is wrong when it is loaded, the stream fails and this state stays as it was.
    fn state(&mut self, io: &mut StateIo) {
        let mut read = if io.loading() { RdpState::default() } else { self.clone() };
        io.section(*b"RDP ", 1, |io, _| {
            io.blob(&mut read.ninth);
            io.blob(&mut read.tmem);
            read.registers.state(io);
        });
        if io.loading() && io.failed().is_none() {
            if SIZES.iter().any(|size| read.fits(*size)) {
                *self = read;
            } else {
                io.fail("the RDP's state has a wrong size");
            }
        }
    }
}

/// The RDP and the VI's filters, with their state.
pub struct Rdp {
    size: u32,
    owner: Arc<()>,
    registers: Registers,
    /// What commands asked for, and the GPU was not given yet.
    batch: Batch,
    renderer: Renderer,
    vi: Vi,
    /// Pages that batches since the last `finish` could use, and those that they could write. The batch above is not in them.
    used: PageSet,
    written: PageSet,
    /// The same for the batch above, and what they were worked out from. They change only when that does.
    batch_used: PageSet,
    batch_written: PageSet,
    /// **The bytes that batches since the last `finish` could write,** whole 8 at a time, in order and apart, and those of the batch above.
    /// Only these come back from the GPU, and [`Rdp::pending_writes`] is made of them. A page has 1,024 bytes, and a game keeps its own
    /// data next to an image on the same page.
    written_bytes: Vec<Range<u32>>,
    batch_written_bytes: Vec<Range<u32>>,
    batch_key: Option<BatchKey>,
    /// Counts batches that were given to the renderer or dropped, so that a new batch is never taken for the last one.
    generation: u64,
    pending: Vec<Range<u32>>,
    pending_writes: Vec<Range<u32>>,
    /// The pages of the batch above, which the GPU was not given yet.
    unsent: Vec<Range<u32>>,
    /// The pages of `written`, as numbers, for the renderer. It keeps its room.
    written_pages: Vec<usize>,
    /// No part of the state.
    overlaps: Overlaps,
    /// Pictures that a front end reads from the GPU's memory, while that is on. No part of the state.
    #[cfg(unix)]
    sharing: Option<crate::share::Sharing>,
    /// Linear DMA-BUF export buffer for zero-copy streaming hosts. No part of the state.
    #[cfg(unix)]
    dmabuf: Option<crate::share::DmabufState>,
    /// Pictures that the system shows from where they are. No part of the state.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pictures: Option<crate::pictures::Pictures>,
    /// The number of the next shared buffer, so that none is used twice.
    #[cfg(unix)]
    next_shared: u32,
    /// The first error. Nothing is done after it.
    failed: Option<Error>,
}

impl std::fmt::Debug for Rdp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rdp")
            .field("size", &self.size)
            .field("registers", &self.registers)
            .field("pending", &self.pending)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

/// What the pages of a batch depend on. Within one batch, its target stays, its height and loads only grow, and depth once written stays so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BatchKey {
    generation: u64,
    draws: bool,
    target: Target,
    height: u32,
    top: Option<u32>,
    writes_depth: bool,
    loads: usize,
}

/// Adds the bytes of `range`, which can go past the end of RDRAM (`size`), to `list` (in order and apart), whole 8 bytes at a time.
fn add_bytes(list: &mut Vec<Range<u32>>, range: &Range<u32>, size: u32) {
    for part in crate::batch::wrapped(range, size) {
        let part = part.start & !7..part.end.next_multiple_of(8).min(size);
        let at = list.partition_point(|r| r.end < part.start);
        let mut merged = part;
        while let Some(next) = list.get(at)
            && next.start <= merged.end
        {
            merged = merged.start.min(next.start)..merged.end.max(next.end);
            list.remove(at);
        }
        list.insert(at, merged);
    }
}

impl Rdp {
    /// An RDP as it is at power-on, and the memory that goes with it. `rdram_size` is 4 or 8 MiB.
    ///
    /// # Errors
    /// The size is another one, or Vulkan failed.
    pub fn new(gpu: &Gpu, rdram_size: u32) -> Result<(Rdp, Rdram), Error> {
        if !SIZES.contains(&rdram_size) {
            return Err(Error {
                device_lost: false,
                message: format!("RDRAM has 4 or 8 MiB, and not {rdram_size} bytes"),
            });
        }
        let owner = Arc::new(());
        let rdp = Rdp {
            size: rdram_size,
            owner: owner.clone(),
            registers: Registers::default(),
            batch: Batch::default(),
            renderer: Renderer::new(gpu, rdram_size)?,
            vi: Vi::default(),
            used: PageSet::new(rdram_size),
            written: PageSet::new(rdram_size),
            batch_used: PageSet::new(rdram_size),
            batch_written: PageSet::new(rdram_size),
            written_bytes: Vec::new(),
            batch_written_bytes: Vec::new(),
            batch_key: None,
            generation: 0,
            pending: Vec::new(),
            pending_writes: Vec::new(),
            unsent: Vec::new(),
            written_pages: Vec::new(),
            overlaps: Overlaps::default(),
            #[cfg(unix)]
            sharing: None,
            #[cfg(unix)]
            dmabuf: None,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures: None,
            #[cfg(unix)]
            next_shared: 0,
            failed: None,
        };
        Ok((rdp, Rdram::new(rdram_size, owner)))
    }

    fn check(&self, memory: &Rdram) -> Result<(), Error> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        if !Arc::ptr_eq(&self.owner, &memory.owner) {
            return Err(Error {
                device_lost: false,
                message: "this RDRAM belongs to another Rdp".into(),
            });
        }
        Ok(())
    }

    /// Keeps the first error, as nothing can go on after it.
    fn keep<T>(&mut self, result: Result<T, Error>) -> Result<T, Error> {
        if let Err(error) = &result {
            self.failed.get_or_insert_with(|| error.clone());
        }
        result
    }

    /// Works out the pages that the batch could use, and those that it could write, if what they depend on changed. Gives whether it did.
    fn batch_pages(&mut self) -> bool {
        let batch = &self.batch;
        let key = BatchKey {
            generation: self.generation,
            draws: batch.draws(),
            target: batch.target,
            height: batch.height,
            top: batch.top,
            writes_depth: batch.writes_depth(),
            loads: batch.loads.len(),
        };
        let Some(old) = self.batch_key.replace(key) else {
            return self.mark_batch();
        };
        if old == key {
            return false;
        }
        // Only loads were added: their pages are added.
        if (BatchKey { loads: old.loads, ..key }) == old && old.loads < key.loads {
            for load in &batch.loads[old.loads..] {
                self.batch_used.add(load, self.size);
            }
            return true;
        }
        self.mark_batch()
    }

    /// Marks all pages of the batch, again.
    fn mark_batch(&mut self) -> bool {
        let (batch, size) = (&self.batch, self.size);
        self.batch_used.clear();
        self.batch_written.clear();
        self.batch_written_bytes.clear();
        if batch.draws() {
            let (target, height) = (batch.target, batch.height);
            let [color, depth] = target.rows(batch.top.unwrap_or(0), height);
            self.batch_written.add(&target.color_bytes(height), size);
            add_bytes(&mut self.batch_written_bytes, &color, size);
            if batch.writes_depth() {
                self.batch_written.add(&target.depth_bytes(height), size);
                add_bytes(&mut self.batch_written_bytes, &depth, size);
            }
            // Depth is always read.
            self.batch_used.add(&target.depth_bytes(height), size);
            self.batch_used.add_all(&self.batch_written);
        }
        for load in &batch.loads {
            self.batch_used.add(load, size);
        }
        true
    }

    /// Gives the batch to the renderer, and begins a new one.
    fn run_batch(&mut self, memory: &mut Rdram) -> Result<(), Error> {
        self.batch_pages();
        self.used.add_all(&self.batch_used);
        self.written.add_all(&self.batch_written);
        let batch = std::mem::take(&mut self.batch);
        self.generation += 1;
        let first = self.registers.primitives.wrapping_sub(batch.primitives() as u32);
        let result =
            self.renderer.run(&batch, first, memory, &self.batch_used, &self.written_bytes);
        self.batch = batch.emptied();
        self.batch.reserved_states = STATIC_STATES - self.renderer.most_states();
        for range in self.batch_written_bytes.drain(..) {
            add_bytes(&mut self.written_bytes, &range, self.size);
        }
        result
    }

    fn list_pending(&mut self) {
        // The pages of a batch that was run are in `used` and `written` now, so the lists change only with the batch.
        if self.batch_pages() {
            self.used.ranges(&self.batch_used, &mut self.pending);
            self.pending_writes.clone_from(&self.written_bytes);
            for range in &self.batch_written_bytes {
                add_bytes(&mut self.pending_writes, range, self.size);
            }
            self.batch_used.ranges(&self.batch_used, &mut self.unsent);
        }
    }

    /// Takes whole commands, in order. The console cuts them with [`length`]. What is left at the end, if it is no whole command, is ignored.
    ///
    /// # Errors
    /// Vulkan failed, now or before, or `memory` belongs to another [`Rdp`].
    pub fn commands(&mut self, words: &[u64], memory: &mut Rdram) -> Result<(), Error> {
        self.check(memory)?;
        self.renderer.profile.enter();
        let result = self.take_all(words, memory);
        self.list_pending();
        self.renderer.profile.exit(Work::Commands);
        self.keep(result)
    }

    fn take_all(&mut self, mut words: &[u64], memory: &mut Rdram) -> Result<(), Error> {
        while let Some(first) = words.first() {
            let Some((command, rest)) = words.split_at_checked(length(*first)) else { break };
            words = rest;
            let mut taken =
                take(command, &mut self.registers, &mut self.batch, &mut self.overlaps, self.size);
            if taken == Taken::RunFirst {
                // An empty batch takes every command.
                self.run_batch(memory)?;
                taken = take(
                    command,
                    &mut self.registers,
                    &mut self.batch,
                    &mut self.overlaps,
                    self.size,
                );
                debug_assert_ne!(taken, Taken::RunFirst);
            }
            if taken == Taken::SyncFull {
                self.run_batch(memory)?;
                self.renderer.full_sync()?;
            }
        }
        Ok(())
    }

    /// Waits for all commands. Then `memory` is as the RDP left it, and nothing is pending. If it fails, `memory` is as it was.
    ///
    /// # Errors
    /// Vulkan failed, now or before, or `memory` belongs to another [`Rdp`].
    pub fn finish(&mut self, memory: &mut Rdram) -> Result<(), Error> {
        self.check(memory)?;
        if self.pending.is_empty() {
            return Ok(());
        }
        let result = self.run_batch(memory).and_then(|()| {
            self.written.pages(&mut self.written_pages);
            self.renderer.finish(&self.written_pages, &self.written_bytes, memory)
        });
        if result.is_ok() {
            self.forget();
        }
        self.keep(result)
    }

    fn forget(&mut self) {
        self.used.clear();
        self.written.clear();
        self.written_bytes.clear();
        self.batch_written_bytes.clear();
        self.pending.clear();
        self.pending_writes.clear();
        self.unsent.clear();
        // The batch is empty now, and its pages are worked out again.
        self.generation += 1;
        self.batch_key = None;
    }

    /// Whole pages of RDRAM that commands since the last [`Rdp::finish`] could read or write. It may be too much, and never too little.
    /// The console calls `finish` before it writes there, the ninth bits of these bytes too. **Where they are not in [`Rdp::pending_writes`],
    /// [`Rdp::send`] is enough** when the write touches [`Rdp::unsent`], and nothing is needed when it does not.
    #[must_use]
    pub fn pending(&self) -> &[Range<u32>] {
        &self.pending
    }

    /// The pages that the commands which the GPU was not given yet could read or write: a part of [`Rdp::pending`]. Before the console
    /// writes where they are, and not where [`Rdp::pending_writes`] is, it calls [`Rdp::send`], which does not wait for the GPU.
    #[must_use]
    pub fn unsent(&self) -> &[Range<u32>] {
        &self.unsent
    }

    /// Gives the GPU the commands that it does not have yet, with the bytes that they read **as they are now**, and does not wait.
    /// After that, the console can write where only commands read, and [`Rdp::finish`] gives the same bytes as if it had been called
    /// before that write: commands that were given to the GPU read a copy that was made here.
    ///
    /// # Errors
    /// Vulkan failed, now or before, or `memory` belongs to another [`Rdp`].
    pub fn send(&mut self, memory: &mut Rdram) -> Result<(), Error> {
        self.check(memory)?;
        if self.unsent.is_empty() {
            return Ok(());
        }
        let result = self.run_batch(memory);
        self.list_pending();
        self.keep(result)
    }

    /// The part of [`Rdp::pending`] that they could write. The console calls `finish` before it reads there.
    #[must_use]
    pub fn pending_writes(&self) -> &[Range<u32>] {
        &self.pending_writes
    }

    /// Makes the VI's picture in `rgba`, with its filters: 4 bytes for each pixel. `field` counts the fields since power-on. It is
    /// [`Rdp::start_picture`] and then [`Rdp::take_picture`], so it waits for the GPU, and a picture that was started before is gone.
    ///
    /// **It depends only on its inputs, RDRAM with its ninth bits, and this RDP's saved state,** and not on what was in `rgba` or on
    /// earlier calls. Leaving out calls changes nothing later. When the VI shows nothing, the picture has no pixels and no field.
    /// **It does not finish:** the GPU makes it from its own copy of RDRAM, which has all commands and all that the console wrote, so
    /// nothing is copied back, and [`Rdp::pending`] stays.
    ///
    /// # Errors
    /// Vulkan failed, now or before, or `memory` belongs to another [`Rdp`]. Then `rgba` is empty.
    pub fn picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, Error> {
        rgba.clear();
        self.start(registers, field, memory, false, Slot::Now)?;
        self.take(rgba, Slot::Now).map(Option::unwrap_or_default)
    }

    /// Starts the VI's picture as [`Rdp::picture`] makes it, from RDRAM as it is now, and **does not wait for the GPU.**
    /// [`Rdp::take_picture`] gives it later, with the same pixels as `picture` now, whatever the console and the commands do in
    /// between: the GPU does all work in order. A picture that was started before and not taken is gone. [`Rdp::picture`] and
    /// [`Rdp::picture_scaled`] in between change nothing here.
    ///
    /// # Errors
    /// As [`Rdp::picture`].
    pub fn start_picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
    ) -> Result<(), Error> {
        self.start(registers, field, memory, false, Slot::Later)
    }

    /// Starts the VI's picture as [`Rdp::picture_scaled`] makes it, from RDRAM as it is now, and **does not wait for the GPU:** as
    /// [`Rdp::start_picture`], at the scale of [`Rdp::set_render_scale`]. The two share one picture: what either of them started last is
    /// the one that [`Rdp::take_picture`] gives.
    ///
    /// # Errors
    /// As [`Rdp::picture`].
    pub fn start_picture_scaled(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
    ) -> Result<(), Error> {
        self.start(registers, field, memory, true, Slot::Later)
    }

    /// The picture that [`Rdp::start_picture`] or [`Rdp::start_picture_scaled`] started last, in `rgba`, or nothing when none was started since the last one was taken.
    /// It waits for the GPU only while that picture is not done yet.
    ///
    /// # Errors
    /// Vulkan failed, now or before. Then `rgba` is empty.
    pub fn take_picture(&mut self, rgba: &mut Vec<u8>) -> Result<Option<Picture>, Error> {
        self.take(rgba, Slot::Later)
    }

    fn take(&mut self, rgba: &mut Vec<u8>, slot: Slot) -> Result<Option<Picture>, Error> {
        rgba.clear();
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        self.renderer.profile.enter();
        let result = self.vi.take(&mut self.renderer, rgba, slot);
        self.renderer.profile.exit(Work::Take);
        if result.is_err() {
            rgba.clear();
        }
        self.keep(result)
    }

    /// Gives the GPU all commands, so that its copy of RDRAM is what the console would see after a [`Rdp::finish`], and starts a picture
    /// from it. With [`Rdp::copy_all`], which copies all pages up from `memory`, it finishes instead.
    fn start(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        scaled: bool,
        slot: Slot,
    ) -> Result<(), Error> {
        self.check(memory)?;
        if self.renderer.copy_all {
            self.finish(memory)?;
        } else {
            self.send(memory)?;
        }
        let written = &self.written_bytes;
        self.renderer.profile.enter();
        let result = self.vi.start(
            &mut self.renderer,
            (registers, field),
            memory,
            scaled,
            Out::Host(slot),
            written,
        );
        self.renderer.profile.exit(Work::Picture);
        self.keep(result)
    }

    /// Turns sharing on or off. While it is on, a front end takes pictures with [`Rdp::shared_picture`], straight from the GPU's memory.
    /// Turning it on when it is on changes nothing. Turned off, the buffers are let go of when the GPU is done with them.
    ///
    /// # Errors
    /// The device lacks `VK_KHR_external_memory_fd` or `VK_KHR_external_semaphore_fd`, or a buffer or a semaphore of that kind (also when a
    /// front end gave its device without them), or Vulkan failed, now or before.
    #[cfg(unix)]
    pub fn share(&mut self, on: bool) -> Result<(), Error> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        if !on {
            if let Some(sharing) = self.sharing.take() {
                self.next_shared = sharing.next_id();
            }
        } else if self.sharing.is_none() {
            self.sharing = Some(crate::share::Sharing::new(self.renderer.gpu(), self.next_shared)?);
        }
        Ok(())
    }

    /// Starts this frame's picture as [`Rdp::start_picture`] does (as [`Rdp::picture_scaled`] when `scaled`), into a shared buffer that the
    /// front end does not use, without waiting for the GPU, and gives the one that the call before started. `follows`: this call is for the
    /// frame right after the last call's, so an interlaced field is woven with the last one, as n64emu's `Weaver` does it.
    ///
    /// # Errors
    /// Sharing is off, or as [`Rdp::picture`].
    #[cfg(unix)]
    pub fn shared_picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::Shared, Error> {
        self.check(memory)?;
        let Some(mut sharing) = self.sharing.take() else {
            return Err(Error { device_lost: false, message: "sharing is off".into() });
        };
        let result = self.share_one(&mut sharing, registers, field, memory, scaled, follows);
        self.sharing = Some(sharing);
        self.keep(result)
    }

    #[cfg(unix)]
    fn share_one(
        &mut self,
        sharing: &mut crate::share::Sharing,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::Shared, Error> {
        if self.renderer.copy_all {
            self.finish(memory)?;
        } else {
            self.send(memory)?;
        }
        let Some(picture) = Vi::shape(&self.renderer, registers, scaled) else {
            return Ok(sharing.hand_out(None));
        };
        let log2 = if scaled { self.renderer.upscaled.as_ref().map_or(0, |up| up.log2) } else { 0 };
        let (plan, buffers) = sharing.plan(picture, log2, follows)?;
        let written = &self.written_bytes;
        self.renderer.profile.enter();
        let target = Out::Shared(sharing.target(&plan));
        let result =
            self.vi.start(&mut self.renderer, (registers, field), memory, scaled, target, written);
        self.renderer.profile.exit(Work::Picture);
        result?;
        Ok(sharing.hand_out(Some((plan, buffers, picture))))
    }

    /// Starts this frame's picture into the next slot of a 3-slot linear DMA-BUF ring without
    /// waiting for the GPU, then waits on and hands out the previously started frame (1 frame
    /// late, matching [`Rdp::shared_picture`]).
    ///
    /// Calls `f` with [`crate::DmabufEvent::Wait`] before overwriting or reallocating any slot
    /// and with [`crate::DmabufEvent::Present`] for the completed previous frame (or `None` during
    /// warmup / blank VI).
    ///
    /// # Errors
    /// The device cannot export DMA-BUFs, or Vulkan failed.
    #[cfg(unix)]
    pub fn dmabuf_picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        scaled: bool,
        follows: bool,
        mut f: impl FnMut(crate::DmabufEvent) -> Result<(), String>,
    ) -> Result<Result<(), String>, Error> {
        self.check(memory)?;
        let mut dmabuf = match self.dmabuf.take() {
            Some(state) => state,
            None => crate::share::DmabufState::new(self.renderer.gpu())?,
        };
        let rendered =
            self.dmabuf_one(&mut dmabuf, registers, field, memory, scaled, follows, &mut f);
        let res = match rendered {
            Ok(frame) => f(crate::DmabufEvent::Present(frame)),
            Err(err) => {
                self.dmabuf = Some(dmabuf);
                return self.keep(Err(err));
            }
        };
        self.dmabuf = Some(dmabuf);
        Ok(res)
    }

    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn dmabuf_one(
        &mut self,
        dmabuf: &mut crate::share::DmabufState,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        scaled: bool,
        follows: bool,
        host: &mut impl FnMut(crate::DmabufEvent) -> Result<(), String>,
    ) -> Result<Option<crate::DmabufFrame>, Error> {
        if self.renderer.copy_all {
            self.finish(memory)?;
        } else {
            self.send(memory)?;
        }
        let Some(picture) = Vi::shape(&self.renderer, registers, scaled) else {
            dmabuf.clear_last();
            if let Some((prev, prev_buf, prev_fd)) = dmabuf.take_started() {
                self.renderer.wait_for(&prev_buf, crate::Why::Picture)?;
                return Ok(Some(crate::DmabufFrame {
                    id: prev.id,
                    fd: prev_fd,
                    picture: prev.picture,
                    stride: prev.stride,
                    offset: 0,
                }));
            }
            return Ok(None);
        };
        let log2 = if scaled { self.renderer.upscaled.as_ref().map_or(0, |up| up.log2) } else { 0 };
        let (realloc, needed, row_pixels) = dmabuf.layout(picture, log2);
        if realloc {
            if let Some((_, prev_buf, _)) = dmabuf.take_started() {
                self.renderer.wait_for(&prev_buf, crate::Why::Picture)?;
            }
            let _ = host(crate::DmabufEvent::Wait(0));
            dmabuf.reallocate(needed, log2)?;
        }
        let prev = dmabuf.take_started();
        let write_id = dmabuf.next_slot_id();
        let _ = host(crate::DmabufEvent::Wait(write_id));
        let (
            slot_index,
            id,
            crate::share::Prepared { buffer: buf, last, weave, row_pixels, woven },
        ) = dmabuf.prepare_next(picture, row_pixels, follows)?;
        let written = &self.written_bytes;
        self.renderer.profile.enter();
        let target =
            Out::Dmabuf(crate::vi::DmabufOut { buffer: &buf, last: &last, weave, row_pixels });
        let result =
            self.vi.start(&mut self.renderer, (registers, field), memory, scaled, target, written);
        self.renderer.profile.exit(Work::Picture);
        result?;
        dmabuf.set_started(crate::share::StartedDmabuf {
            slot_index,
            id,
            picture: woven,
            stride: (row_pixels as u32) * 4,
        });
        let Some((prev, prev_buf, prev_fd)) = prev else {
            return Ok(None);
        };
        self.renderer.wait_for(&prev_buf, crate::Why::Picture)?;
        Ok(Some(crate::DmabufFrame {
            id: prev.id,
            fd: prev_fd,
            picture: prev.picture,
            stride: prev.stride,
            offset: 0,
        }))
    }

    /// Whether the system can show the GPU's pictures from where they are ([`Rdp::show_picture`]).
    #[cfg(any(target_os = "android", target_os = "macos"))]
    #[must_use]
    pub fn shows_pictures(&self) -> bool {
        self.renderer.gpu().shows_pictures()
    }

    /// Starts this frame's picture as [`Rdp::shared_picture`] does, in an image that Android or macOS shows from where it is, without waiting
    /// for the GPU. On Android it is given at once, with a fence that says when it is done. On macOS the one that the call before
    /// started is given.
    ///
    /// # Errors
    /// As [`Rdp::picture`]. What only stops such pictures is [`crate::Shown::Gone`].
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub fn show_picture(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::Shown, Error> {
        self.check(memory)?;
        let mut pictures = match self.pictures.take() {
            Some(pictures) => pictures,
            None => match crate::pictures::Pictures::new(self.renderer.gpu()) {
                Ok(pictures) => pictures,
                Err(why) => return Ok(crate::Shown::Gone(why)),
            },
        };
        let result = self.show_one(&mut pictures, registers, field, memory, scaled, follows);
        self.pictures = Some(pictures);
        self.keep(result)
    }

    /// Lets go of what [`Rdp::show_picture`] keeps. Pictures that are shown stay.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub fn stop_pictures(&mut self) {
        self.pictures = None;
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn show_one(
        &mut self,
        pictures: &mut crate::pictures::Pictures,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::Shown, Error> {
        use crate::Shown;
        if self.renderer.copy_all {
            self.finish(memory)?;
        } else {
            self.send(memory)?;
        }
        #[cfg(target_os = "macos")]
        let before = pictures.finish(&mut self.renderer)?;
        #[cfg(target_os = "android")]
        let before = Shown::Same;
        if matches!(before, Shown::Gone(_)) {
            return Ok(before);
        }
        let Some(picture) = Vi::shape(&self.renderer, registers, scaled) else {
            pictures.last_field = None;
            return Ok(if matches!(before, Shown::Same) { Shown::Blank } else { before });
        };
        let (weave, woven) = crate::share::weave(
            self.renderer.gpu(),
            &mut pictures.last,
            &mut pictures.last_field,
            picture,
            follows,
        )?;
        let target = match pictures.begin(woven) {
            Ok(Some(target)) => target,
            Ok(None) => {
                pictures.last_field = None;
                return Ok(before);
            }
            Err(why) => return Ok(Shown::Gone(why)),
        };
        let out = pictures.out(woven.width as usize * woven.height as usize * 4)?;
        let last = pictures.last.clone().unwrap_or_else(|| out.clone());
        let written = &self.written_bytes;
        self.renderer.profile.enter();
        let row_pixels = woven.width as i32;
        let to = Out::Dmabuf(crate::vi::DmabufOut { buffer: &out, last: &last, weave, row_pixels });
        let result =
            self.vi.start(&mut self.renderer, (registers, field), memory, scaled, to, written);
        self.renderer.profile.exit(Work::Picture);
        result?;
        let mut recorder = self.renderer.recorder()?;
        recorder.copy_to_picture(&out, &pictures.ring, &target)?;
        self.renderer.give_back(recorder);
        self.renderer.submit()?;
        #[cfg(target_os = "macos")]
        {
            pictures.started = Some((target, woven));
            Ok(before)
        }
        #[cfg(target_os = "android")]
        Ok(match pictures.ring.finish(target) {
            Ok(frame) => Shown::New(frame, woven),
            Err(why) => Shown::Gone(why),
        })
    }

    /// Sets the scale of the upscaled picture, an extra beside the exact one: 1 (none, at power-on), 2 or 4. **Nothing exact changes:** RDRAM,
    /// the ninth bits, states and [`Rdp::picture`] are the same at every scale. Each batch is drawn a second time into an upscaled copy of
    /// RDRAM on the GPU, which only [`Rdp::picture_scaled`] reads. It is no part of the state, and starts again from the exact RDRAM.
    ///
    /// # Errors
    /// Another scale, or Vulkan failed (also when there is not enough memory for it): then the RDP cannot go on.
    pub fn set_render_scale(&mut self, scale: u32) -> Result<(), Error> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        if ![1, 2, 4].contains(&scale) {
            return Err(Error {
                device_lost: false,
                message: format!("a scale of {scale} is not 1, 2 or 4"),
            });
        }
        let result = self.renderer.set_scale(scale);
        self.keep(result)
    }

    /// The scale of [`Rdp::picture_scaled`].
    #[must_use]
    pub fn render_scale(&self) -> u32 {
        self.renderer.upscaled.as_ref().map_or(1, |up| 1 << up.log2)
    }

    /// The VI's picture at the scale of [`Rdp::set_render_scale`], from the upscaled copy: as [`Rdp::picture`], with that many times as many
    /// columns and rows. **It is not exact:** what was drawn is drawn with more pixels, and textures, what the processor wrote and
    /// what was drawn where color and depth overlap are as large as before. At a scale of 1 it is [`Rdp::picture`].
    ///
    /// # Errors
    /// As [`Rdp::picture`].
    pub fn picture_scaled(
        &mut self,
        registers: &ViRegisters,
        field: u64,
        memory: &mut Rdram,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, Error> {
        rgba.clear();
        self.start(registers, field, memory, true, Slot::Now)?;
        self.take(rgba, Slot::Now).map(Option::unwrap_or_default)
    }

    /// Everything that the RDP keeps, after a [`Rdp::finish`] of its own.
    ///
    /// # Errors
    /// Vulkan failed, now or before, or `memory` belongs to another [`Rdp`].
    pub fn save(&mut self, memory: &mut Rdram) -> Result<RdpState, Error> {
        self.finish(memory)?;
        // Without anything pending there can still be loads that were not run.
        let tmem = self.run_batch(memory).and_then(|()| self.renderer.read_tmem());
        let tmem = self.keep(tmem)?;
        Ok(RdpState { ninth: memory.ninth().to_vec(), tmem, registers: self.registers.clone() })
    }

    /// Takes a state that [`Rdp::save`] made, with any GPU. What is still pending is dropped and can no longer reach `memory`. **RDRAM's
    /// bytes stay as they are:** the console writes its own with [`Memory::write`], before or after this, and before anything runs.
    ///
    /// # Errors
    /// The state is for another size of RDRAM, or `memory` belongs to another [`Rdp`]: then nothing changed. Or Vulkan failed, now or
    /// before: then the console cannot go on with this [`Rdp`].
    pub fn load(&mut self, state: &RdpState, memory: &mut Rdram) -> Result<(), Error> {
        self.check(memory)?;
        if !state.fits(self.size) {
            return Err(Error {
                device_lost: false,
                message: "this state is for another size of RDRAM".into(),
            });
        }
        self.batch = Batch::default();
        self.forget();
        self.registers = state.registers.clone();
        memory.ninth.copy_from_slice(&state.ninth);
        // The GPU's copy is cleared, so all of it is copied again when it is needed.
        memory.change_all();
        let result = self.renderer.restart(&state.tmem);
        self.keep(result)
    }

    /// The RDP as it is at power-on: no registers, and TMEM is zeros. It finishes first. RDRAM and its ninth bits stay as they are then.
    ///
    /// # Errors
    /// Vulkan failed, now or before, or `memory` belongs to another [`Rdp`].
    pub fn reset(&mut self, memory: &mut Rdram) -> Result<(), Error> {
        self.finish(memory)?;
        let state = RdpState {
            ninth: memory.ninth().to_vec(),
            tmem: vec![0; TMEM],
            registers: Registers::default(),
        };
        self.load(&state, memory)
    }

    /// How often color and depth were in the same memory since this [`Rdp`] was made. It is for development, and is no part of the state. It can
    /// count too many, and never too few.
    #[must_use]
    pub fn overlaps(&self) -> Overlaps {
        self.overlaps
    }

    /// The shaders that this RDP used for drawing and pictures, as bytes for a front end to keep, for example one list for each game.
    /// [`Rdp::compile_ahead`] takes them in the next run. They do not depend on the GPU, and say nothing of the state.
    #[must_use]
    pub fn shader_list(&self) -> Vec<u8> {
        crate::compile::list(&self.renderer.compiler.used())
    }

    /// Compiles the shaders of a list that [`Rdp::shader_list`] made, on threads of their own, so that the first use of each does not
    /// wait for it. **It changes no result,** only when the work is done: a shader that is not ready yet is waited for, as without a list.
    /// Bytes that are no such list, or entries of another version, are ignored.
    pub fn compile_ahead(&mut self, list: &[u8]) {
        self.renderer.compiler.preload(crate::compile::parse(list));
    }

    /// **For developers:** starts (and empties) or stops measuring the GPU's time in each pass, with timestamps. It changes no result. A device
    /// whose queue has no timestamps measures nothing.
    pub fn time_passes(&mut self, on: bool) {
        self.renderer.gpu().time_passes(on);
    }

    /// **For developers:** the GPU's time in each pass since [`Rdp::time_passes`]: its name, milliseconds and how often, or nothing.
    /// "between" is the time between batches in one submission, which is nearly none.
    #[must_use]
    pub fn pass_times(&self) -> Vec<(String, f64, u64)> {
        let Some(times) = self.renderer.gpu().pass_times() else { return Vec::new() };
        let mut out: Vec<(String, f64, u64)> = times
            .passes
            .into_iter()
            .map(|(name, (ns, count))| (name.to_string(), ns / 1e6, count))
            .collect();
        let timeline = match (times.first, times.last_end) {
            (Some(first), Some(end)) => {
                end.wrapping_sub(first) as f64 * self.renderer.gpu().timestamp_period() / 1e6
            }
            _ => 0.0,
        };
        out.extend([
            ("=submissions".to_string(), times.span / 1e6, times.submissions),
            ("=dispatches".to_string(), 0.0, times.dispatches),
            ("=copies".to_string(), 0.0, times.copies),
            ("=idle_between".to_string(), times.idle / 1e6, times.submissions.saturating_sub(1)),
            ("=timeline".to_string(), timeline, 1),
        ]);
        out
    }

    /// **For developers:** how often this process waited for the GPU since this [`Rdp`] was made, and why. It is in no state.
    #[must_use]
    pub fn waits(&self) -> crate::Waits {
        self.renderer.waits
    }

    /// **For developers:** measures the host's time in each wait of [`Rdp::waits`] and in each part of [`Rdp::host_times`] from now on, or
    /// stops. It changes no result.
    pub fn time_waits(&mut self, on: bool) {
        self.renderer.time_waits = on;
        self.renderer.profile.on = on;
    }

    /// **For developers:** the host's time in each part of the RDP's work on the caller's thread, each without the parts inside of it:
    /// its name, calls and nanoseconds, while [`Rdp::time_waits`] is on. Waits are the part "wait".
    #[must_use]
    pub fn host_times(&self) -> Vec<(&'static str, u64, u64)> {
        Work::ALL
            .iter()
            .map(|(part, name)| {
                let (calls, nanos) = self.renderer.profile.parts[*part as usize];
                (*name, calls, nanos)
            })
            .collect()
    }

    /// For tests: gives the binning shader room for fewer squares, so that a batch can have too many.
    ///
    /// # Errors
    /// Vulkan failed.
    #[doc(hidden)]
    pub fn limit_squares(&mut self, limit: u32) -> Result<(), Error> {
        self.renderer.limit_squares(limit)
    }

    /// For tests: copies all of RDRAM there and back, so that a page that [`Rdp::pending`] forgot is found.
    #[doc(hidden)]
    pub fn copy_all(&mut self, all: bool) {
        self.renderer.copy_all = all;
    }

    /// For tests: commands are put together for the GPU for as long as they can be, also right after a wait.
    #[doc(hidden)]
    pub fn never_hurry(&mut self) {
        self.renderer.never_hurry();
    }

    /// For tests: fills each buffer that holds only the work of one batch or one picture with `value` before it. A result that changes with it
    /// read something that the batch or the picture did not write.
    #[doc(hidden)]
    pub fn poison(&mut self, value: Option<u32>) {
        self.renderer.poison = value;
    }

    /// For tests: forces the rasterizer to always use the ubershader (`Some(true)`), always wait for
    /// specialized pipelines (`Some(false)`), or use the default hybrid fallback (`None`).
    #[doc(hidden)]
    pub fn force_ubershader(&mut self, force: Option<bool>) {
        self.renderer.rasterizer_mode = match force {
            None => RasterizerMode::Hybrid,
            Some(true) => RasterizerMode::AlwaysUber,
            Some(false) => RasterizerMode::AlwaysSpecialized,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(size: u32) -> RdpState {
        let mut state = RdpState {
            ninth: vec![0x5A; size as usize / 8],
            tmem: vec![7; TMEM],
            registers: Registers::default(),
        };
        state.registers.last[3] = 0x2D << 56 | 5;
        state.registers.tiles[2] = 9;
        state.registers.sizes[7] = 3;
        state.registers.primitives = u32::MAX;
        state
    }

    fn saved(state: &mut RdpState) -> Vec<u8> {
        let mut io = StateIo::save();
        state.state(&mut io);
        io.into_bytes()
    }

    #[test]
    fn a_state_that_is_saved_and_loaded_is_the_same() {
        for size in SIZES {
            let mut first = state(size);
            let mut second = RdpState::default();
            let mut io = StateIo::load(saved(&mut first));
            second.state(&mut io);
            assert_eq!(io.failed(), None);
            assert_eq!(first, second);
            assert_eq!(saved(&mut first), saved(&mut second));
        }
    }

    #[test]
    fn a_state_of_a_wrong_size_or_one_that_is_cut_off_fails_and_changes_nothing() {
        let mut wrong = [state(0x40_0000), state(0x40_0000), state(0x80_0000), RdpState::default()];
        wrong[0].ninth.pop();
        wrong[1].tmem.push(0);
        wrong[2].tmem.clear();
        let mut streams: Vec<Vec<u8>> = wrong.iter_mut().map(saved).collect();
        let whole = saved(&mut state(0x40_0000));
        streams.extend(
            [0, 3, 11, 12, 20, 1000, whole.len() - 1].map(|length| whole[..length].to_vec()),
        );
        for stream in streams {
            let mut kept = state(0x40_0000);
            let mut io = StateIo::load(stream);
            kept.state(&mut io);
            assert!(io.failed().is_some());
            assert_eq!(kept, state(0x40_0000));
        }
    }

    #[test]
    fn written_bytes_stay_in_order_apart_and_whole_8_bytes_and_have_every_byte_that_was_added() {
        let size = 0x1_0000u32;
        let mut seed = 7u64;
        let mut next = |below: u32| {
            seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
            (seed >> 33) as u32 % below
        };
        for _ in 0..300 {
            let (mut list, mut bytes) = (Vec::new(), vec![false; size as usize]);
            for _ in 0..next(12) {
                let start = next(size + 0x800);
                let range = start..start + next(0x3000);
                add_bytes(&mut list, &range, size);
                for byte in range {
                    bytes[(byte % size) as usize] = true;
                }
            }
            for pair in list.windows(2) {
                assert!(pair[0].end < pair[1].start, "{list:x?}");
            }
            for range in &list {
                assert!(
                    range.start % 8 == 0
                        && range.end % 8 == 0
                        && range.end <= size
                        && range.start < range.end
                );
            }
            for (byte, added) in bytes.iter().enumerate() {
                let listed = list.iter().any(|r| r.contains(&(byte as u32)));
                // Each listed byte is in an 8 that has an added byte.
                assert!(!added || listed, "{byte:#x} {list:x?}");
                let eight = byte & !7;
                assert!(
                    !listed || bytes[eight..eight + 8].iter().any(|b| *b),
                    "{byte:#x} {list:x?}"
                );
            }
        }
    }

    #[test]
    fn the_layout_of_the_state_is_the_one_that_was_recorded() {
        let mut io = StateIo::probe();
        state(0x40_0000).state(&mut io);
        // A change here needs a new version of the section, which still reads the old one.
        assert_eq!(io.shape_hash(), 15_752_027_171_357_319_008, "{}", io.shape());
    }
}

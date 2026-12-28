//! Pictures that a front end reads straight from the GPU's memory, without a copy through the host's. This is n64emu's own code, and is not ported.
//!
//! The RDP writes each picture into one of a few buffers whose memory it exports as file descriptors, and a front end imports them once (in
//! OpenGL with `GL_EXT_memory_object_fd`, or in another Vulkan device). Two semaphores of each buffer, exported the same way, say when a picture
//! in it is done and when the front end no longer reads it. **What the front end has to do is in [`Shared`].**

use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::Arc;

use crate::vulkan::{Buffer, Exported, Semaphore};
use crate::{Error, Gpu, Parity, Picture};

/// One buffer that the front end imports once: dedicated memory, exported as an opaque file descriptor (`VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT`,
/// `GL_HANDLE_TYPE_OPAQUE_FD_EXT`), and two binary semaphores, exported as opaque file descriptors too. Whoever imports a descriptor owns it then.
#[derive(Debug)]
pub struct SharedBuffer {
    /// Its number, which [`SharedPicture::id`] names. Numbers are not used twice by one [`crate::Rdp`].
    pub id: u32,
    /// The memory.
    pub memory: OwnedFd,
    /// The allocation's size in bytes, which `glImportMemoryFdEXT` is told.
    pub allocation: u64,
    /// The buffer's own size in bytes, from offset 0 of the memory (`glBufferStorageMemEXT`).
    pub size: u64,
    /// Whether it is a dedicated allocation (`GL_DEDICATED_MEMORY_OBJECT_EXT` before the import).
    pub dedicated: bool,
    /// Signaled by the RDP when a picture in it is done.
    pub ready: OwnedFd,
    /// Signaled by the front end when it no longer reads the buffer.
    pub released: OwnedFd,
}

/// A picture in a shared buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedPicture {
    /// The buffer's [`SharedBuffer::id`].
    pub id: u32,
    /// As [`crate::Rdp::picture`] gives it, but **woven**: interlaced, `height` has the rows of both fields, and `field` says which one is new.
    pub picture: Picture,
    /// Bytes from one row to the next, a multiple of 4. Each dot has 4 bytes, red first, and rows go from the top down.
    pub stride: u32,
    /// Where the first row starts, a multiple of 256.
    pub offset: u64,
}

/// A picture rendered directly into a linear DMA-BUF buffer for headless streaming encoders
/// (VA-API / NVENC). Valid until the host signals slot release via `DmabufEvent::Wait`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufFrame {
    /// Monotonic non-zero ring slot id (unique across reallocations).
    pub id: u64,
    /// Borrowed Linux DRM PRIME DMA-BUF file descriptor (`DRM_FORMAT_ABGR8888`, linear).
    pub fd: RawFd,
    /// Woven picture metadata (for interlaced frames, `height` has both fields' rows).
    pub picture: Picture,
    /// Bytes from one row to the next (aligned to 256 bytes for VA-API / NVENC).
    pub stride: u32,
    /// Byte offset of row 0 in the DMA-BUF.
    pub offset: u64,
}

/// Callback event delivered by [`crate::Rdp::dmabuf_picture`] to a streaming host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmabufEvent {
    /// Wait until the host's async encoder has finished reading slot `id` (`0` = all slots).
    Wait(u64),
    /// Present the completed previous frame's DMA-BUF, or `None` during warmup / blank VI.
    Present(Option<DmabufFrame>),
}

/// What [`DmabufState::prepare`] plans for a frame.
pub(crate) struct Prepared {
    /// The exported buffer the frame is drawn into.
    pub(crate) buffer: Arc<Buffer>,
    /// The field before this one, which an interlaced frame weaves with.
    pub(crate) last: Arc<Buffer>,
    /// 0 for a progressive frame, 1 to weave with the field before, 2 for a field with none.
    pub(crate) weave: u32,
    /// Pixels in a row of the exported buffer.
    pub(crate) row_pixels: i32,
    /// The picture as drawn, both fields high for an interlaced one.
    pub(crate) woven: Picture,
}

/// How the next picture is woven (as [`Prepared::weave`]), and its shape then. `last` gets room for this field's rows.
pub(crate) fn weave(
    gpu: &Gpu,
    last: &mut Option<Arc<Buffer>>,
    last_field: &mut Option<Picture>,
    picture: Picture,
    follows: bool,
) -> Result<(u32, Picture), Error> {
    let Some(field) = picture.field else {
        *last_field = None;
        return Ok((0, picture));
    };
    let other = match field {
        Parity::Even => Parity::Odd,
        Parity::Odd => Parity::Even,
    };
    let size = picture.width as usize * picture.height as usize * 4;
    let room = last.as_ref().is_some_and(|last| last.size() >= size);
    let fits = follows && room && *last_field == Some(Picture { field: Some(other), ..picture });
    if !room {
        *last = Some(gpu.buffer(size.next_power_of_two(), false)?);
    }
    *last_field = Some(picture);
    Ok((if fits { 1 } else { 2 }, Picture { height: picture.height * 2, ..picture }))
}

/// Number of linear DMA-BUF ring slots: GPU renders frame `N` into one slot while the host
/// encoder reads frame `N-1` from another, and the third stays ready for frame `N+1`.
const DMABUF_SLOTS: usize = 3;

struct DmabufSlot {
    id: u64,
    exported: Exported,
}

/// A frame whose VI pass was submitted into a ring slot and will be handed out on the next call.
pub(crate) struct StartedDmabuf {
    pub(crate) slot_index: usize,
    pub(crate) id: u64,
    pub(crate) picture: Picture,
    pub(crate) stride: u32,
}

/// Persistent 3-slot linear DMA-BUF ring for 1-frame-late zero-copy streaming hosts.
pub(crate) struct DmabufState {
    gpu: Gpu,
    slots: Vec<DmabufSlot>,
    cursor: usize,
    next_id: u64,
    started: Option<StartedDmabuf>,
    log2: Option<u32>,
    last_field: Option<Picture>,
    last: Option<Arc<Buffer>>,
}

impl DmabufState {
    pub(crate) fn new(gpu: &Gpu) -> Result<Self, Error> {
        gpu.can_export_dmabuf()?;
        Ok(Self {
            gpu: gpu.clone(),
            slots: Vec::new(),
            cursor: 0,
            next_id: 1,
            started: None,
            log2: None,
            last_field: None,
            last: None,
        })
    }

    fn largest(log2: u32) -> usize {
        let row_pixels = ((640usize << log2) + 63) & !63;
        row_pixels * (576usize << log2) * 4
    }

    /// Checks whether the ring needs (re)allocation for `picture` at `log2`, returning
    /// `(needs_realloc, needed_bytes, row_pixels)`.
    pub(crate) fn layout(&self, picture: Picture, log2: u32) -> (bool, usize, i32) {
        let row_pixels = (picture.width as usize).next_multiple_of(64);
        let woven_height =
            if picture.field.is_some() { picture.height * 2 } else { picture.height };
        let needed = (row_pixels * woven_height as usize * 4).max(Self::largest(log2));
        let realloc = self.slots.len() < DMABUF_SLOTS
            || self.log2 != Some(log2)
            || self.slots[0].exported.buffer.size() < needed;
        (realloc, needed, row_pixels as i32)
    }

    /// Takes the previously started frame together with its buffer and fd so the caller can wait
    /// for Vulkan completion and hand it to the host.
    pub(crate) fn take_started(&mut self) -> Option<(StartedDmabuf, Arc<Buffer>, RawFd)> {
        let started = self.started.take()?;
        let slot = &self.slots[started.slot_index];
        Some((started, slot.exported.buffer.clone(), slot.exported.memory.as_raw_fd()))
    }

    /// Reallocates all [`DMABUF_SLOTS`] exported buffers with fresh monotonic non-zero ids.
    /// Caller must drain in-flight GPU work and host encoder reads (`Wait(0)`) first.
    pub(crate) fn reallocate(&mut self, needed: usize, log2: u32) -> Result<(), Error> {
        self.slots.clear();
        self.slots.reserve(DMABUF_SLOTS);
        for _ in 0..DMABUF_SLOTS {
            let exported = self.gpu.exported_dmabuf_buffer(needed)?;
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            self.slots.push(DmabufSlot { id, exported });
        }
        self.cursor = 0;
        self.log2 = Some(log2);
        Ok(())
    }

    /// Returns the id of the next ring slot that [`Self::prepare_next`] will write into.
    pub(crate) fn next_slot_id(&self) -> u64 {
        self.slots[self.cursor].id
    }

    /// Claims the next ring slot and plans progressive or interlaced weaving into it.
    pub(crate) fn prepare_next(
        &mut self,
        picture: Picture,
        row_pixels: i32,
        follows: bool,
    ) -> Result<(usize, u64, Prepared), Error> {
        let idx = self.cursor;
        self.cursor = (self.cursor + 1) % self.slots.len();
        let slot = &self.slots[idx];
        let id = slot.id;
        let buf = slot.exported.buffer.clone();

        let (weave, woven) =
            weave(&self.gpu, &mut self.last, &mut self.last_field, picture, follows)?;
        let last = self.last.clone().unwrap_or_else(|| buf.clone());
        Ok((idx, id, Prepared { buffer: buf, last, weave, row_pixels, woven }))
    }

    pub(crate) fn set_started(&mut self, started: StartedDmabuf) {
        self.started = Some(started);
    }

    pub(crate) fn clear_last(&mut self) {
        self.last_field = None;
    }
}

/// What [`crate::Rdp::shared_picture`] gives.
///
/// **What the front end does,** exactly:
/// - When `buffers` is not empty: `glFinish`, delete its objects of the old buffers without signaling anything, and import these (a memory
///   object with `GL_DEDICATED_MEMORY_OBJECT_EXT`, `glImportMemoryFdEXT` of `allocation` bytes, `glBufferStorageMemEXT` of `size` bytes at
///   offset 0, and `glImportSemaphoreFdEXT` for both semaphores). `picture` is always in the new ones then.
/// - For each picture in buffer B: `glWaitSemaphoreEXT(ready(B))`, naming B's buffer, **exactly once,** before B is read, also if the picture is
///   never shown.
/// - Then, **exactly once,** when it shows anything else (the next shared picture, a blank or a picture from the processor), and at the latest
///   before the call after the next one: `glSignalSemaphoreEXT(released(B))`, naming B's buffer, and `glFlush`. On `None` it may keep B.
/// - It stops using all buffers (`glFinish`) before sharing is turned off or the [`crate::Rdp`] is dropped.
///
/// The RDP writes a picture only into a buffer that is neither the one that it handed out last nor the one that it started last. Before it
/// writes one that it handed out, its submission waits for `released` and takes the buffer from `VK_QUEUE_FAMILY_EXTERNAL`; after writing, the
/// same submission gives it to `VK_QUEUE_FAMILY_EXTERNAL` and signals `ready`.
#[derive(Debug, Default)]
pub struct Shared {
    /// When this is not empty, the front end drops every buffer that it had, without signaling them, after a `glFinish`, and imports these
    /// before it uses `picture`.
    pub buffers: Vec<SharedBuffer>,
    /// The picture that the call before started, or `None` when it started none or the VI showed nothing.
    pub picture: Option<SharedPicture>,
}

/// How many shared buffers there are: the GPU writes one while the front end shows another, and the third waits for the next picture.
const BUFFERS: usize = 3;

/// Where a shared buffer is in the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    /// Never used: it needs no wait and no transfer.
    Fresh,
    /// The last call started a picture in it, which the next call hands out.
    Started,
    /// Handed out last: the front end can still show it.
    Shown,
    /// Handed out before the last one that was handed out, so the front end signaled `released` before this call, and gave it back.
    Released,
}

/// One shared buffer of ours.
struct Slot {
    id: u32,
    buffer: Arc<Buffer>,
    ready: Arc<Semaphore>,
    released: Arc<Semaphore>,
    turn: Turn,
}

/// The picture that the last call started, for the next one.
#[derive(Debug, Default)]
struct Started {
    picture: Option<SharedPicture>,
    /// A new set of buffers, which the picture is in.
    buffers: Vec<SharedBuffer>,
}

/// Everything of sharing. It is no part of the state, and changes nothing exact.
pub(crate) struct Sharing {
    gpu: Gpu,
    /// The buffers, and the scale (its power of two) that they were made for.
    set: Vec<Slot>,
    log2: Option<u32>,
    /// Earlier sets, with how many more calls they are kept: the front end deletes its objects of a set when it gets the next one.
    retired: Vec<(Vec<Slot>, u32)>,
    next_id: u32,
    started: Started,
    /// The last field, when the last picture was interlaced, and the buffer with its rows.
    last_field: Option<Picture>,
    last: Option<Arc<Buffer>>,
}

/// What the next picture needs: its buffer, and how it is woven.
pub(crate) struct Plan {
    index: usize,
    weave: u32,
    woven: Picture,
}

impl Sharing {
    /// Sharing on this device, with no buffers yet, whose numbers start at `next_id`.
    pub(crate) fn new(gpu: &Gpu, next_id: u32) -> Result<Sharing, Error> {
        gpu.can_share()?;
        Ok(Sharing {
            gpu: gpu.clone(),
            set: Vec::new(),
            log2: None,
            retired: Vec::new(),
            next_id,
            started: Started::default(),
            last_field: None,
            last: None,
        })
    }

    /// The number of the next buffer that would be made.
    pub(crate) fn next_id(&self) -> u32 {
        self.next_id
    }

    /// The bytes of the largest picture at a scale: 640 dots by 576 rows (two of PAL's fields), times the scale.
    fn largest(log2: u32) -> usize {
        (640 << log2) * (576 << log2) * 4
    }

    /// Called first in each call: earlier sets that the front end has let go of are dropped. The GPU keeps what it still uses.
    fn age(&mut self) {
        for (_, calls) in &mut self.retired {
            *calls = calls.saturating_sub(1);
        }
        self.retired.retain(|(_, calls)| *calls > 0);
    }

    /// Makes a new set for this scale, when there is none for it. Gives what the front end imports.
    fn set_for(&mut self, log2: u32) -> Result<Vec<SharedBuffer>, Error> {
        if self.log2 == Some(log2) && self.set.len() == BUFFERS {
            return Ok(Vec::new());
        }
        let mut set = Vec::with_capacity(BUFFERS);
        let mut buffers = Vec::with_capacity(BUFFERS);
        for _ in 0..BUFFERS {
            let Exported { buffer, memory, allocation } =
                self.gpu.exported_buffer(Sharing::largest(log2))?;
            let (ready, ready_fd) = self.gpu.exported_semaphore()?;
            let (released, released_fd) = self.gpu.exported_semaphore()?;
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1);
            buffers.push(SharedBuffer {
                id,
                memory,
                allocation,
                size: buffer.size() as u64,
                dedicated: true,
                ready: ready_fd,
                released: released_fd,
            });
            set.push(Slot { id, buffer, ready, released, turn: Turn::Fresh });
        }
        // The front end shows a picture of the old set until it gets this one, and deletes it then: it is kept one call longer.
        let old = std::mem::replace(&mut self.set, set);
        if !old.is_empty() {
            self.retired.push((old, 2));
        }
        self.log2 = Some(log2);
        Ok(buffers)
    }

    /// Chooses the buffer and the weaving of a picture of this shape (one field's rows), and makes the buffers that it needs.
    pub(crate) fn plan(
        &mut self,
        picture: Picture,
        log2: u32,
        follows: bool,
    ) -> Result<(Plan, Vec<SharedBuffer>), Error> {
        self.age();
        let buffers = self.set_for(log2)?;
        // The one that the last call started and the one that was handed out last are in use; one of the others is not.
        let index = self
            .set
            .iter()
            .position(|slot| matches!(slot.turn, Turn::Fresh | Turn::Released))
            .ok_or_else(|| Error {
                device_lost: false,
                message: "no shared buffer is free".into(),
            })?;
        let Some(field) = picture.field else {
            return Ok((Plan { index, weave: 0, woven: picture }, buffers));
        };
        // As n64emu's `Weaver`: the last field is used when it is the other one, of the same shape, of the frame just before.
        let other = match field {
            Parity::Even => Parity::Odd,
            Parity::Odd => Parity::Even,
        };
        let size = picture.width as usize * picture.height as usize * 4;
        let room = self.last.as_ref().is_some_and(|last| last.size() >= size);
        let fits =
            follows && room && self.last_field == Some(Picture { field: Some(other), ..picture });
        if !room {
            self.last = Some(self.gpu.buffer(size.next_power_of_two(), false)?);
        }
        let woven = Picture { height: picture.height * 2, ..picture };
        Ok((Plan { index, weave: if fits { 1 } else { 2 }, woven }, buffers))
    }

    /// What [`crate::vi::Vi::start`] needs for this plan.
    pub(crate) fn target(&self, plan: &Plan) -> crate::vi::Shared<'_> {
        let slot = &self.set[plan.index];
        crate::vi::Shared {
            buffer: &slot.buffer,
            released: (slot.turn == Turn::Released).then_some(&slot.released),
            ready: &slot.ready,
            last: self.last.as_ref().unwrap_or(&slot.buffer),
            weave: plan.weave,
        }
    }

    /// After a picture was started by plan (or none, when the VI showed nothing): gives the one that the call before started, and keeps
    /// this one for the next call.
    pub(crate) fn hand_out(
        &mut self,
        started: Option<(Plan, Vec<SharedBuffer>, Picture)>,
    ) -> Shared {
        let next = match started {
            None => {
                self.age();
                self.last_field = None;
                Started::default()
            }
            Some((plan, buffers, field)) => {
                let slot = &mut self.set[plan.index];
                slot.turn = Turn::Started;
                self.last_field = field.field.is_some().then_some(field);
                Started {
                    picture: Some(SharedPicture {
                        id: slot.id,
                        picture: plan.woven,
                        stride: plan.woven.width * 4,
                        offset: 0,
                    }),
                    buffers,
                }
            }
        };
        let given = std::mem::replace(&mut self.started, next);
        if let Some(picture) = &given.picture {
            // The front end shows this one from now on, and gives back the one that it showed before.
            for slot in &mut self.set {
                if slot.id == picture.id {
                    slot.turn = Turn::Shown;
                } else if slot.turn == Turn::Shown {
                    slot.turn = Turn::Released;
                }
            }
        }
        Shared { buffers: given.buffers, picture: given.picture }
    }
}

//! Pictures that stay in the GPU's memory: for a front end's OpenGL, and as DMA-BUFs for an encoder.
//!
//! This is n64emu's own code. The protocol is that of `docs/hw/rdp.md`, and the same as `n64-rdp`'s.

use std::os::fd::{AsRawFd, OwnedFd};

use ash::vk as api;
use n64_rdp::{DmabufEvent, DmabufFrame, Parity, Shared, SharedBuffer, SharedPicture};

use super::Renderer;
use super::external::{Handle, SharedMemory, SharedSemaphore, Way, hand_over};
use super::vk::{Commands, Image, Rows};
use crate::memory::Memory;
use crate::vi::View;
use crate::{Error, Picture};

/// The most dots of a whole picture, with both fields of PAL.
pub(super) const LARGEST: [u32; 2] = [640, 576];
/// Encoders want rows that start at a multiple of these bytes.
const DMABUF_STRIDE: u32 = 256;
/// The exact RDP's slots have the numbers below.
const FIRST_SLOT: u64 = 1 << 32;

/// A buffer that a front end opened.
#[derive(Debug)]
struct Buffer {
    id: u32,
    memory: SharedMemory,
    ready: SharedSemaphore,
    released: SharedSemaphore,
    /// The front end got a picture in it since we wrote it last, and signals when it is done with it.
    handed_out: bool,
}

/// One DMA-BUF of the ring.
#[derive(Debug)]
struct Slot {
    id: u64,
    memory: SharedMemory,
    fd: OwnedFd,
    presented: bool,
}

/// A picture that the call before started.
#[derive(Debug)]
struct Started<T> {
    in_: T,
    picture: Picture,
    stride: u32,
    batch: u64,
}

#[derive(Debug, Default)]
pub(super) struct Sharing {
    on: bool,
    /// With the scale that they are made for.
    buffers: Option<(u32, [Buffer; 3])>,
    /// The ones before these. The front end may still show the last picture in them.
    old: Option<[Buffer; 3]>,
    /// Descriptors that go out with the first picture in the new buffers.
    new: Vec<SharedBuffer>,
    /// The buffer that was handed out last, by its place.
    last_out: Option<usize>,
    started: Option<Started<usize>>,
    next_id: u32,

    ring: Option<(u32, [Slot; 3])>,
    next_slot: u64,
    slot: usize,
    started_slot: Option<Started<usize>>,
}

/// The other field is in the rows between this one's: whether the last picture can be used for them.
pub(super) fn weaves(now: &Picture, last: Option<&Picture>, follows: bool) -> bool {
    let Some(last) = last else { return false };
    follows
        && now.field.is_some()
        && last.field.is_some()
        && now.field != last.field
        && (now.width, now.height, now.whole, now.at)
            == (last.width, last.height, last.whole, last.at)
}

pub(super) fn woven(picture: Picture) -> Picture {
    let fields = if picture.field.is_some() { 2 } else { 1 };
    Picture { height: picture.height * fields, ..picture }
}

/// Copies a picture into a buffer. Interlaced, its rows go to the field's places, and the last field's, or its own again, beside them.
pub(super) fn write(
    commands: &Commands,
    images: &mut [Option<Image>; 2],
    picture: &Picture,
    weave: bool,
    buffer: api::Buffer,
    stride: u32,
) {
    let [now, last] = images;
    let Some(field) = picture.field else {
        if let Some(now) = now {
            let (width, height) = (picture.width, picture.height);
            let rows = Rows { buffer, offset: 0, stride: stride / 4, width, height };
            commands.copy_out(now, rows);
        }
        return;
    };
    let own = u32::from(field == Parity::Odd);
    let rows = |row: u32| Rows {
        buffer,
        offset: u64::from(row * stride),
        stride: stride / 4 * 2,
        width: picture.width,
        height: picture.height,
    };
    if let Some(now) = now {
        commands.copy_out(now, rows(own));
        // The rows lie between those of the first copy.
        commands.order_copies();
        if !weave {
            commands.copy_out(now, rows(1 - own));
        }
    }
    if weave && let Some(last) = last {
        commands.copy_out(last, rows(1 - own));
    }
}

impl Renderer {
    /// Turns pictures for a front end on or off. New buffers are made each time.
    pub fn share(&mut self, on: bool) -> Result<(), Error> {
        let next_id = self.sharing.next_id;
        let dmabufs = std::mem::take(&mut self.sharing);
        self.sharing = Sharing {
            next_id,
            ring: dmabufs.ring,
            next_slot: dmabufs.next_slot,
            slot: dmabufs.slot,
            started_slot: dmabufs.started_slot,
            ..Sharing::default()
        };
        if on {
            self.new_buffers()?;
            self.sharing.on = true;
        }
        Ok(())
    }

    fn new_buffers(&mut self) -> Result<(), Error> {
        let scale = self.scale;
        let size = LARGEST.map(|v| u64::from(v * scale)).iter().product::<u64>() * 4;
        let device = self.device.clone();
        let mut new = Vec::new();
        let mut make = || {
            let buffer = Buffer {
                id: self.sharing.next_id,
                memory: SharedMemory::new(&device, size, Handle::Opaque)?,
                ready: SharedSemaphore::new(&device)?,
                released: SharedSemaphore::new(&device)?,
                handed_out: false,
            };
            self.sharing.next_id = self.sharing.next_id.wrapping_add(1);
            new.push(SharedBuffer {
                id: buffer.id,
                memory: buffer.memory.export()?,
                allocation: buffer.memory.allocation,
                size,
                dedicated: true,
                ready: buffer.ready.export()?,
                released: buffer.released.export()?,
            });
            Ok::<_, Error>(buffer)
        };
        let buffers = [make()?, make()?, make()?];
        let s = &mut self.sharing;
        s.old = s.buffers.replace((scale, buffers)).map(|b| b.1);
        s.new = new;
        s.last_out = None;
        Ok(())
    }

    /// Gives the picture that the call before started, and starts the next one.
    pub fn shared_picture(
        &mut self,
        view: Option<&View>,
        address: Option<u32>,
        memory: &mut Memory,
        follows: bool,
    ) -> Result<Shared, Error> {
        if !self.sharing.on {
            return Err(Error {
                device_lost: false,
                message: "the raster renderer: sharing is off".into(),
            });
        }
        let started = self.sharing.started.take();
        let mut out = Shared { buffers: Vec::new(), picture: None };
        if let (Some(started), Some((_, buffers))) = (&started, &mut self.sharing.buffers) {
            let buffer = &mut buffers[started.in_];
            buffer.handed_out = true;
            out.picture = Some(SharedPicture {
                id: buffer.id,
                picture: started.picture,
                stride: started.stride,
                offset: 0,
            });
            out.buffers = std::mem::take(&mut self.sharing.new);
            // The front end drops the ones before them now.
            self.sharing.old = None;
        }
        // The buffer that is handed out now, and the one that it may show until it has this one.
        let mut busy = [started.as_ref().map(|s| s.in_), self.sharing.last_out];
        if let Some(started) = &started {
            self.sharing.last_out = Some(started.in_);
        }

        let Some(view) = view else {
            self.shown[0] = None;
            self.submit()?;
            return Ok(out);
        };
        if self.sharing.buffers.as_ref().is_none_or(|b| b.0 != self.scale) {
            self.new_buffers()?;
            busy = [None; 2];
        }
        let picture = self.show(view, address, memory)?;
        let weave = weaves(&picture, self.shown[1].as_ref(), follows);
        let place = (0..3).find(|i| !busy.contains(&Some(*i))).unwrap_or(0);
        let stride = picture.width * 4;
        self.open()?;
        let (mut wait, mut signal) = (None, None);
        if let (Some(batch), Some((_, buffers))) = (&self.open, &mut self.sharing.buffers) {
            let buffer = &mut buffers[place];
            if buffer.handed_out {
                wait = Some(buffer.released.raw);
                hand_over(&batch.commands, &buffer.memory, Way::In);
                buffer.handed_out = false;
            }
            write(&batch.commands, &mut self.pictures, &picture, weave, buffer.memory.raw, stride);
            hand_over(&batch.commands, &buffer.memory, Way::Out);
            signal = Some(buffer.ready.raw);
        }
        let batch = self.device.batch();
        self.submit_with(wait, signal)?;
        self.sharing.started = Some(Started { in_: place, picture: woven(picture), stride, batch });
        Ok(out)
    }

    fn new_ring(&mut self) -> Result<(), Error> {
        let scale = self.scale;
        let [width, height] = LARGEST.map(|v| v * scale);
        let stride = (width * 4).next_multiple_of(DMABUF_STRIDE);
        let size = u64::from(stride) * u64::from(height);
        let device = self.device.clone();
        let mut make = || {
            let memory = SharedMemory::new(&device, size, Handle::Dmabuf)?;
            let fd = memory.export()?;
            self.sharing.next_slot += 1;
            let id = FIRST_SLOT + self.sharing.next_slot;
            Ok::<_, Error>(Slot { id, memory, fd, presented: false })
        };
        let slots = [make()?, make()?, make()?];
        self.sharing.ring = Some((scale, slots));
        self.sharing.slot = 0;
        Ok(())
    }

    /// Presents the picture that the call before started, when the GPU is done with it.
    fn present<E>(
        &mut self,
        f: &mut impl FnMut(DmabufEvent) -> Result<(), E>,
    ) -> Result<Result<(), E>, Error> {
        let Some(started) = self.sharing.started_slot.take() else {
            return Ok(f(DmabufEvent::Present(None)));
        };
        self.wait_for(started.batch)?;
        let Some((_, slots)) = &mut self.sharing.ring else {
            return Ok(f(DmabufEvent::Present(None)));
        };
        let slot = &mut slots[started.in_];
        slot.presented = true;
        Ok(f(DmabufEvent::Present(Some(DmabufFrame {
            id: slot.id,
            fd: slot.fd.as_raw_fd(),
            picture: started.picture,
            stride: started.stride,
            offset: 0,
        }))))
    }

    /// Starts the next picture in a DMA-BUF, and presents the one that the call before started.
    pub fn dmabuf_picture<E>(
        &mut self,
        view: Option<&View>,
        address: Option<u32>,
        memory: &mut Memory,
        follows: bool,
        mut f: impl FnMut(DmabufEvent) -> Result<(), E>,
    ) -> Result<Result<(), E>, Error> {
        let Some(view) = view else {
            self.shown[0] = None;
            self.submit()?;
            return self.present(&mut f);
        };
        let mut presented = false;
        if self.sharing.ring.as_ref().is_none_or(|r| r.0 != self.scale) {
            // The last picture is in the old ring, and goes out before that is given up.
            if self.sharing.ring.is_some() {
                if let Err(e) = self.present(&mut f)? {
                    return Ok(Err(e));
                }
                if let Err(e) = f(DmabufEvent::Wait(0)) {
                    return Ok(Err(e));
                }
                presented = true;
            }
            self.new_ring()?;
        }
        let place = self.sharing.slot;
        if let Some((_, slots)) = &mut self.sharing.ring
            && slots[place].presented
        {
            if let Err(e) = f(DmabufEvent::Wait(slots[place].id)) {
                return Ok(Err(e));
            }
            slots[place].presented = false;
        }
        let picture = self.show(view, address, memory)?;
        let weave = weaves(&picture, self.shown[1].as_ref(), follows);
        let stride = (picture.width * 4).next_multiple_of(DMABUF_STRIDE);
        self.open()?;
        if let (Some(batch), Some((_, slots))) = (&self.open, &self.sharing.ring) {
            // Nothing of what it had is needed, so it is not taken back from outside.
            let slot = &slots[place];
            write(&batch.commands, &mut self.pictures, &picture, weave, slot.memory.raw, stride);
            hand_over(&batch.commands, &slot.memory, Way::Out);
        }
        let batch = self.device.batch();
        self.submit()?;
        let started = Started { in_: place, picture: woven(picture), stride, batch };
        let result = if presented { Ok(()) } else { self.present(&mut f)? };
        self.sharing.started_slot = Some(started);
        self.sharing.slot = (place + 1) % 3;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_is_woven_only_with_the_other_one_of_the_same_shape() {
        let even = Picture {
            width: 640,
            height: 240,
            field: Some(Parity::Even),
            whole: [640, 240],
            at: [0, 0],
        };
        let odd = Picture { field: Some(Parity::Odd), ..even };
        assert!(weaves(&odd, Some(&even), true));
        assert!(!weaves(&odd, Some(&even), false));
        assert!(!weaves(&odd, Some(&odd), true));
        assert!(!weaves(&odd, Some(&Picture { width: 320, ..even }), true));
        assert!(!weaves(&odd, None, true));
        assert_eq!((woven(odd).height, woven(odd).whole), (480, [640, 240]));
    }
}

//! Pictures that Android and macOS show from where they are ([`forge_gpu_picture`]).
//!
//! This is n64emu's own code, with the rules of [`n64_rdp::Rdp::show_picture`].

use std::sync::Arc;

use ash::vk as api;
use forge_gpu_picture::Ring;
use n64_rdp::Shown;

use super::Renderer;
use super::share::{LARGEST, weaves, woven, write};
use super::vk::{Device, HostBuffer};
use crate::Error;
use crate::memory::Memory;
use crate::vi::View;

pub(super) struct Pictures {
    ring: Ring,
    /// Where the picture is woven, tightly packed, and the scale that it is made for.
    buffer: Option<(u32, HostBuffer)>,
    /// The picture that the call before started, with its batch. An `IOSurface` has no fence that the window waits for, so it is shown
    /// one call later.
    #[cfg(target_os = "macos")]
    started: Option<(forge_gpu_picture::Target, crate::Picture, u64)>,
    _device: Arc<Device>,
}

impl std::fmt::Debug for Pictures {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Pictures").field("buffer", &self.buffer).finish_non_exhaustive()
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.ring.destroy();
    }
}

impl Renderer {
    pub fn shows_pictures(&self) -> bool {
        self.device.shows_pictures
    }

    pub fn show_picture(
        &mut self,
        view: Option<&View>,
        address: Option<u32>,
        memory: &mut Memory,
        follows: bool,
    ) -> Result<Shown, Error> {
        let mut pictures = match self.system.take() {
            Some(pictures) => pictures,
            None => {
                let Some(ring) = self.device.picture_ring() else {
                    return Ok(Shown::Gone("the GPU shares no pictures".into()));
                };
                Pictures {
                    ring,
                    buffer: None,
                    #[cfg(target_os = "macos")]
                    started: None,
                    _device: self.device.clone(),
                }
            }
        };
        let result = self.show_one(&mut pictures, view, address, memory, follows);
        self.system = Some(pictures);
        result
    }

    fn show_one(
        &mut self,
        pictures: &mut Pictures,
        view: Option<&View>,
        address: Option<u32>,
        memory: &mut Memory,
        follows: bool,
    ) -> Result<Shown, Error> {
        #[cfg(target_os = "macos")]
        let before = match pictures.started.take() {
            Some((target, picture, batch)) => {
                self.wait_for(batch)?;
                match pictures.ring.finish(target) {
                    Ok(frame) => Shown::New(frame, picture),
                    Err(why) => return Ok(Shown::Gone(why)),
                }
            }
            None => Shown::Same,
        };
        #[cfg(target_os = "android")]
        let before = Shown::Same;
        let Some(view) = view else {
            self.shown[0] = None;
            self.submit()?;
            return Ok(if matches!(before, Shown::Same) { Shown::Blank } else { before });
        };
        let picture = self.show(view, address, memory)?;
        let weave = weaves(&picture, self.shown[1].as_ref(), follows);
        let whole = woven(picture);
        // For a new size it waits for the device, so what is recorded goes first.
        self.submit()?;
        let target = match pictures.ring.begin((whole.width, whole.height)) {
            Ok(Some(target)) => target,
            Ok(None) => return Ok(before),
            Err(why) => return Ok(Shown::Gone(why)),
        };
        if pictures.buffer.as_ref().is_none_or(|b| b.0 != self.scale) {
            let size = LARGEST.map(|v| (v * self.scale) as usize).iter().product::<usize>() * 4;
            let usage = api::BufferUsageFlags::TRANSFER_DST | api::BufferUsageFlags::TRANSFER_SRC;
            pictures.buffer =
                Some((self.scale, HostBuffer::new(&self.device, size, usage, false)?));
        }
        self.open()?;
        if let (Some(batch), Some((_, buffer))) = (&self.open, &pictures.buffer) {
            // The picture before was copied from it.
            batch.commands.order_copies();
            let stride = picture.width * 4;
            write(&batch.commands, &mut self.pictures, &picture, weave, buffer.raw, stride);
            batch.commands.copy_to_picture(buffer, &pictures.ring, &target);
        }
        #[cfg(target_os = "macos")]
        let batch = self.device.batch();
        self.submit_with(target.wait, target.signal)?;
        #[cfg(target_os = "macos")]
        {
            pictures.started = Some((target, whole, batch));
            Ok(before)
        }
        #[cfg(target_os = "android")]
        Ok(match pictures.ring.finish(target) {
            Ok(frame) => Shown::New(frame, whole),
            Err(why) => Shown::Gone(why),
        })
    }
}

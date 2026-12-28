//! Pictures that Android and macOS show from where they are ([`forge_gpu_picture`]). This is n64emu's own code, and is not ported.

use std::sync::Arc;

use forge_gpu_picture::{Frame, Ring, Target};

use crate::vulkan::{Buffer, Gpu};
use crate::{Error, Picture};

/// What [`crate::Rdp::show_picture`] gives.
#[derive(Debug)]
pub enum Shown {
    /// A picture for the system to show, and what it is: **woven,** as in [`crate::SharedPicture::picture`].
    New(Frame, Picture),
    /// There is no new one, and the one before it stays.
    Same,
    /// The VI shows nothing.
    Blank,
    /// The GPU cannot give its pictures so, and why. The RDP goes on, and gives pixels.
    Gone(String),
}

/// The ring, and what makes pictures for it. It is no part of the state, and changes nothing exact.
pub(crate) struct Pictures {
    gpu: Gpu,
    pub(crate) ring: Ring,
    /// Where the VI's pass writes, tightly packed.
    out: Option<Arc<Buffer>>,
    /// The last field, when the last picture was interlaced, and the buffer with its rows.
    pub(crate) last_field: Option<Picture>,
    pub(crate) last: Option<Arc<Buffer>>,
    /// The picture that the call before started. An `IOSurface` has no fence that the window waits for, so it is shown one call later.
    #[cfg(target_os = "macos")]
    pub(crate) started: Option<(Target, Picture)>,
}

impl Pictures {
    pub(crate) fn new(gpu: &Gpu) -> Result<Self, String> {
        Ok(Self {
            gpu: gpu.clone(),
            ring: gpu.picture_ring().ok_or("the GPU shares no pictures")?,
            out: None,
            last_field: None,
            last: None,
            #[cfg(target_os = "macos")]
            started: None,
        })
    }

    /// The buffer for a picture of this many bytes.
    pub(crate) fn out(&mut self, bytes: usize) -> Result<Arc<Buffer>, Error> {
        match &self.out {
            Some(out) if out.size() >= bytes => Ok(out.clone()),
            _ => Ok(self.out.insert(self.gpu.buffer(bytes.next_power_of_two(), false)?).clone()),
        }
    }

    /// A place for a picture, or `None` while all are shown or wait to be.
    pub(crate) fn begin(&mut self, picture: Picture) -> Result<Option<Target>, String> {
        // For a new size it waits for the device.
        let _locked = self.gpu.lock_queue();
        self.ring.begin((picture.width, picture.height))
    }

    /// The picture that the call before started, when the GPU is done with it.
    #[cfg(target_os = "macos")]
    pub(crate) fn finish(
        &mut self,
        renderer: &mut crate::renderer::Renderer,
    ) -> Result<Shown, Error> {
        let Some((target, picture)) = self.started.take() else { return Ok(Shown::Same) };
        if let Some(out) = &self.out {
            renderer.wait_for(out, crate::Why::Picture)?;
        }
        Ok(match self.ring.finish(target) {
            Ok(frame) => Shown::New(frame, picture),
            Err(why) => Shown::Gone(why),
        })
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        let _locked = self.gpu.lock_queue();
        self.ring.destroy();
    }
}

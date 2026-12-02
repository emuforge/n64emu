//! **The real RDP,** `n64-rdp`, behind the core's [`parts::Rdp`](crate::parts::Rdp), and how its GPU is chosen.
//!
//! The crate's rules, from its rustdoc, are kept here and in `memory.rs`: [`Rdp::finish`](crate::parts::Rdp::finish) comes before a read of what
//! `pending_writes` names and before a write of what `pending` names, the memory is written only through `write` and `write_ninth`,
//! RDRAM's bytes are saved by the core and not by the RDP, `picture` gets the field's number, and a blank picture has no dots.
//! **After any error, every call fails with it,** so the console stops and says why. It goes on only from a whole state, with an RDP
//! that is made again (and a device that is opened again, if it was lost), as the crate asks.
//!
//! **The core never takes the first GPU that it finds:** [`Graphics::device`] names one, and without a name it is a device of the CPU
//! type (such as Mesa's llvmpipe).

use std::ops::Range;

use forge_state::{StateIo, Stateful};
use n64_rdp::{Device, Error, Gpu, Memory, Rdp, RdpState, Rdram, ViRegisters};

use crate::{
    Graphics, Parity, Picture,
    parts::{self, Kept},
};

/// Vulkan's number for a device of the CPU type (`VK_PHYSICAL_DEVICE_TYPE_CPU`), as [`Device::kind`] gives it.
const CPU: i32 = 4;

/// A Vulkan device that the RDP can use, for a front end that lets the player choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphicsDevice {
    /// Its name, as its driver gives it. [`Graphics::device`] takes it.
    pub name: String,
    /// It runs on the CPU. Without a name, the console takes such a device.
    pub cpu: bool,
    /// Vulkan's type of the device: 1 integrated, 2 discrete, 3 virtual, 4 CPU, and 0 other. Apps can choose by it.
    pub kind: i32,
}

/// All Vulkan devices, in the loader's order. It opens none of them.
///
/// # Errors
/// There is no Vulkan loader, or it failed.
pub fn graphics_devices() -> Result<Vec<GraphicsDevice>, String> {
    let all = Device::all().map_err(|why| why.message)?;
    Ok(all
        .iter()
        .map(|device| GraphicsDevice {
            name: device.name().into(),
            cpu: device.kind() == CPU,
            kind: device.kind(),
        })
        .collect())
}

/// Which of these devices (name and kind) is meant. **A name** is the one with that name, or else the only one whose name has it in
/// it. **Without one,** it is the first device of the CPU type. Nothing else is taken.
fn choose(devices: &[(&str, i32)], name: Option<&str>) -> Result<usize, String> {
    let names = || devices.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", ");
    let Some(wanted) = name else {
        return devices.iter().position(|&(_, kind)| kind == CPU).ok_or_else(|| {
            format!("there is no Vulkan device that runs on the CPU (such as llvmpipe), so choose one by its name: {}", names())
        });
    };
    if let Some(at) = devices.iter().position(|&(name, _)| name == wanted) {
        return Ok(at);
    }
    let mut having = devices.iter().enumerate().filter(|(_, (name, _))| name.contains(wanted));
    match (having.next(), having.next()) {
        (Some((at, _)), None) => Ok(at),
        (Some(_), Some(_)) => {
            Err(format!("more than one Vulkan device is called \"{wanted}\": {}", names()))
        }
        (None, _) => {
            Err(format!("there is no Vulkan device called \"{wanted}\". There are: {}", names()))
        }
    }
}

/// Opens the device that the option names.
pub(crate) fn open(graphics: &Graphics) -> Result<(Device, Gpu), String> {
    let all = Device::all().map_err(|why| words(&why))?;
    let kinds: Vec<(&str, i32)> = all.iter().map(|device| (device.name(), device.kind())).collect();
    let device = all.get(choose(&kinds, graphics.device.as_deref())?).cloned();
    let device = device.ok_or("the device is gone")?;
    let gpu = device.open().map_err(|why| words(&why))?;
    Ok((device, gpu))
}

/// What went wrong, for the player.
fn words(why: &Error) -> String {
    let lost = if why.device_lost { " (the device was lost)" } else { "" };
    format!("the RDP's GPU failed{lost}: {}", why.message)
}

/// The RDP and the memory that it shares with the console.
#[derive(Debug)]
pub(crate) struct RealRdp {
    device: Device,
    gpu: Gpu,
    size: u32,
    rdp: Rdp,
    rdram: Rdram,
    /// What it is at power-on, so that a state can be read into something of the right size without the GPU.
    blank: RdpState,
    /// The render scale and whether pictures are shared, which an RDP that is made again after an error gets too.
    scale: u32,
    sharing: bool,
    /// The first error. From then on, every call fails with it.
    failed: Option<Error>,
}

impl RealRdp {
    /// An RDP as it is at power-on, with `size` bytes of RDRAM.
    pub(crate) fn new((device, gpu): (Device, Gpu), size: u32) -> Result<Self, String> {
        let (mut rdp, mut rdram) = Rdp::new(&gpu, size).map_err(|why| words(&why))?;
        let blank = rdp.save(&mut rdram).map_err(|why| words(&why))?;
        Ok(Self { device, gpu, size, rdp, rdram, blank, scale: 1, sharing: false, failed: None })
    }

    /// The result of a call, and the error that stays.
    fn note<T>(&mut self, result: Result<T, Error>) -> Result<T, String> {
        result.map_err(|why| {
            let said = words(&why);
            self.failed.get_or_insert(why);
            said
        })
    }

    fn failed(&self) -> Result<(), String> {
        self.failed.as_ref().map_or(Ok(()), |why| Err(words(why)))
    }

    /// After an error, the RDP is made again, on a device that is opened again if it was lost. The core writes all of RDRAM after this.
    fn again(&mut self) -> Result<(), String> {
        let Some(why) = self.failed.take() else { return Ok(()) };
        if why.device_lost {
            match self.device.open() {
                Ok(gpu) => self.gpu = gpu,
                Err(again) => {
                    self.failed = Some(again);
                    return self.failed();
                }
            }
        }
        match Rdp::new(&self.gpu, self.size) {
            Ok((rdp, rdram)) => (self.rdp, self.rdram) = (rdp, rdram),
            Err(again) => {
                self.failed = Some(again);
                return self.failed();
            }
        }
        // The extras that were on stay on. A new set of shared buffers comes with the next picture.
        let scaled = self.rdp.set_render_scale(self.scale);
        self.note(scaled)?;
        #[cfg(unix)]
        if self.sharing {
            let shared = self.rdp.share(true);
            self.note(shared)?;
        }
        Ok(())
    }
}

impl Kept for RealRdp {
    type Read = RdpState;

    /// The ninth bits, TMEM and what commands set, in `n64-rdp`'s own section. RDRAM's bytes are the console's to save.
    fn save(&mut self, io: &mut StateIo) {
        let saved = self.failed().and_then(|()| {
            let saved = self.rdp.save(&mut self.rdram);
            self.note(saved)
        });
        match saved {
            Ok(mut state) => state.state(io),
            Err(why) => io.fail(why),
        }
    }

    fn read_state(&self, io: &mut StateIo) -> RdpState {
        let mut read = self.blank.clone();
        read.state(io);
        read
    }

    fn replace(&mut self, read: RdpState) -> Result<(), String> {
        self.again()?;
        let loaded = self.rdp.load(&read, &mut self.rdram);
        self.note(loaded)
    }
}

impl parts::Rdp for RealRdp {
    fn length(first: u64) -> usize {
        n64_rdp::length(first)
    }

    fn bytes(&mut self) -> &[u8] {
        self.rdram.bytes()
    }

    fn write(&mut self, range: Range<u32>) -> &mut [u8] {
        Memory::write(&mut self.rdram, range)
    }

    /// `n64-rdp` has one bit for each byte, with byte 0's in bit 7 of its first byte. So the four of a word are the upper or the lower half of a byte.
    fn ninth(&mut self, address: u32) -> u8 {
        let byte = self.rdram.ninth().get(address as usize / 8).copied().unwrap_or(0);
        byte >> half(address) & 0xF
    }

    fn set_ninth(&mut self, address: u32, bits: u8) {
        let at = address / 8;
        let shift = half(address);
        if let Some(byte) = self.rdram.write_ninth(at..at + 1).first_mut() {
            *byte = *byte & !(0xF << shift) | (bits & 0xF) << shift;
        }
    }

    fn commands(&mut self, words: &[u64]) -> Result<(), String> {
        self.failed()?;
        let done = self.rdp.commands(words, &mut self.rdram);
        self.note(done)
    }

    fn finish(&mut self) -> Result<(), String> {
        self.failed()?;
        let done = self.rdp.finish(&mut self.rdram);
        self.note(done)
    }

    fn pending(&self) -> &[Range<u32>] {
        self.rdp.pending()
    }

    fn pending_writes(&self) -> &[Range<u32>] {
        self.rdp.pending_writes()
    }

    fn unsent(&self) -> &[Range<u32>] {
        self.rdp.unsent()
    }

    fn send(&mut self) -> Result<(), String> {
        self.failed()?;
        let done = self.rdp.send(&mut self.rdram);
        self.note(done)
    }

    fn picture(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, String> {
        self.failed()?;
        let made = self.rdp.picture(&ViRegisters(*registers), field, &mut self.rdram, rgba);
        self.note(made).map(picture)
    }

    fn start_picture(&mut self, registers: &[u32; 14], field: u64) -> Result<(), String> {
        self.failed()?;
        let started = self.rdp.start_picture(&ViRegisters(*registers), field, &mut self.rdram);
        self.note(started)
    }

    fn start_picture_scaled(&mut self, registers: &[u32; 14], field: u64) -> Result<(), String> {
        self.failed()?;
        let started =
            self.rdp.start_picture_scaled(&ViRegisters(*registers), field, &mut self.rdram);
        self.note(started)
    }

    fn take_picture(&mut self, rgba: &mut Vec<u8>) -> Result<Option<Picture>, String> {
        self.failed()?;
        let taken = self.rdp.take_picture(rgba);
        Ok(self.note(taken)?.map(picture))
    }

    fn set_render_scale(&mut self, scale: u32) -> Result<(), String> {
        self.failed()?;
        let done = self.rdp.set_render_scale(scale);
        self.note(done)?;
        self.scale = scale;
        Ok(())
    }

    fn uuids(&self) -> Option<([u8; 16], [u8; 16])> {
        Some(self.gpu.uuids())
    }

    /// **Not an error that stops the console:** a device without what sharing needs only says so, and the front end takes pixels.
    fn share(&mut self, on: bool) -> Result<(), String> {
        self.failed()?;
        #[cfg(unix)]
        {
            match self.rdp.share(on) {
                Ok(()) => {
                    self.sharing = on;
                    Ok(())
                }
                Err(why) if !why.device_lost => Err(words(&why)),
                Err(why) => self.note(Err(why)),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = on;
            Err("pictures are shared only on Linux and other Unix systems".into())
        }
    }

    #[cfg(unix)]
    fn shared_picture(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::SharedFrame, String> {
        self.failed()?;
        let shared = self.rdp.shared_picture(
            &ViRegisters(*registers),
            field,
            &mut self.rdram,
            scaled,
            follows,
        );
        let n64_rdp::Shared { buffers, picture: shown } = self.note(shared)?;
        let picture = shown.map(|shown| crate::SharedPicture {
            id: shown.id,
            picture: picture(shown.picture),
            stride: shown.stride,
            offset: shown.offset,
        });
        Ok(crate::SharedFrame { buffers, picture })
    }

    fn picture_scaled(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, String> {
        self.failed()?;
        let made = self.rdp.picture_scaled(&ViRegisters(*registers), field, &mut self.rdram, rgba);
        self.note(made).map(picture)
    }

    fn time_passes(&mut self, on: bool) {
        self.rdp.time_passes(on);
    }

    fn pass_times(&self) -> Vec<(String, f64, u64)> {
        self.rdp.pass_times()
    }

    fn waits(&self) -> Vec<(&'static str, u64, u64)> {
        self.rdp.waits().all().iter().map(|(name, wait)| (*name, wait.count, wait.nanos)).collect()
    }

    fn host_times(&self) -> Vec<(&'static str, u64, u64)> {
        self.rdp.host_times()
    }

    fn waited_nanos(&self) -> u64 {
        self.rdp.waits().nanos()
    }

    fn time_waits(&mut self, on: bool) {
        self.rdp.time_waits(on);
    }

    fn shader_list(&self) -> Vec<u8> {
        self.rdp.shader_list()
    }

    fn compile_ahead(&mut self, list: &[u8]) {
        self.rdp.compile_ahead(list);
    }
}

/// The core's picture for `n64-rdp`'s.
fn picture(n64_rdp::Picture { width, height, field, whole, at }: n64_rdp::Picture) -> Picture {
    let field = field.map(|field| match field {
        n64_rdp::Parity::Even => Parity::Even,
        n64_rdp::Parity::Odd => Parity::Odd,
    });
    Picture { width, height, field, whole, at }
}

/// **The bit order of the ninth bits, in one place.** `n64-rdp` keeps one bit for each byte of RDRAM, eight in a byte, and bit 7 is the first
/// byte's (its rustdoc, `Memory::ninth`). So the four bits of the word at an address that is a multiple of 8 are the upper half, shifted by
/// the first number here, and those of the word after it the lower half. The core has the first byte's bit in bit 3 of its four.
const SHIFT: [u32; 2] = [4, 0];

/// How far the ninth bits of the word at this address are shifted in their byte.
fn half(address: u32) -> u32 {
    SHIFT[(address >> 2 & 1) as usize]
}

#[cfg(test)]
mod tests;

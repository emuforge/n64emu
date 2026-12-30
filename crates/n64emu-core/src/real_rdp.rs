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
use n64_rdp_raster::{Raster, Source};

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
    #[cfg_attr(not(unix), allow(dead_code))]
    sharing: bool,
    /// The renderer of the scaled pictures, when the RDP mode is Fast. Then the RDP itself draws only at 1x.
    raster: Option<Box<Raster>>,
    /// Whether the picture that was started last is the raster renderer's.
    raster_started: bool,
    /// Why the raster renderer was dropped, until the front end asks.
    raster_stopped: Option<String>,
    /// The first error. From then on, every call fails with it.
    failed: Option<Error>,
}

/// RDRAM for the raster renderer.
struct Exact<'a> {
    rdp: &'a mut Rdp,
    rdram: &'a mut Rdram,
}

/// These bytes, as far as they are in the memory.
fn part(bytes: &[u8], range: &Range<u32>) -> Range<usize> {
    let end = (range.end as usize).min(bytes.len());
    (range.start as usize).min(end)..end
}

impl Source for Exact<'_> {
    fn now(&mut self, range: Range<u32>) -> &[u8] {
        let bytes = self.rdram.bytes();
        &bytes[part(bytes, &range)]
    }

    fn exact(&mut self, range: Range<u32>) -> Result<&[u8], Error> {
        let writes = self.rdp.pending_writes();
        if writes.iter().any(|other| other.start < range.end && range.start < other.end) {
            self.rdp.finish(self.rdram)?;
        }
        Ok(self.now(range))
    }
}

impl RealRdp {
    /// An RDP as it is at power-on, with `size` bytes of RDRAM.
    pub(crate) fn new((device, gpu): (Device, Gpu), size: u32) -> Result<Self, String> {
        let (mut rdp, mut rdram) = Rdp::new(&gpu, size).map_err(|why| words(&why))?;
        let blank = rdp.save(&mut rdram).map_err(|why| words(&why))?;
        Ok(Self {
            device,
            gpu,
            size,
            rdp,
            rdram,
            blank,
            scale: 1,
            sharing: false,
            raster: None,
            raster_started: false,
            raster_stopped: None,
            failed: None,
        })
    }

    /// The result of a call, and the error that stays.
    fn note<T>(&mut self, result: Result<T, Error>) -> Result<T, String> {
        result.map_err(|why| {
            let said = words(&why);
            self.failed.get_or_insert(why);
            said
        })
    }

    /// Calls the raster renderer, if it is on. **Its error stops only itself:** the RDP's own pictures come back.
    fn with_raster<T>(
        &mut self,
        call: impl FnOnce(&mut Raster, &mut Exact<'_>) -> Result<T, Error>,
    ) -> Option<T> {
        let raster = self.raster.as_mut()?;
        match call(raster, &mut Exact { rdp: &mut self.rdp, rdram: &mut self.rdram }) {
            Ok(done) => Some(done),
            Err(why) => {
                self.raster_stopped = Some(why.message);
                self.drop_raster();
                None
            }
        }
    }

    /// The RDP makes the scaled pictures itself again. Its error is met at its next call.
    fn drop_raster(&mut self) {
        self.raster = None;
        self.raster_started = false;
        let scaled = self.rdp.set_render_scale(self.scale);
        let _ = self.note(scaled);
        self.share_again();
    }

    /// The renderer that is on now shares its pictures, if they were shared. **Its buffers are new ones,** which the front end gets with the next
    /// picture in place of all that it had.
    fn share_again(&mut self) {
        #[cfg(unix)]
        if self.sharing {
            let _ = self.rdp.share(false);
            let shared = match &mut self.raster {
                Some(raster) => raster.share(true),
                None => self.rdp.share(true),
            };
            self.sharing = shared.is_ok();
        }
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
        let scale = if self.raster.is_some() { 1 } else { self.scale };
        let scaled = self.rdp.set_render_scale(scale);
        self.note(scaled)?;
        #[cfg(unix)]
        if self.sharing && self.raster.is_none() {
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
        match io.peek_section() {
            Some(tag) if tag == *b"PRDP" || tag == *b"NRDP" => {
                // Cross-platform savestate from WebAssembly (`PacketRdp`) or headless (`NoRdp`):
                // skip the alternate RDP section and start Vulkan RDP from clean power-on state;
                // the following `RAM ` section restores full RDRAM for both VI and the next frame.
                io.skip_section();
            }
            Some(tag) if tag == *b"NR9B" => {
                io.skip_section();
                if io.peek_section() == Some(*b"PRDP") {
                    io.skip_section();
                }
            }
            _ => read.state(io),
        }
        read
    }

    fn replace(&mut self, read: RdpState) -> Result<(), String> {
        self.again()?;
        let loaded = self.rdp.load(&read, &mut self.rdram);
        self.note(loaded)?;
        self.raster_started = false;
        if let Some(raster) = &mut self.raster {
            raster.restart(read.tmem());
        }
        Ok(())
    }
}

impl parts::Rdp for RealRdp {
    fn length(first: u64) -> usize {
        n64_rdp::length(first)
    }

    fn bytes(&mut self) -> &[u8] {
        self.rdram.bytes()
    }

    /// **The whole memory at once is not told to the raster renderer:** that is a state, for which it starts again, or the fast CPU mode's
    /// view of the memory, which names what it wrote later.
    fn write(&mut self, range: Range<u32>) -> &mut [u8] {
        if let Some(raster) = &mut self.raster
            && range != (0..self.size)
        {
            raster.written(range.clone());
        }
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

    fn write_ninth_odd_words(&mut self, first: u32, piece: &[u8]) -> u64 {
        /// Computes one ninth-bits byte for two consecutive 4-byte words (`first` is 8-byte aligned):
        /// upper nibble = word 0 (bytes 1, 3), lower nibble = word 1 (bytes 5, 7).
        /// Bit 0 of bytes 1, 3, 5, 7 sit at bit positions 8, 24, 40, 56 in little-endian `u64`;
        /// multiplying by `(3 << 54) | (3 << 36) | (3 << 18) | 3` packs them into bits 56..64 with disjoint partial products.
        #[inline(always)]
        const fn pack_pair(c: &[u8; 8]) -> u8 {
            let v = u64::from_le_bytes(*c) & 0x0100_0100_0100_0100;
            (v.wrapping_mul(0x00C0_0030_000C_0003) >> 56) as u8
        }
        #[inline(always)]
        const fn diff_nibbles(diff: u8) -> u64 {
            ((diff & 0xF0 != 0) as u64) + ((diff & 0x0F != 0) as u64)
        }
        #[inline(always)]
        const fn diff_nibbles_u64(diff: u64) -> u64 {
            let any = diff | (diff >> 1);
            let any = (any | (any >> 2)) & 0x1111_1111_1111_1111;
            any.count_ones() as u64
        }
        // Fast path: 8-byte aligned writes (16-byte cache lines and nearly all DMAs).
        if first & 7 == 0 && piece.len() & 7 == 0 {
            let start = (first / 8) as usize;
            let pairs = piece.as_chunks::<8>().0;
            let ninth = self.rdram.ninth();
            if start + pairs.len() <= ninth.len() {
                // Most frequent case: a 16-byte cache line (2 ninth bytes).
                if let [p0, p1] = pairs {
                    let (b0, b1) = (pack_pair(p0), pack_pair(p1));
                    let (d0, d1) = (ninth[start] ^ b0, ninth[start + 1] ^ b1);
                    if d0 | d1 == 0 {
                        return 0;
                    }
                    let lo = start + usize::from(d0 == 0);
                    let hi = start + 2 - usize::from(d1 == 0);
                    let dst = self.rdram.write_ninth(lo as u32..hi as u32);
                    if d0 != 0 {
                        dst[0] = b0;
                        if d1 != 0 {
                            dst[1] = b1;
                        }
                    } else {
                        dst[0] = b1;
                    }
                    return diff_nibbles(d0) + diff_nibbles(d1);
                }
                // General 8-byte-aligned write (DMAs): process 64 ninth bytes (512 RDRAM bytes) per chunk, 8 ninth bytes at a time.
                let mut changed = 0u64;
                let mut offset = 0usize;
                let mut buf = [0u8; 64];
                while offset < pairs.len() {
                    let count = (pairs.len() - offset).min(buf.len());
                    let cur = &self.rdram.ninth()[start + offset..start + offset + count];
                    let (mut min_i, mut max_i) = (usize::MAX, 0usize);
                    let mut i = 0usize;
                    while i + 8 <= count {
                        let packed = [
                            pack_pair(&pairs[offset + i]),
                            pack_pair(&pairs[offset + i + 1]),
                            pack_pair(&pairs[offset + i + 2]),
                            pack_pair(&pairs[offset + i + 3]),
                            pack_pair(&pairs[offset + i + 4]),
                            pack_pair(&pairs[offset + i + 5]),
                            pack_pair(&pairs[offset + i + 6]),
                            pack_pair(&pairs[offset + i + 7]),
                        ];
                        let p64 = u64::from_le_bytes(packed);
                        let c64 = u64::from_le_bytes([
                            cur[i],
                            cur[i + 1],
                            cur[i + 2],
                            cur[i + 3],
                            cur[i + 4],
                            cur[i + 5],
                            cur[i + 6],
                            cur[i + 7],
                        ]);
                        let d64 = c64 ^ p64;
                        if d64 != 0 {
                            buf[i..i + 8].copy_from_slice(&packed);
                            changed += diff_nibbles_u64(d64);
                            let first_diff = i + (d64.trailing_zeros() / 8) as usize;
                            let last_diff = i + 8 - (d64.leading_zeros() / 8) as usize;
                            if min_i == usize::MAX {
                                min_i = first_diff;
                            }
                            max_i = last_diff;
                        } else if min_i != usize::MAX {
                            buf[i..i + 8].copy_from_slice(&packed);
                        }
                        i += 8;
                    }
                    while i < count {
                        let b = pack_pair(&pairs[offset + i]);
                        buf[i] = b;
                        let diff = cur[i] ^ b;
                        if diff != 0 {
                            changed += diff_nibbles(diff);
                            if min_i == usize::MAX {
                                min_i = i;
                            }
                            max_i = i + 1;
                        }
                        i += 1;
                    }
                    if min_i != usize::MAX {
                        let lo = (start + offset + min_i) as u32;
                        let hi = (start + offset + max_i) as u32;
                        let dst = self.rdram.write_ninth(lo..hi);
                        dst.copy_from_slice(&buf[min_i..max_i]);
                    }
                    offset += count;
                }
                return changed;
            }
        }
        // Fallback for 4-byte aligned (non-8-byte-aligned) writes.
        let mut changed = 0;
        for (word, bytes) in (first..).step_by(4).zip(piece.as_chunks::<4>().0) {
            let bits = ((bytes[1] & 1) * 0b1100) | ((bytes[3] & 1) * 0b0011);
            if self.ninth(word) != bits {
                changed += 1;
                self.set_ninth(word, bits);
            }
        }
        changed
    }

    fn commands(&mut self, words: &[u64]) -> Result<(), String> {
        self.failed()?;
        let mut left = words;
        // The raster renderer can ask for the bytes that the calls before drew. So a call ends where another image can begin to be read.
        while self.raster.is_some() && !left.is_empty() {
            let (now, later) = left.split_at(until_next_image(left));
            self.with_raster(|raster, memory| raster.commands(now, memory));
            let done = self.rdp.commands(now, &mut self.rdram);
            self.note(done)?;
            left = later;
        }
        if left.is_empty() {
            return Ok(());
        }
        let done = self.rdp.commands(left, &mut self.rdram);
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
        self.raster_started = false;
        let started = self.rdp.start_picture(&ViRegisters(*registers), field, &mut self.rdram);
        self.note(started)
    }

    fn start_picture_scaled(&mut self, registers: &[u32; 14], field: u64) -> Result<(), String> {
        self.failed()?;
        let vi = ViRegisters(*registers);
        let started = self.with_raster(|raster, memory| raster.start_picture(&vi, field, memory));
        self.raster_started = started.is_some();
        if self.raster_started {
            return Ok(());
        }
        let started =
            self.rdp.start_picture_scaled(&ViRegisters(*registers), field, &mut self.rdram);
        self.note(started)
    }

    fn take_picture(&mut self, rgba: &mut Vec<u8>) -> Result<Option<Picture>, String> {
        self.failed()?;
        if std::mem::take(&mut self.raster_started) {
            // After an error there is no picture for one frame
            let taken = self.with_raster(|raster, _| raster.take_picture(rgba));
            return Ok(taken.flatten().map(picture));
        }
        let taken = self.rdp.take_picture(rgba);
        Ok(self.note(taken)?.map(picture))
    }

    fn set_render_scale(&mut self, scale: u32) -> Result<(), String> {
        self.failed()?;
        if self.with_raster(|raster, _| raster.set_scale(scale)).is_none() {
            let done = self.rdp.set_render_scale(scale);
            self.note(done)?;
        }
        self.scale = scale;
        Ok(())
    }

    fn set_raster(&mut self, on: bool) -> Result<(), String> {
        self.failed()?;
        if on == self.raster.is_some() {
            return Ok(());
        }
        if !on {
            self.drop_raster();
            return self.failed();
        }
        let made = Raster::new(self.gpu.uuids().0, self.size).and_then(|mut raster| {
            raster.set_scale(self.scale)?;
            Ok(raster)
        });
        let mut raster = made.map_err(|why| why.message)?;
        let state = self.rdp.save(&mut self.rdram);
        raster.restart(self.note(state)?.tmem());
        self.raster = Some(Box::new(raster));
        #[cfg(any(target_os = "android", target_os = "macos"))]
        self.rdp.stop_pictures();
        self.raster_started = false;
        let exact = self.rdp.set_render_scale(1);
        self.note(exact)?;
        self.share_again();
        Ok(())
    }

    fn raster_stopped(&mut self) -> Option<String> {
        self.raster_stopped.take()
    }

    fn uuids(&self) -> Option<([u8; 16], [u8; 16])> {
        Some(self.gpu.uuids())
    }

    /// **Not an error that stops the console:** a device without what sharing needs only says so, and the front end takes pixels.
    fn share(&mut self, on: bool) -> Result<(), String> {
        self.failed()?;
        #[cfg(unix)]
        {
            let shared = match &mut self.raster {
                Some(raster) => raster.share(on),
                None => self.rdp.share(on),
            };
            match shared {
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
        let vi = ViRegisters(*registers);
        // While the raster renderer is on, only its buffers are the front end's, so every shared picture is its own
        let raster =
            self.with_raster(|raster, memory| raster.shared_picture(&vi, field, memory, follows));
        let shared = match raster {
            Some(shared) => shared,
            None if !self.sharing => return Err("pictures are no longer shared".into()),
            None => {
                let shared = self.rdp.shared_picture(&vi, field, &mut self.rdram, scaled, follows);
                self.note(shared)?
            }
        };
        let n64_rdp::Shared { buffers, picture: shown } = shared;
        let picture = shown.map(|shown| crate::SharedPicture {
            id: shown.id,
            picture: picture(shown.picture),
            stride: shown.stride,
            offset: shown.offset,
        });
        Ok(crate::SharedFrame { buffers, picture })
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn shows_pictures(&self) -> bool {
        match &self.raster {
            Some(raster) => raster.shows_pictures(),
            None => self.rdp.shows_pictures(),
        }
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn show_picture(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::GpuPicture, String> {
        self.failed()?;
        let vi = ViRegisters(*registers);
        let raster =
            self.with_raster(|raster, memory| raster.show_picture(&vi, field, memory, follows));
        let shown = match raster {
            Some(shown) => shown,
            None => {
                let shown = self.rdp.show_picture(&vi, field, &mut self.rdram, scaled, follows);
                self.note(shown)?
            }
        };
        Ok(match shown {
            n64_rdp::Shown::New(_, shape) if shape.width == 0 || shape.height == 0 => {
                crate::GpuPicture::Blank
            }
            n64_rdp::Shown::New(frame, shape) => crate::GpuPicture::New(frame, picture(shape)),
            n64_rdp::Shown::Same => crate::GpuPicture::Same,
            n64_rdp::Shown::Blank => crate::GpuPicture::Blank,
            n64_rdp::Shown::Gone(why) => crate::GpuPicture::Gone(why),
        })
    }

    #[cfg(unix)]
    fn dmabuf_picture(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        scaled: bool,
        follows: bool,
        f: &mut dyn FnMut(crate::DmabufEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        self.failed()?;
        let vi = ViRegisters(*registers);
        let mut tell = |event| match event {
            n64_rdp::DmabufEvent::Wait(id) => f(crate::DmabufEvent::Wait(id)),
            n64_rdp::DmabufEvent::Present(frame) => {
                let mapped =
                    frame.filter(|fr| fr.picture.width > 0 && fr.picture.height > 0).map(|fr| {
                        crate::DmabufPicture {
                            id: fr.id,
                            fd: fr.fd,
                            picture: picture(fr.picture),
                            stride: fr.stride,
                            offset: fr.offset,
                        }
                    });
                f(crate::DmabufEvent::Present(mapped))
            }
        };
        let raster = self.with_raster(|raster, memory| {
            raster.dmabuf_picture(&vi, field, memory, follows, &mut tell)
        });
        if let Some(done) = raster {
            return done;
        }
        let res = self.rdp.dmabuf_picture(&vi, field, &mut self.rdram, scaled, follows, &mut tell);
        self.note(res)?
    }

    fn picture_scaled(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, String> {
        self.failed()?;
        let vi = ViRegisters(*registers);
        let raster = self.with_raster(|raster, memory| {
            raster.start_picture(&vi, field, memory)?;
            raster.take_picture(rgba)
        });
        if let Some(made) = raster.flatten() {
            return Ok(picture(made));
        }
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

/// How many of these words, which are whole commands, come before the next change of the color image, or are up to and with a full sync.
/// It is at least the first command.
fn until_next_image(words: &[u64]) -> usize {
    const FULL_SYNC: u64 = 0x29;
    const COLOR_IMAGE: u64 = 0x3F;
    let mut at = 0;
    while let Some(&first) = words.get(at) {
        let command = first >> 56 & 0x3F;
        if command == COLOR_IMAGE && at > 0 {
            return at;
        }
        at += n64_rdp::length(first);
        if command == FULL_SYNC {
            break;
        }
    }
    at.min(words.len())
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

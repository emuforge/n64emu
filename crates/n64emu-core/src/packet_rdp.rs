//! Zero-import `"N64R"` command-packet RDP behind [`parts::Rdp`](crate::parts::Rdp), used on
//! `wasm32` hosts where WebGPU / WebGL2 execute the RDP command stream at 1x..4x resolution.

use std::ops::Range;

use forge_state::StateIo;
use n64_rdp_packet::{PacketRdp as Inner, PacketRdpState};

use crate::{
    Graphics, Parity, Picture,
    joined::MadeRdp,
    parts::{self, Kept},
};

/// A graphics device descriptor (stubbed on `wasm32`, where the browser owns WebGPU / WebGL2).
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphicsDevice {
    /// Device name.
    pub name: String,
    /// True if CPU software device.
    pub cpu: bool,
    /// Vulkan device type (`0` = other, `1` = integrated, `2` = discrete, `3` = virtual, `4` = CPU).
    pub kind: i32,
}

/// Lists graphics devices (`Ok(Vec::new())` on `wasm32` where the browser selects WebGPU / WebGL2).
#[cfg(target_arch = "wasm32")]
pub fn graphics_devices() -> Result<Vec<GraphicsDevice>, String> {
    Ok(Vec::new())
}

/// Wrapper around [`n64_rdp_packet::PacketRdp`] implementing `n64emu-core`'s [`parts::Rdp`] trait.
#[derive(Debug)]
pub(crate) struct PacketRdp {
    inner: Inner,
}

impl PacketRdp {
    pub(crate) fn new(size: u32) -> Self {
        Self { inner: Inner::new(size) }
    }
}

impl MadeRdp for PacketRdp {
    fn make(_graphics: &Graphics, size: u32) -> Result<Self, String> {
        Ok(Self::new(size))
    }
}

impl Kept for PacketRdp {
    type Read = PacketRdpState;

    fn save(&mut self, io: &mut StateIo) {
        self.inner.save_state(io);
    }

    fn read_state(&self, io: &mut StateIo) -> Self::Read {
        self.inner.read_state(io)
    }

    fn replace(&mut self, read: Self::Read) -> Result<(), String> {
        self.inner.replace_state(read);
        Ok(())
    }
}

impl parts::Rdp for PacketRdp {
    fn length(first: u64) -> usize {
        n64_rdp_packet::command_length(first)
    }

    fn bytes(&mut self) -> &[u8] {
        self.inner.bytes()
    }

    fn write(&mut self, range: Range<u32>) -> &mut [u8] {
        self.inner.write(range)
    }

    fn ninth(&mut self, address: u32) -> u8 {
        self.inner.ninth(address)
    }

    fn set_ninth(&mut self, address: u32, bits: u8) {
        self.inner.set_ninth(address, bits);
    }

    fn commands(&mut self, words: &[u64]) -> Result<(), String> {
        self.inner.commands(words);
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn pending(&self) -> &[Range<u32>] {
        &[]
    }

    fn pending_writes(&self) -> &[Range<u32>] {
        &[]
    }

    fn picture(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, String> {
        let vi = self.inner.scanout_rdram_rgba(registers, rgba);
        if vi.blank {
            return Ok(Picture::default());
        }
        let field_parity =
            vi.interlaced.then_some(if field & 1 == 0 { Parity::Even } else { Parity::Odd });
        Ok(Picture {
            width: vi.width,
            height: vi.height,
            field: field_parity,
            whole: [vi.width, vi.height],
            at: [0, 0],
        })
    }

    fn set_render_scale(&mut self, scale: u32) -> Result<(), String> {
        if matches!(scale, 1 | 2 | 4 | 8) {
            self.inner.set_render_scale(scale);
            Ok(())
        } else {
            Err(format!("unsupported render scale {scale}"))
        }
    }

    fn set_raster(&mut self, _on: bool) -> Result<(), String> {
        // PacketRdp always emits hardware-accelerated N64R packets to WebGPU / WebGL2.
        Ok(())
    }

    fn gpu_packet_size(&self, registers: &[u32; 14]) -> Option<(u32, u32)> {
        Some(self.inner.packet_output_size(registers))
    }

    fn write_gpu_packet(&mut self, registers: &[u32; 14], out: &mut Vec<u8>) -> Option<(u32, u32)> {
        Some(self.inner.write_packet(registers, out))
    }

    fn set_fxaa(&mut self, on: bool) {
        self.inner.set_fxaa(on);
    }

    fn apply_gpu_feedback(&mut self, format: [u8; 4], data: &[u8]) {
        if format == n64_rdp_packet::N64F_FORMAT {
            self.inner.apply_fb_writeback(data);
        }
    }
}

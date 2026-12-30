//! The RDP's commands and state, up to draws into framebuffers.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `gbi/rt64_gbi_rdp.cpp` (its low-level path), `hle/rt64_rdp.cpp`, `hle/rt64_state.cpp` and
//! `hle/rt64_framebuffer_pair.cpp`.

use std::collections::HashMap;

use crate::framebuffers::Framebuffers;
use crate::memory::Memory;
use crate::modes::{self, Combine, Cycle, FMT_DEPTH, Flags, Modes, SIZ_4, SIZ_16, TILE_CLAMP};
use crate::rect::Rect;
use crate::tmem::{self, Hash, Load, LoadKind, TMEM_WORDS, TextureImage, Tile, Tmem};
use crate::workload::{
    Call, CallTile, ColorImage, Decode, DrawState, GpuTile, Op, Pair, Reinterpret, Texture, Vertex,
    Workload,
};
use crate::{Error, triangle};

/// The scissor before a command sets it.
const NO_SCISSOR: Rect = Rect { ulx: 0, uly: 0, lrx: 8192, lry: 8192 };

/// A tile that can be sampled without end in one direction.
const ENDLESS: u32 = 0xFFFF;

#[derive(Debug)]
pub(crate) struct Rdp {
    state: DrawState,
    tiles: [Tile; 8],
    texture: TextureImage,
    color: ColorImage,
    depth: u32,
    /// Another pair of images starts with the next draw.
    images_changed: bool,
    /// The tiles of the next call are not those of the last one.
    tiles_changed: bool,
    /// The tile and the levels that the last primitive named.
    primitive_tile: (u32, u32),
    tmem: Tmem,
    /// The workload's last copy of TMEM is still like it.
    tmem_kept: bool,
    pair: Option<Pair>,
    /// Copies for the next pair that is submitted.
    ops: Vec<Op>,
    pub framebuffers: Framebuffers,
    pub workload: Workload,
}

fn field(w: u64, shift: u32, bits: u32) -> u32 {
    ((w >> shift) & ((1 << bits) - 1)) as u32
}

fn color(w: u64) -> [f32; 4] {
    [24, 16, 8, 0].map(|s| field(w, s, 8) as f32 / 255.0)
}

/// How a tile's shift scales a coordinate.
fn shift_scale(shift: u8) -> f32 {
    if shift <= 10 { 1.0 / (1u32 << shift) as f32 } else { (1u32 << (16 - shift)) as f32 }
}

impl Rdp {
    pub fn new() -> Self {
        Rdp {
            state: DrawState { scissor: NO_SCISSOR, ..DrawState::default() },
            tiles: [Tile::default(); 8],
            texture: TextureImage::default(),
            color: ColorImage { width: 1, ..ColorImage::default() },
            depth: 0,
            images_changed: true,
            tiles_changed: true,
            primitive_tile: (0, 0),
            tmem: Tmem::default(),
            tmem_kept: false,
            pair: None,
            ops: Vec::new(),
            framebuffers: Framebuffers::default(),
            workload: Workload::default(),
        }
    }

    /// Forgets everything but these bytes of TMEM.
    pub fn restart(&mut self, tmem: &[u8]) {
        let mut framebuffers = std::mem::take(&mut self.framebuffers);
        framebuffers.clear();
        *self = Rdp { framebuffers, ..Rdp::new() };
        self.tmem.set(tmem);
    }

    /// Runs one whole command. `true`: it was the one that ends a frame.
    pub fn command(&mut self, words: &[u64], memory: &mut Memory) -> bool {
        let Some(&w) = words.first() else { return false };
        match field(w, 56, 6) {
            0x08..=0x0F => {
                if let Some(t) = triangle::decode(words, self.state.modes.perspective()) {
                    self.triangle(&t);
                }
            }
            0x24 | 0x25 => {
                if let Some(&w2) = words.get(1) {
                    self.texture_rectangle(w, w2);
                }
            }
            0x29 => return true,
            0x2A => {
                let c = &mut self.state.colors;
                c.key_center[1] = field(w, 24, 8) as f32 / 255.0;
                c.key_scale[1] = field(w, 16, 8) as f32 / 255.0;
                c.key_center[2] = field(w, 8, 8) as f32 / 255.0;
                c.key_scale[2] = field(w, 0, 8) as f32 / 255.0;
            }
            0x2B => {
                self.state.colors.key_center[0] = field(w, 8, 8) as f32 / 255.0;
                self.state.colors.key_scale[0] = field(w, 0, 8) as f32 / 255.0;
            }
            0x2C => {
                self.state.colors.k4 = field(w, 9, 9) as f32 / 255.0;
                self.state.colors.k5 = field(w, 0, 9) as f32 / 255.0;
            }
            0x2D => {
                let [ulx, uly, lrx, lry] = [44, 32, 12, 0].map(|s| field(w, s, 12) as i32);
                self.state.scissor = Rect::new(ulx, uly, lrx, lry);
            }
            0x2E => {
                self.state.colors.prim_depth =
                    [field(w, 16, 15) as f32 / 32767.0, field(w, 0, 16) as f32 / 65535.0];
            }
            0x2F => {
                let modes = Modes { low: w as u32, high: field(w, 32, 24) };
                // The palette's kind is a part of what a tile is.
                self.tiles_changed |= modes != self.state.modes;
                self.state.modes = modes;
            }
            0x30 => self.load(LoadKind::Palette, w, memory),
            0x32 => {
                let i = field(w, 24, 3) as usize;
                let tile = with_size(self.tiles[i], w);
                self.set_tile(i, tile);
            }
            0x33 => self.load(LoadKind::Block, w, memory),
            0x34 => self.load(LoadKind::Tile, w, memory),
            0x35 => {
                let i = field(w, 24, 3) as usize;
                let tile = Tile {
                    fmt: field(w, 53, 3) as u8,
                    siz: field(w, 51, 2) as u8,
                    line: field(w, 41, 9),
                    tmem: field(w, 32, 9),
                    palette: field(w, 20, 4) as u8,
                    cmt: field(w, 18, 2) as u8,
                    maskt: field(w, 14, 4) as u8,
                    shiftt: field(w, 10, 4) as u8,
                    cms: field(w, 8, 2) as u8,
                    masks: field(w, 4, 4) as u8,
                    shifts: field(w, 0, 4) as u8,
                    ..self.tiles[i]
                };
                self.set_tile(i, tile);
            }
            0x36 => self.fill_rectangle(w),
            0x37 => self.state.fill = w as u32,
            0x38 => self.state.colors.fog = color(w),
            0x39 => self.state.colors.blend = color(w),
            0x3A => {
                self.state.colors.prim = color(w);
                self.state.colors.prim_lod =
                    [field(w, 32, 8) as f32 / 256.0, field(w, 40, 5) as f32 / 32.0];
            }
            0x3B => self.state.colors.env = color(w),
            0x3C => {
                let combine = Combine { low: field(w, 32, 24), high: w as u32 };
                self.tiles_changed |= combine != self.state.combine;
                self.state.combine = combine;
            }
            0x3D => {
                self.texture = TextureImage {
                    siz: field(w, 51, 2) as u8,
                    width: field(w, 32, 10) + 1,
                    address: field(w, 0, 24),
                };
            }
            0x3E => {
                let address = field(w, 0, 24);
                self.images_changed |= address != self.depth;
                self.depth = address;
            }
            0x3F => {
                let color = ColorImage {
                    fmt: field(w, 53, 3) as u8,
                    siz: field(w, 51, 2) as u8,
                    width: field(w, 32, 10) + 1,
                    address: field(w, 0, 24),
                };
                self.images_changed |= color != self.color;
                self.color = color;
            }
            _ => {}
        }
        false
    }

    fn set_tile(&mut self, i: usize, tile: Tile) {
        self.tiles_changed |= tile != self.tiles[i];
        self.tiles[i] = tile;
    }

    fn load(&mut self, kind: LoadKind, w: u64, memory: &mut Memory) {
        let i = field(w, 24, 3) as usize;
        self.tiles[i] = with_size(self.tiles[i], w);
        self.tiles_changed = true;
        let tile = self.tiles[i];
        let Some(load) = Load::new(kind, &tile, &self.texture) else { return };
        let range = (load.start, load.end());
        // What the open pair drew has to be there before a copy is made of it.
        if self.pair.as_ref().is_some_and(|p| drew(p, range)) {
            self.submit_pair();
            self.images_changed = true;
        }
        let (start, words, mask) = load.tmem_range();
        self.framebuffers.discard_regions(start, words, mask);
        if kind != LoadKind::Palette {
            let shape =
                if kind == LoadKind::Tile { (tile.line_width(), load.rows) } else { (0, 0) };
            let made =
                self.framebuffers.loaded(range, (start, words, mask), shape, load.rgba32, true);
            if let Some((id, tile)) = made {
                self.ops.push(Op::Copy { id, tile });
            }
        }
        let stale = memory.is_stale(range.0, range.1);
        let bytes = memory.now(range.0, range.1);
        self.tmem.load(&load, bytes, stale);
        self.tmem_kept = false;
    }

    /// Finds the next draw's tiles, if they are not the last call's.
    fn check_tiles(&mut self) {
        if !self.tiles_changed {
            return;
        }
        self.tiles_changed = false;
        let state = &mut self.state;
        let (first, levels) = self.primitive_tile;
        state.tile_count = if state.modes.cycle() == Cycle::Fill {
            0
        } else if state.modes.lod() {
            levels
        } else if state.combine.uses_texel(state.modes, 1, false) {
            2
        } else {
            u32::from(state.combine.uses_texel(state.modes, 0, false))
        };
        state.first_tile = self.workload.tiles.len() as u32;
        if state.tile_count == 0 {
            state.first_tile = 0;
            return;
        }
        if !self.tmem_kept {
            self.workload.tmem.push(self.tmem.clone());
            self.tmem_kept = true;
        }
        let copy = self.workload.tmem.len() as u32 - 1;
        for t in 0..self.state.tile_count {
            let tile = self.tiles[((first + t) & 7) as usize];
            let tile = self.call_tile(tile, copy);
            self.workload.tiles.push(tile);
        }
    }

    fn call_tile(&self, tile: Tile, copy: u32) -> CallTile {
        let tlut = self.state.modes.tlut();
        let axis = |mode: u8, mask: u8, ul: u32, lr: u32| {
            let clamped = if mask == 0 || mode & TILE_CLAMP != 0 {
                ((lr as i32 - ul as i32 + 4) / 4).max(1) as u32
            } else {
                ENDLESS
            };
            let masked = if mask > 0 { 1 << mask } else { ENDLESS };
            clamped.min(masked)
        };
        let sample = [
            axis(tile.cms, tile.masks, tile.uls, tile.lrs),
            axis(tile.cmt, tile.maskt, tile.ult, tile.lrt),
        ];
        // The GPU's sampler clamps at the image's edge, so the clamp has to be where the mask ends.
        let aligned = |mode: u8, mask: u8, ul: u32, lr: u32| {
            mask == 0 || mode & TILE_CLAMP == 0 || ((lr + 4) / 4).wrapping_sub(ul / 4) == 1 << mask
        };
        let native = aligned(tile.cms, tile.masks, tile.uls, tile.lrs)
            && aligned(tile.cmt, tile.maskt, tile.ult, tile.lrt);
        let clamp = |mode: u8, mask: u8| mode | if mask == 0 { TILE_CLAMP } else { 0 };
        let size = |mask: u8| if mask > 0 { 1 << mask } else { 0 };

        let half = tile.rgba32() || tlut != 0;
        let limit = if tile.rgba32() { TMEM_WORDS / 2 } else { TMEM_WORDS };
        let start = if half { tile.tmem & (TMEM_WORDS / 2 - 1) } else { tile.tmem };
        let row = (sample[0] << tile.siz.min(SIZ_16)) >> 1;
        let bytes = (tile.line << 3).saturating_mul(sample[1] - 1).saturating_add(row);
        let end = start.saturating_add(bytes >> 3);
        let words = if end > limit { (0, limit) } else { (start, end) };

        let copy_match = if tile.line == 0 {
            None
        } else if end > limit {
            // More than TMEM has, so where the texels end is known only from what calls read.
            let row = (start, (start + tile.line).min(limit));
            self.framebuffers.find_copy_at(row, tile.line_width(), tile.siz, tile.fmt)
        } else {
            self.framebuffers.find_copy(words, tile.line_width(), tile.siz, tile.fmt)
        };
        let native = native && copy_match.is_none();
        let gpu = GpuTile {
            fmt: u32::from(tile.fmt),
            siz: u32::from(tile.siz),
            stride: tile.line << 3,
            address: tile.tmem << 3,
            palette: u32::from(tile.palette),
            masks: size(tile.masks),
            maskt: size(tile.maskt),
            cms: clamp(tile.cms, tile.masks),
            cmt: clamp(tile.cmt, tile.maskt),
            sampler: if native {
                modes::native_sampler(clamp(tile.cms, tile.masks), clamp(tile.cmt, tile.maskt))
            } else {
                0
            },
            shift: [shift_scale(tile.shifts), shift_scale(tile.shiftt)],
            upper_left: [tile.uls as f32, tile.ult as f32],
            lower_right: [tile.lrs as f32, tile.lrt as f32],
        };
        CallTile {
            tile,
            tlut,
            sample,
            raw: tmem::needs_raw(&tile, sample[0], sample[1], tlut),
            copy: copy_match,
            tmem: copy,
            words,
            min: [i32::MAX; 2],
            max: [i32::MIN; 2],
            gpu,
            texture: Texture::Blank,
            resolved: false,
        }
    }

    fn set_primitive_tile(&mut self, tile: u32, levels: u32) {
        self.tiles_changed |= self.primitive_tile != (tile, levels);
        self.primitive_tile = (tile, levels);
    }

    /// The pair that the next draw goes into.
    fn open_pair(&mut self) -> &mut Pair {
        if self.images_changed || self.pair.is_none() {
            self.submit_pair();
            self.images_changed = false;
        }
        let (color, depth) = (self.color, self.depth);
        self.pair.get_or_insert_with(|| Pair { color, depth, fill_only: true, ..Pair::default() })
    }

    fn add_call(&mut self, rect: Option<(Rect, i32, i32)>, vertices: &[Vertex], drawn: Rect) {
        let state = self.state;
        let first_vertex = self.workload.vertices.len() as u32;
        self.workload.vertices.extend_from_slice(vertices);
        let pair = self.open_pair();
        pair.scissor.merge(state.scissor);
        let inside = state.scissor.intersection(drawn);
        if !inside.is_null() {
            pair.color_rect.merge(inside);
            if state.modes.depth_update() {
                pair.depth_rect.merge(inside);
            }
        }
        if rect.is_none()
            && let Some(last) = pair.calls.last_mut()
            && last.rect.is_none()
            && last.state == state
        {
            last.vertices += vertices.len() as u32;
            return;
        }
        pair.calls.push(Call {
            state,
            rect,
            first_vertex,
            vertices: vertices.len() as u32,
            flags: Flags::default(),
        });
        pair.depth_read |= state.modes.depth_compare();
        pair.depth_write |= state.modes.depth_update();
        pair.fill_only &= rect.is_some() && state.modes.cycle() == Cycle::Fill;
        pair.dither[state.modes.rgb_dither()] += 1;
    }

    fn triangle(&mut self, t: &triangle::Triangle) {
        self.set_primitive_tile(t.tile, t.levels);
        self.check_tiles();
        let mut drawn = Rect::default();
        for v in t.vertices() {
            let [x, y, ..] = v.position;
            drawn.merge(Rect {
                ulx: (x * 4.0) as i32,
                uly: (y * 4.0) as i32,
                lrx: (x.ceil() * 4.0) as i32,
                lry: (y.ceil() * 4.0) as i32,
            });
        }
        // Where triangles read a texture is not followed.
        for tile in self.call_tiles() {
            tile.min = [i32::MIN; 2];
            tile.max = [i32::MAX; 2];
        }
        self.add_call(None, t.vertices(), drawn);
    }

    fn call_tiles(&mut self) -> &mut [CallTile] {
        let first = self.state.first_tile as usize;
        &mut self.workload.tiles[first..first + self.state.tile_count as usize]
    }

    fn fill_rectangle(&mut self, w: u64) {
        let [mut lrx, mut lry, ulx, uly] = [44, 32, 12, 0].map(|s| field(w, s, 12) as i32);
        if lrx < ulx || lry < uly {
            return;
        }
        if matches!(self.state.modes.cycle(), Cycle::Copy | Cycle::Fill) {
            lrx |= 3;
            lry |= 3;
        }
        self.rectangle(Rect::new(ulx, uly, lrx, lry), [0; 4], false);
    }

    fn texture_rectangle(&mut self, w: u64, w2: u64) {
        let flip = field(w, 56, 6) == 0x25;
        let [mut lrx, mut lry, ulx, uly] = [44, 32, 12, 0].map(|s| field(w, s, 12) as i32);
        let [s, t, mut dsdx, dtdy] = [48, 32, 16, 0].map(|s| i32::from((w2 >> s) as i16));
        self.set_primitive_tile(field(w, 24, 3), 1);
        if self.state.modes.cycle() == Cycle::Copy {
            // It steps four pixels at a time, and has the last pixel too.
            dsdx >>= 2;
            lrx |= 3;
            lry |= 3;
        }
        self.rectangle(Rect::new(ulx, uly, lrx, lry), [s, t, dsdx, dtdy], flip);
    }

    /// `texture`: the coordinate at the upper left corner, and its steps.
    fn rectangle(&mut self, mut rect: Rect, texture: [i32; 4], flip: bool) {
        if matches!(self.state.modes.cycle(), Cycle::Copy | Cycle::Fill) {
            rect.ulx &= !3;
            rect.uly &= !3;
        }
        // Many games draw rectangles that end one pixel before the scissor does.
        let scissor = self.state.scissor;
        if !scissor.is_null() {
            if (scissor.lrx - rect.lrx).abs() <= 4 && rect.ulx < scissor.lrx {
                rect.lrx = scissor.lrx;
            }
            if (scissor.lry - rect.lry).abs() <= 4 && rect.uly < scissor.lry {
                rect.lry = scissor.lry;
            }
        }
        if rect.is_empty() {
            return;
        }
        self.check_tiles();

        let [s, t, dsdx, dtdy] = texture;
        // A row that starts inside of a pixel.
        let part = if rect.uly & 3 != 0 { (dtdy >> 5) as f32 / 32.0 } else { 0.0 };
        // The coordinate after these many pixels across and down.
        let at = |across: i32, down: i32| {
            let (along_s, along_t) = if flip { (down, across) } else { (across, down) };
            let u = ((s << 7) + dsdx * (along_s << 2)) >> 7;
            let v = ((t << 7) + dtdy * (along_t << 2)) >> 7;
            [u as f32 / 32.0, v as f32 / 32.0 + part]
        };
        let (width, height) = (rect.width(), rect.height());
        let corner = |x: f32, y: f32, texel: [f32; 2]| Vertex {
            position: [x, y, 0.0, 1.0],
            texel,
            color: [0.0; 4],
        };
        let upper_left = corner(-1.0, 1.0, at(0, 0));
        let upper_right = corner(1.0, 1.0, at(width, 0));
        let lower_left = corner(-1.0, -1.0, at(0, height));
        let lower_right = corner(1.0, -1.0, at(width, height));
        let vertices = [upper_left, upper_right, lower_left, lower_right, upper_right, lower_left];

        // The part of the texture that can be seen.
        let seen = if scissor.is_null() { rect } else { scissor.intersection(rect) };
        if !seen.is_null() {
            let (left, top) = (rect.left(true), rect.top(true));
            let ends = [
                at(seen.left(true) - left, seen.top(true) - top),
                at(seen.right(true) - left, seen.bottom(true) - top),
            ];
            for tile in self.call_tiles() {
                for end in ends {
                    for (i, v) in end.into_iter().enumerate() {
                        tile.min[i] = tile.min[i].min(v as i32);
                        tile.max[i] = tile.max[i].max(v.ceil() as i32);
                    }
                }
            }
        }
        // A bilerp texture rectangle drawing a single non-repeating tile strip (such as Mario
        // Kart 64's scaled map previews, 4 px tall with dtdy=2.0 on an 8-texel wrapped tile)
        // stays within `[0, mask - 1]` at 1x, but upscaled bottom/right subpixels cross into
        // `[mask - 1, mask)` and bilerp-wrap the last texel with row 0. Clamp any axis that does
        // not repeat at 1x so upscaled 2x/4x strips stay seamless while 1x stays identical.
        if matches!(self.state.modes.cycle(), Cycle::One | Cycle::Two) && (dsdx != 0 || dtdy != 0) {
            let (span_s, span_t) = if flip { (height, width) } else { (width, height) };
            let s0_f = s as f32 / 32.0;
            let t0_f = t as f32 / 32.0 + part;
            let ds_f = dsdx as f32 / 1024.0;
            let dt_f = dtdy as f32 / 1024.0;
            for ct in self.call_tiles() {
                let tile = ct.tile;
                let mut changed = false;
                let clamp_axis = |cm: &mut u8,
                                  raw_cm: u8,
                                  mask: u8,
                                  shift: u8,
                                  ul: u32,
                                  lr_f: &mut f32,
                                  c0: f32,
                                  dc: f32,
                                  span: i32|
                 -> bool {
                    if raw_cm == 0 && mask > 0 && shift == 0 && span >= 1 {
                        let size = (1u32 << mask.min(10)) as f32;
                        let ul_f = ul as f32 / 4.0;
                        let span_f = span as f32;
                        let c_end_1x = c0 + (span_f - 1.0) * dc;
                        let c_min = c0.min(c_end_1x) - ul_f;
                        let c_max = c0.max(c_end_1x) - ul_f;
                        if c_min >= -1e-3
                            && c_max <= size - 1.0 + 1e-3
                            && span_f * dc.abs() <= size + 1e-3
                        {
                            *cm |= TILE_CLAMP;
                            let max_lr = (ul + ((1u32 << mask.min(10)) - 1) * 4) as f32;
                            *lr_f = lr_f.min(max_lr);
                            return true;
                        }
                    }
                    false
                };
                if clamp_axis(
                    &mut ct.gpu.cms,
                    tile.cms,
                    tile.masks,
                    tile.shifts,
                    tile.uls,
                    &mut ct.gpu.lower_right[0],
                    s0_f,
                    ds_f,
                    span_s,
                ) {
                    changed = true;
                }
                if clamp_axis(
                    &mut ct.gpu.cmt,
                    tile.cmt,
                    tile.maskt,
                    tile.shiftt,
                    tile.ult,
                    &mut ct.gpu.lower_right[1],
                    t0_f,
                    dt_f,
                    span_t,
                ) {
                    changed = true;
                }
                if changed && ct.gpu.sampler != 0 {
                    ct.gpu.sampler = modes::native_sampler(ct.gpu.cms, ct.gpu.cmt);
                }
            }
        }
        self.add_call(Some((rect, dsdx, dtdy)), &vertices, rect);
    }

    fn submit_pair(&mut self) {
        let Some(mut pair) = self.pair.take() else { return };
        pair.ops = std::mem::take(&mut self.ops);
        if !pair.color_rect.is_empty() {
            let height = pair.color_rect.bottom(true).max(1) as u32;
            let width = pair.color.width;
            let written = |rect: &Rect| {
                if height > 1 { width } else { width.min(rect.right(true).max(0) as u32) }
            };
            let time = self.framebuffers.next_timestamp();
            let fb = self.framebuffers.get(pair.color.address, pair.color.siz, width, height);
            pair.color_changed = fb.take_changed();
            pair.color_height = fb.height;
            let bytes = fb.row_bytes(written(&pair.color_rect)) * fb.height;
            if pair.depth_read || pair.depth_write {
                let fb = self.framebuffers.get(pair.depth, SIZ_16, width, height);
                pair.depth_changed = fb.take_changed();
                pair.depth_height = fb.height;
                if let Some(last) = self.workload.pairs.last_mut()
                    && last.fill_only
                    && !last.calls.is_empty()
                    && last.color.address == pair.depth
                    && last.color.siz == SIZ_16
                    && last.color.width == width
                {
                    last.clear_depth_only = true;
                }
            }
            let (color, dither) = (pair.color, pair.dither);
            self.framebuffers.drawn(color.address, bytes, color.fmt, time, dither);
            if pair.depth_write && !pair.depth_rect.is_null() {
                let bytes = (written(&pair.depth_rect) * 2) * pair.depth_height;
                self.framebuffers.drawn(pair.depth, bytes, FMT_DEPTH, time, [0; 4]);
            }
        }
        self.workload.pairs.push(pair);
    }

    /// Ends the workload: every pair is submitted, and every call and tile knows its textures. RDRAM's bytes that TMEM still lacks are taken
    /// from the exact RDP, where a tile needs them.
    pub fn finish(&mut self, memory: &mut Memory) -> Result<(), Error> {
        self.submit_pair();
        if !self.ops.is_empty() {
            // Copies that no pair is there for.
            let ops = std::mem::take(&mut self.ops);
            self.workload.pairs.push(Pair { ops, ..Pair::default() });
        }
        for pair in &self.workload.pairs {
            for (start, end) in drawn_ranges(pair) {
                memory.drawn.add(start, end);
            }
        }
        let mut pairs = std::mem::take(&mut self.workload.pairs);
        let mut known = HashMap::new();
        let result = self.resolve(&mut pairs, &mut known, memory);
        self.workload.pairs = pairs;
        result
    }

    fn resolve(
        &mut self,
        pairs: &mut [Pair],
        known: &mut HashMap<Reinterpret, u32>,
        memory: &mut Memory,
    ) -> Result<(), Error> {
        for pair in pairs {
            for call in &mut pair.calls {
                let first = call.state.first_tile as usize;
                for t in first..first + call.state.tile_count as usize {
                    if !self.workload.tiles[t].resolved {
                        let step = call.rect.map_or(0, |r| r.1);
                        let op = self.resolve_tile(t, step, known, memory)?;
                        pair.ops.extend(op);
                    }
                }
                call.flags = Flags {
                    alpha_bit: call.state.modes.cycle() == Cycle::Copy && pair.color.siz == SIZ_16,
                    ..flags(call, &self.workload.tiles)
                };
            }
        }
        Ok(())
    }

    /// Decides where a tile's texels come from. `step` is the rectangle's step in S, or 0.
    fn resolve_tile(
        &mut self,
        t: usize,
        step: i32,
        known: &mut HashMap<Reinterpret, u32>,
        memory: &mut Memory,
    ) -> Result<Option<Op>, Error> {
        let workload = &mut self.workload;
        let call_tile = &mut workload.tiles[t];
        call_tile.resolved = true;
        let tile = call_tile.tile;
        if tile.line == 0 {
            return Ok(None);
        }
        if call_tile.copy.is_some() || call_tile.raw {
            let max = [
                last_texel(call_tile, 0, tile.cms, tile.masks, tile.shifts, tile.uls, tile.lrs),
                last_texel(call_tile, 1, tile.cmt, tile.maskt, tile.shiftt, tile.ult, tile.lrt),
            ];
            // A copy has to have every texel that is read.
            if call_tile.copy.is_some_and(|c| max[0] > c.width || max[1] > c.height) {
                call_tile.copy = None;
            }
            if call_tile.raw && call_tile.sample.iter().any(|&s| s > 0x1000) {
                // One more than the last texel, for filters that read the next one.
                let shorter =
                    |axis: usize| max[axis].saturating_add(1).clamp(1, call_tile.sample[axis]);
                let sample = [shorter(0), shorter(1)];
                if !tmem::needs_raw(&tile, sample[0], sample[1], call_tile.tlut) {
                    call_tile.sample = sample;
                    call_tile.raw = false;
                    // The image is no longer as large as the mask, so the GPU's sampler would repeat it too soon.
                    call_tile.gpu.sampler = 0;
                }
            }
        }
        let tlut = call_tile.tlut;
        let palette = if tlut == 0 {
            0..0
        } else if tile.siz == SIZ_4 {
            let start = TMEM_WORDS / 2 + u32::from(tile.palette) * 16;
            start..start + 16
        } else {
            TMEM_WORDS / 2..TMEM_WORDS
        };
        let copy_index = call_tile.tmem;
        let snapshot = &mut workload.tmem[copy_index as usize];

        if let Some(copy) = call_tile.copy {
            call_tile.raw = false;
            call_tile.gpu.sampler = 0;
            let texture = |id, reinterpreted| Texture::Copy {
                id,
                width: copy.width,
                height: copy.height,
                reinterpreted,
            };
            if !copy.reinterpret && tlut == 0 {
                call_tile.texture = texture(copy.id, false);
                return Ok(None);
            }
            settle(snapshot, &mut self.tmem, palette.clone(), memory)?;
            let mut how = Reinterpret {
                source: copy.id,
                source_siz: copy.siz,
                source_fmt: copy.fmt,
                siz: tile.siz,
                fmt: tile.fmt,
                scale_s: true,
                shift: 0,
                mask: u32::MAX,
                tlut,
                palette: 0,
            };
            // A rectangle that takes each second or fourth texel reads one part of each pixel of the framebuffer, and the tile's corner says
            // which. At a larger scale it still has to be that part.
            let multiple = (step >> 10) as u32;
            if copy.siz > tile.siz
                && step > 0
                && step & 0x3FF == 0
                && multiple > 1
                && multiple.is_power_of_two()
                && tile.uls & 3 == 0
            {
                how.mask = !(multiple - 1);
                how.shift = (tile.uls >> 2) % multiple;
                how.scale_s = tile.uls >> 2 > 1 << (copy.siz - tile.siz);
            }
            if tlut != 0 {
                let mut hash = Hash::new();
                hash.bytes(&snapshot.bytes[palette.start as usize * 8..palette.end as usize * 8]);
                how.palette = hash.value();
            }
            if let Some(&id) = known.get(&how) {
                call_tile.texture = texture(id, true);
                return Ok(None);
            }
            let id = self.framebuffers.new_copy(copy.width, copy.height);
            known.insert(how, id);
            call_tile.texture = texture(id, true);
            return Ok(Some(Op::Reinterpret { id, how, tmem: copy_index }));
        }

        let (start, end) = call_tile.words;
        let words = if call_tile.raw { 0..TMEM_WORDS } else { start..(end + 1).min(TMEM_WORDS) };
        settle(snapshot, &mut self.tmem, words.clone(), memory)?;
        settle(snapshot, &mut self.tmem, palette, memory)?;
        if tile.rgba32() && !call_tile.raw {
            let half = TMEM_WORDS / 2;
            settle(snapshot, &mut self.tmem, words.start + half..words.end + half, memory)?;
        }
        call_tile.texture = if call_tile.raw {
            Texture::Raw(copy_index)
        } else {
            let [width, height] = call_tile.sample;
            Texture::Image(Decode {
                hash: tmem::hash_tile(&snapshot.bytes, &tile, width, height, tlut),
                tmem: copy_index,
                width,
                height,
                fmt: tile.fmt,
                siz: tile.siz,
                address: tile.tmem << 3,
                stride: tile.line << 3,
                tlut,
                palette: u32::from(tile.palette),
            })
        };
        Ok(None)
    }

    /// The workload was drawn, and the next one starts empty.
    pub fn next_workload(&mut self) {
        self.workload.clear();
        self.tmem_kept = false;
        self.tiles_changed = true;
        self.framebuffers.end_workload();
    }
}

/// Runs the loads again that these words of TMEM wait for, now with the exact RDP's bytes.
fn settle(
    snapshot: &mut Tmem,
    current: &mut Tmem,
    words: std::ops::Range<u32>,
    memory: &mut Memory,
) -> Result<(), Error> {
    for (id, load) in snapshot.stale(words) {
        let bytes = memory.read(load.start, load.end())?;
        snapshot.settle(id, &load, bytes);
        current.settle(id, &load, bytes);
    }
    Ok(())
}

fn with_size(tile: Tile, w: u64) -> Tile {
    Tile {
        uls: field(w, 44, 12),
        ult: field(w, 32, 12),
        lrs: field(w, 12, 12),
        lrt: field(w, 0, 12),
        ..tile
    }
}

/// How many texels from the tile's corner on calls can read in one direction.
fn last_texel(t: &CallTile, axis: usize, mode: u8, mask: u8, shift: u8, ul: u32, lr: u32) -> u32 {
    let (min, max) = (t.min[axis], t.max[axis]);
    let scroll = i64::from(ul >> 2);
    let scale = f64::from(shift_scale(shift));
    let (mut min, mut max) = if min > max || min == i32::MIN {
        (i64::from(i32::MIN), i64::from(i32::MAX))
    } else {
        ((f64::from(min) * scale) as i64 - scroll, (f64::from(max) * scale).ceil() as i64 - scroll)
    };
    if mask == 0 || mode & TILE_CLAMP != 0 {
        min = min.max(0);
        max = max.min((i64::from(lr) - i64::from(ul) + 3) >> 2);
    }
    if mask > 0 {
        let size = 1i64 << mask;
        max = if min < 0 { size } else { max.min(size) };
    }
    max.clamp(0, i64::from(i32::MAX)) as u32
}

/// The bytes that a pair drew, as whole rows.
fn drawn_ranges(pair: &Pair) -> impl Iterator<Item = (u32, u32)> {
    let rows = |address: u32, siz: u8, rect: Rect| {
        let stride = (pair.color.width << siz) >> 1;
        let row = |y: i32| address.saturating_add(stride.saturating_mul(y.max(0) as u32));
        (!rect.is_empty()).then(|| (row(rect.top(false)), row(rect.bottom(true))))
    };
    let color = rows(pair.color.address, pair.color.siz, pair.color_rect);
    let depth = if pair.depth_write { rows(pair.depth, SIZ_16, pair.depth_rect) } else { None };
    color.into_iter().chain(depth)
}

fn drew(pair: &Pair, range: (u32, u32)) -> bool {
    drawn_ranges(pair).any(|(start, end)| range.0 < end && range.1 > start)
}

/// What the shader needs to know of a call.
fn flags(call: &Call, tiles: &[CallTile]) -> Flags {
    let state = &call.state;
    let modes = state.modes;
    let first = state.first_tile as usize;
    let tiles = &tiles[first..first + state.tile_count as usize];
    let mut flags = Flags {
        rect: call.rect.is_some(),
        approximation: modes.approximation() as u32,
        raw_tmem: tiles.iter().any(|t| matches!(t.texture, Texture::Raw(_))),
        // A rectangle whose texels are as large as pixels looks as it does on the console.
        upscale_2d: !matches!(call.rect, Some((_, dsdx, dtdy)) if dsdx.abs() == 1024 && dtdy.abs() == 1024),
        ..Flags::default()
    };
    let Some(tile0) = tiles.first() else { return flags };
    let next_pixel = modes.cycle() == Cycle::One;
    flags.texture = [0, 1].map(|i| state.combine.uses_texel(modes, i, next_pixel));
    let tile1 = tiles.get(1).unwrap_or(tile0);
    if modes.lod() && tiles.len() > 1 {
        let kind = |t: &CallTile| (t.gpu.cms, t.gpu.cmt, t.tile.fmt, t.tile.siz, t.gpu.sampler);
        if tiles.iter().any(|t| kind(t) != kind(tile0)) {
            flags.dynamic_tiles = true;
            return flags;
        }
    }
    flags.cms = [tile0.gpu.cms, tile1.gpu.cms];
    flags.cmt = [tile0.gpu.cmt, tile1.gpu.cmt];
    flags.sampler = [tile0.gpu.sampler, tile1.gpu.sampler];
    flags
}

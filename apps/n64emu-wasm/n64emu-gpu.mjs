// Clean-room Nintendo 64 hardware RDP GPU renderer plugin for emuforge WASM (`N64R`, MPL-2.0).
// Implements both WebGPU (primary, WGSL) and WebGL2 (fallback, GLSL ES 3.00) pipelines from public
// N64 RDP / VI specifications: 1x..8x upscaled framebuffer targets keyed by RDRAM address, 256-slot
// 4 KiB TMEM cache decoding all N64 texel formats (RGBA16, RGBA32 split-bank, CI4/CI8 with RGBA16
// and IA16 TLUT, IA4/IA8/IA16, I4/I8) with exact odd-row 32-bit word swapping, wrap/mirror/clamp,
// N64 3-point bilinear filtering, perspective-correct (S/W, T/W) sampling, full 1-cycle & 2-cycle
// Color Combiner, Fill/Copy modes, Z-buffer + decal bias, fog, alpha compare & blend, CPU RDRAM
// VI scanout fallback (16-bit RGBA5551 & 32-bit RGBA8888), and optional FXAA present pass.

export const N64R_HEADER_BYTES = 80;
export const N64R_TARGET_BYTES = 16;
export const N64R_DRAW_OP_BYTES = 112;
export const N64R_VERTEX_BYTES = 48;
export const TMEM_CACHE_SLOTS = 1024;
export const TMEM_BYTES = 4096;

export const N64R_FLAG_VI_BLANK = 1 << 0;
export const N64R_FLAG_VI_FROM_RDRAM = 1 << 1;
export const N64R_FLAG_VI_32BPP = 1 << 2;
export const N64R_FLAG_VI_INTERLACED = 1 << 3;
export const N64R_FLAG_RESET_TARGETS = 1 << 4;
export const N64R_FLAG_FXAA = 1 << 5;
export const N64R_FLAG_VI_GAMMA = 1 << 6;

const OP_DRAW_TRIS = 0;
const OP_CLEAR_DEPTH = 1;

const DRAW_FLAG_Z_COMPARE = 1 << 6;
const DRAW_FLAG_Z_UPDATE = 1 << 7;
const DRAW_FLAG_Z_DECAL = 1 << 8;
const DRAW_FLAG_ALPHA_BLEND = 1 << 10;
const DRAW_FLAG_FB_TEX0 = 1 << 15;

/**
 * Parses an `"N64R"` binary frame packet into zero-copy views over the underlying ArrayBuffer.
 */
export function parseN64rPacket(bytes) {
  const src = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  if (src.byteLength < N64R_HEADER_BYTES) {
    throw new Error(`N64R packet too short (${src.byteLength} bytes)`);
  }
  const view = new DataView(src.buffer, src.byteOffset, src.byteLength);
  const magic = String.fromCharCode(
    view.getUint8(0),
    view.getUint8(1),
    view.getUint8(2),
    view.getUint8(3),
  );
  if (magic !== "N64R") {
    throw new Error(`unexpected packet magic "${magic}" (expected "N64R")`);
  }
  const version = view.getUint32(4, true);
  const flags = view.getUint32(8, true);
  const scale = Math.max(1, Math.min(8, view.getUint32(12, true)));
  const viOrigin = view.getUint32(16, true);
  const viWidth = view.getUint32(20, true);
  const viHeight = view.getUint32(24, true);
  const viStride = view.getUint32(28, true);
  const outW = Math.max(1, view.getUint32(32, true));
  const outH = Math.max(1, view.getUint32(36, true));
  const tmemUploadCount = view.getUint32(40, true);
  const targetCount = view.getUint32(44, true);
  const drawOpCount = view.getUint32(48, true);
  const vertexCount = view.getUint32(52, true);
  const rdramFbBytes = view.getUint32(56, true);
  const zAddr = view.getUint32(60, true);
  const viXOffFp8 = view.getUint32(64, true);
  const lodTileSetCount = view.getUint32(68, true);

  let off = N64R_HEADER_BYTES;

  const tmemUploads = [];
  for (let i = 0; i < tmemUploadCount; i++) {
    const slot = view.getUint32(off, true);
    off += 4;
    const data = src.subarray(off, off + TMEM_BYTES);
    off += TMEM_BYTES;
    tmemUploads.push({ slot, data });
  }

  const targets = [];
  for (let i = 0; i < targetCount; i++) {
    targets.push({
      dramAddr: view.getUint32(off + 0, true),
      width: Math.max(1, view.getUint32(off + 4, true)),
      height: Math.max(1, view.getUint32(off + 8, true)),
      formatSize: view.getUint32(off + 12, true),
    });
    off += N64R_TARGET_BYTES;
  }

  const drawOpsBytesLen = drawOpCount * N64R_DRAW_OP_BYTES;
  const drawOpsBytes = src.subarray(off, off + drawOpsBytesLen);
  const drawOpsU32 =
    (src.byteOffset + off) % 4 === 0
      ? new Uint32Array(src.buffer, src.byteOffset + off, drawOpCount * 28)
      : new Uint32Array(drawOpsBytes.slice().buffer);
  off += drawOpsBytesLen;

  const vertsBytesLen = vertexCount * N64R_VERTEX_BYTES;
  const vertsBytes = src.subarray(off, off + vertsBytesLen);
  off += vertsBytesLen;

  const lodTilesBytesLen = lodTileSetCount * 128;
  const lodTilesBytes = src.subarray(off, off + lodTilesBytesLen);
  const lodTilesU32 =
    lodTileSetCount > 0
      ? (src.byteOffset + off) % 4 === 0
        ? new Uint32Array(src.buffer, src.byteOffset + off, lodTileSetCount * 32)
        : new Uint32Array(lodTilesBytes.slice().buffer)
      : null;
  off += lodTilesBytesLen;

  const rdramFb = rdramFbBytes > 0 ? src.subarray(off, off + rdramFbBytes) : null;

  return {
    version,
    flags,
    viBlank: (flags & N64R_FLAG_VI_BLANK) !== 0,
    viFromRdram: (flags & N64R_FLAG_VI_FROM_RDRAM) !== 0,
    vi32bpp: (flags & N64R_FLAG_VI_32BPP) !== 0,
    viInterlaced: (flags & N64R_FLAG_VI_INTERLACED) !== 0,
    resetTargets: (flags & N64R_FLAG_RESET_TARGETS) !== 0,
    fxaa: (flags & N64R_FLAG_FXAA) !== 0,
    viGamma: (flags & N64R_FLAG_VI_GAMMA) !== 0,
    scale,
    viOrigin,
    viWidth,
    viHeight,
    viStride,
    outW,
    outH,
    zAddr,
    viXOff: viXOffFp8 / 256.0,
    tmemUploads,
    targets,
    drawOpCount,
    drawOpsBytes,
    drawOpsU32,
    vertexCount,
    vertsBytes,
    lodTileSetCount,
    lodTilesBytes,
    lodTilesU32,
    rdramFb,
  };
}

// ============================================================================
// WebGPU Renderer (WGSL)
// ============================================================================

const WGSL_RDP = /* wgsl */ `
struct FrameUniforms {
  target_w: f32,
  target_h: f32,
  scale: f32,
  _pad: f32,
};

struct DrawOp {
  op_kind: u32,
  target_idx: u32,
  first_vertex: u32,
  vertex_count: u32,
  tmem_slot: u32,
  flags: u32,
  scissor_xy0: u32,
  scissor_xy1: u32,
  cc_hi: u32,
  cc_lo: u32,
  env_color: u32,
  prim_color: u32,
  blend_color: u32,
  fog_color: u32,
  fill_color: u32,
  prim_lod_z: u32,
  tile0_0: u32,
  tile0_1: u32,
  tile0_2: u32,
  tile0_3: u32,
  tile1_0: u32,
  tile1_1: u32,
  tile1_2: u32,
  tile1_3: u32,
  om_hi: u32,
  om_lo: u32,
  fb_tex_target_idx: u32,
  fb_tex_origin: u32,
};

@group(0) @binding(0) var<uniform> u_frame: FrameUniforms;
@group(0) @binding(1) var<storage, read> tmem_cache: array<u32>;
@group(0) @binding(2) var<storage, read> draw_ops: array<DrawOp>;
@group(0) @binding(3) var fb_tex: texture_2d<f32>;
@group(0) @binding(4) var fb_samp: sampler;
@group(0) @binding(5) var depth_tex: texture_depth_2d;
@group(0) @binding(6) var<storage, read> lod_tiles: array<vec4<u32>>;

struct VsIn {
  @location(0) pos_z: vec4<f32>,
  @location(1) color: vec4<f32>,
  @location(2) stw: vec4<f32>,
};

struct VsOut {
  @builtin(position) clip_pos: vec4<f32>,
  @location(0) color: vec4<f32>,
  @location(1) stw: vec3<f32>,
  @location(2) @interpolate(flat) op_idx: u32,
};

@vertex
fn vs_main(v: VsIn, @builtin(instance_index) op_idx: u32) -> VsOut {
  let op = draw_ops[op_idx];
  var out: VsOut;
  let nx = (v.pos_z.x / max(u_frame.target_w, 1.0)) * 2.0 - 1.0;
  let ny = 1.0 - (v.pos_z.y / max(u_frame.target_h, 1.0)) * 2.0;
  var z = v.pos_z.z;
  if ((op.flags & (1u << 12u)) != 0u) {
    z = f32((op.prim_lod_z >> 16u) & 0x7FFFu) / 32768.0;
  }
  if (op.op_kind == 1u) {
    z = 1.0;
  }
  out.clip_pos = vec4<f32>(nx, ny, clamp(z, 0.0, 1.0), 1.0);
  out.color = v.color;
  out.stw = v.stw.xyz;
  out.op_idx = op_idx;
  return out;
}

fn unpack_rgba8(c: u32) -> vec4<f32> {
  return vec4<f32>(
    f32((c >> 24u) & 0xFFu) / 255.0,
    f32((c >> 16u) & 0xFFu) / 255.0,
    f32((c >> 8u) & 0xFFu) / 255.0,
    f32(c & 0xFFu) / 255.0,
  );
}

fn read_tmem_u8(slot: u32, addr: u32) -> u32 {
  let a = addr & 0xFFFu;
  let word = tmem_cache[slot * 1024u + (a >> 2u)];
  return (word >> ((a & 3u) * 8u)) & 0xFFu;
}

fn decode_tlut(slot: u32, idx: u32, ia16: bool) -> vec4<f32> {
  let addr = (0x800u + (idx & 0xFFu) * 8u) & 0xFF8u;
  let hi = read_tmem_u8(slot, addr);
  let lo = read_tmem_u8(slot, addr + 1u);
  if (ia16) {
    let i = f32(hi) / 255.0;
    let a = f32(lo) / 255.0;
    return vec4<f32>(i, i, i, a);
  }
  let px = (hi << 8u) | lo;
  let r = f32((px >> 11u) & 31u) / 31.0;
  let g = f32((px >> 6u) & 31u) / 31.0;
  let b = f32((px >> 1u) & 31u) / 31.0;
  let a = f32(px & 1u);
  return vec4<f32>(r, g, b, a);
}

fn wrap_coord(c_in: i32, cm: u32, mask: u32, max_c: i32, is_copy: bool) -> u32 {
  var c = c_in;
  if (((cm & 2u) != 0u) || (mask == 0u && !is_copy)) {
    c = clamp(c, 0, max(max_c, 0));
  }
  if (mask > 0u) {
    let m = 1i << min(mask, 10u);
    let mask_bits = m - 1i;
    if ((cm & 1u) != 0u) {
      if ((c & m) != 0i) {
        c = mask_bits - (c & mask_bits);
      } else {
        c = c & mask_bits;
      }
    } else {
      c = c & mask_bits;
    }
  } else {
    c = max(c, 0);
  }
  return u32(c);
}

fn fetch_texel(slot: u32, t0: u32, t1: u32, t2: u32, t3: u32, iu_raw: i32, iv_raw: i32, tlut_en: bool, tlut_ia16: bool, is_copy: bool) -> vec4<f32> {
  let fmt = t0 & 7u;
  let sz = (t0 >> 3u) & 3u;
  let line = (t0 >> 5u) & 0x1FFu;
  let tmem = (t0 >> 14u) & 0x1FFu;
  let pal = (t0 >> 23u) & 0xFu;

  let cm_s = t1 & 3u;
  let mask_s = (t1 >> 2u) & 0xFu;
  let cm_t = (t1 >> 10u) & 3u;
  let mask_t = (t1 >> 12u) & 0xFu;

  let uls = i32(t2 & 0xFFFu);
  let ult = i32((t2 >> 16u) & 0xFFFu);
  let lrs = i32(t3 & 0xFFFu);
  let lrt = i32((t3 >> 16u) & 0xFFFu);
  let max_s = max(0i, (lrs - uls) >> 2);
  let max_t = max(0i, (lrt - ult) >> 2);

  let iu = wrap_coord(iu_raw, cm_s, mask_s, max_s, is_copy);
  let iv = wrap_coord(iv_raw, cm_t, mask_t, max_t, is_copy);

  let tmem_row = tmem * 8u + iv * line * 8u;
  let xor_odd = (iv & 1u) << 2u;

  if (sz == 0u) {
    let addr = (tmem_row + (iu >> 1u)) ^ xor_odd;
    let b = read_tmem_u8(slot, addr);
    let nib = select(b & 0xFu, b >> 4u, (iu & 1u) == 0u);
    if (fmt == 2u || tlut_en) {
      return decode_tlut(slot, (pal << 4u) | nib, tlut_ia16);
    } else if (fmt == 3u) {
      let i = f32(nib >> 1u) / 7.0;
      let a = f32(nib & 1u);
      return vec4<f32>(i, i, i, a);
    } else {
      let i = f32(nib) / 15.0;
      return vec4<f32>(i, i, i, i);
    }
  } else if (sz == 1u) {
    let addr = (tmem_row + iu) ^ xor_odd;
    let b = read_tmem_u8(slot, addr);
    if (fmt == 2u || tlut_en) {
      return decode_tlut(slot, b, tlut_ia16);
    } else if (fmt == 3u) {
      let i = f32(b >> 4u) / 15.0;
      let a = f32(b & 0xFu) / 15.0;
      return vec4<f32>(i, i, i, a);
    } else {
      let i = f32(b) / 255.0;
      return vec4<f32>(i, i, i, i);
    }
  } else if (sz == 2u) {
    let addr = (tmem_row + iu * 2u) ^ xor_odd;
    let b0 = read_tmem_u8(slot, addr);
    let b1 = read_tmem_u8(slot, addr + 1u);
    if (fmt == 3u) {
      let i = f32(b0) / 255.0;
      let a = f32(b1) / 255.0;
      return vec4<f32>(i, i, i, a);
    } else {
      let px = (b0 << 8u) | b1;
      let r = f32((px >> 11u) & 31u) / 31.0;
      let g = f32((px >> 6u) & 31u) / 31.0;
      let b = f32((px >> 1u) & 31u) / 31.0;
      let a = f32(px & 1u);
      return vec4<f32>(r, g, b, a);
    }
  } else {
    let lo_addr = ((tmem_row + iu * 2u) ^ xor_odd) & 0x7FFu;
    let r = f32(read_tmem_u8(slot, lo_addr)) / 255.0;
    let g = f32(read_tmem_u8(slot, (lo_addr + 1u) & 0x7FFu)) / 255.0;
    let b = f32(read_tmem_u8(slot, 0x800u | lo_addr)) / 255.0;
    let a = f32(read_tmem_u8(slot, 0x800u | ((lo_addr + 1u) & 0x7FFu))) / 255.0;
    return vec4<f32>(r, g, b, a);
  }
}

fn shift_st(coord: f32, shift: u32) -> f32 {
  if (shift == 0u) {
    return coord;
  } else if (shift <= 10u) {
    return coord / f32(1u << shift);
  } else {
    return coord * f32(1u << (16u - shift));
  }
}

fn sample_tile(slot: u32, t0: u32, t1: u32, t2: u32, t3: u32, s_in: f32, t_in: f32, bilerp: bool, tlut_en: bool, tlut_ia16: bool, is_copy: bool) -> vec4<f32> {
  if (slot >= 1024u) {
    return vec4<f32>(1.0);
  }
  let shift_s = (t1 >> 6u) & 0xFu;
  let shift_t = (t1 >> 16u) & 0xFu;
  let uls = f32(t2 & 0xFFFu) * 0.25;
  let ult = f32((t2 >> 16u) & 0xFFFu) * 0.25;
  let u = round((shift_st(s_in, shift_s) - uls) * 128.0) / 128.0;
  let v = round((shift_st(t_in, shift_t) - ult) * 128.0) / 128.0;

  if (!bilerp) {
    return fetch_texel(slot, t0, t1, t2, t3, i32(floor(u)), i32(floor(v)), tlut_en, tlut_ia16, is_copy);
  }

  let iu = i32(floor(u));
  let iv = i32(floor(v));
  let fx = fract(u);
  let fy = fract(v);
  // N64 3-point bilinear filter.
  let c10 = fetch_texel(slot, t0, t1, t2, t3, iu + 1i, iv, tlut_en, tlut_ia16, is_copy);
  let c01 = fetch_texel(slot, t0, t1, t2, t3, iu, iv + 1i, tlut_en, tlut_ia16, is_copy);
  if (fx + fy <= 1.0) {
    let c00 = fetch_texel(slot, t0, t1, t2, t3, iu, iv, tlut_en, tlut_ia16, is_copy);
    return c00 + fx * (c10 - c00) + fy * (c01 - c00);
  } else {
    let c11 = fetch_texel(slot, t0, t1, t2, t3, iu + 1i, iv + 1i, tlut_en, tlut_ia16, is_copy);
    return c11 + (1.0 - fx) * (c01 - c11) + (1.0 - fy) * (c10 - c11);
  }
}

fn sample_fb_tile(t1: u32, t2: u32, t3: u32, fb_origin: u32, s_in: f32, t_in: f32, bilerp: bool) -> vec4<f32> {
  let shift_s = (t1 >> 6u) & 0xFu;
  let shift_t = (t1 >> 16u) & 0xFu;
  let uls = f32(t2 & 0xFFFu) * 0.25;
  let ult = f32((t2 >> 16u) & 0xFFFu) * 0.25;
  let lrs = f32(t3 & 0xFFFu) * 0.25;
  let lrt = f32((t3 >> 16u) & 0xFFFu) * 0.25;
  var u = shift_st(s_in, shift_s) - uls;
  var v = shift_st(t_in, shift_t) - ult;
  if (lrs > uls) {
    u = clamp(u, 0.0, lrs - uls);
  }
  if (lrt > ult) {
    v = clamp(v, 0.0, lrt - ult);
  }
  let src_x = f32(fb_origin & 0xFFFFu);
  let src_y = f32(fb_origin >> 16u);
  let fb_1x = max(vec2<f32>(textureDimensions(fb_tex, 0)) / max(u_frame.scale, 1.0), vec2<f32>(1.0));
  let half_off = select(0.0, 0.5, bilerp);
  let uv = clamp((vec2<f32>(src_x + u + half_off, src_y + v + half_off)) / fb_1x, vec2<f32>(0.0), vec2<f32>(1.0));
  let c = textureSampleLevel(fb_tex, fb_samp, uv, 0.0);
  return vec4<f32>(c.rgb, 1.0);
}

fn cc_rgb_a(sel: u32, comb: vec4<f32>, t0: vec4<f32>, t1: vec4<f32>, prim: vec4<f32>, shade: vec4<f32>, env: vec4<f32>, noise: f32) -> vec3<f32> {
  switch (sel) {
    case 0u: { return comb.rgb; }
    case 1u: { return t0.rgb; }
    case 2u: { return t1.rgb; }
    case 3u: { return prim.rgb; }
    case 4u: { return shade.rgb; }
    case 5u: { return env.rgb; }
    case 6u: { return vec3<f32>(1.0); }
    case 7u: { return vec3<f32>(noise); }
    default: { return vec3<f32>(0.0); }
  }
}

fn cc_rgb_b(sel: u32, comb: vec4<f32>, t0: vec4<f32>, t1: vec4<f32>, prim: vec4<f32>, shade: vec4<f32>, env: vec4<f32>) -> vec3<f32> {
  switch (sel) {
    case 0u: { return comb.rgb; }
    case 1u: { return t0.rgb; }
    case 2u: { return t1.rgb; }
    case 3u: { return prim.rgb; }
    case 4u: { return shade.rgb; }
    case 5u: { return env.rgb; }
    default: { return vec3<f32>(0.0); }
  }
}

fn cc_rgb_c(sel: u32, comb: vec4<f32>, t0: vec4<f32>, t1: vec4<f32>, prim: vec4<f32>, shade: vec4<f32>, env: vec4<f32>, prim_lod: f32, lod_frac: f32) -> vec3<f32> {
  switch (sel) {
    case 0u: { return comb.rgb; }
    case 1u: { return t0.rgb; }
    case 2u: { return t1.rgb; }
    case 3u: { return prim.rgb; }
    case 4u: { return shade.rgb; }
    case 5u: { return env.rgb; }
    case 7u: { return vec3<f32>(comb.a); }
    case 8u: { return vec3<f32>(t0.a); }
    case 9u: { return vec3<f32>(t1.a); }
    case 10u: { return vec3<f32>(prim.a); }
    case 11u: { return vec3<f32>(shade.a); }
    case 12u: { return vec3<f32>(env.a); }
    case 13u: { return vec3<f32>(lod_frac); }
    case 14u: { return vec3<f32>(prim_lod); }
    default: { return vec3<f32>(0.0); }
  }
}

fn cc_rgb_d(sel: u32, comb: vec4<f32>, t0: vec4<f32>, t1: vec4<f32>, prim: vec4<f32>, shade: vec4<f32>, env: vec4<f32>) -> vec3<f32> {
  switch (sel) {
    case 0u: { return comb.rgb; }
    case 1u: { return t0.rgb; }
    case 2u: { return t1.rgb; }
    case 3u: { return prim.rgb; }
    case 4u: { return shade.rgb; }
    case 5u: { return env.rgb; }
    case 6u: { return vec3<f32>(1.0); }
    default: { return vec3<f32>(0.0); }
  }
}

fn cc_a_abd(sel: u32, comb: vec4<f32>, t0: vec4<f32>, t1: vec4<f32>, prim: vec4<f32>, shade: vec4<f32>, env: vec4<f32>) -> f32 {
  switch (sel) {
    case 0u: { return comb.a; }
    case 1u: { return t0.a; }
    case 2u: { return t1.a; }
    case 3u: { return prim.a; }
    case 4u: { return shade.a; }
    case 5u: { return env.a; }
    case 6u: { return 1.0; }
    default: { return 0.0; }
  }
}

fn cc_a_c(sel: u32, t0: vec4<f32>, t1: vec4<f32>, prim: vec4<f32>, shade: vec4<f32>, env: vec4<f32>, prim_lod: f32, lod_frac: f32) -> f32 {
  switch (sel) {
    case 0u: { return lod_frac; }
    case 1u: { return t0.a; }
    case 2u: { return t1.a; }
    case 3u: { return prim.a; }
    case 4u: { return shade.a; }
    case 5u: { return env.a; }
    case 6u: { return prim_lod; }
    default: { return 0.0; }
  }
}

fn cc_wrap(v: vec4<f32>, lo: vec4<f32>, hi: vec4<f32>) -> vec4<f32> {
  let rng = hi - lo;
  var r = v + rng * step(v, lo);
  r = r - rng * step(hi, r);
  return r;
}

fn bl_pm(sel: u32, cur: vec3<f32>, bl_rgb: vec3<f32>, fog_rgb: vec3<f32>) -> vec3<f32> {
  switch (sel) {
    case 0u: { return cur; }
    case 2u: { return bl_rgb; }
    case 3u: { return fog_rgb; }
    default: { return vec3<f32>(1.0); }
  }
}

fn bl_a(sel: u32, comb_a: f32, fog_a: f32, shade_a: f32) -> f32 {
  switch (sel) {
    case 0u: { return comb_a; }
    case 1u: { return fog_a; }
    case 2u: { return shade_a; }
    default: { return 0.0; }
  }
}

fn bl_b(sel: u32, a: f32) -> f32 {
  if (sel == 0u) { return 1.0 - a; }
  if (sel == 3u) { return 0.0; }
  return 1.0;
}

@fragment
fn fs_main(inp: VsOut) -> @location(0) vec4<f32> {
  // Compute derivatives in guaranteed uniform control flow before any branches or discards.
  let z_step = (abs(dpdx(inp.clip_pos.z)) + abs(dpdy(inp.clip_pos.z))) * u_frame.scale;
  let w_safe = select(inp.stw.z, 1.0, abs(inp.stw.z) < 1e-6);
  let st_p = inp.stw.xy / w_safe;
  let dst_dx_p = abs(dpdx(st_p));
  let dst_dy_p = abs(dpdy(st_p));
  let dst_dx_l = abs(dpdx(inp.stw.xy));
  let dst_dy_l = abs(dpdy(inp.stw.xy));

  let op = draw_ops[inp.op_idx];
  if (op.op_kind == 1u) {
    return vec4<f32>(0.0);
  }
  let cycle_type = op.flags & 3u;
  if (cycle_type == 3u) {
    return unpack_rgba8(op.fill_color);
  }

  // Exact N64 Z_MODE_DEC coplanar depth test against the snapshot of the surface depth buffer.
  if ((op.flags & (1u << 8u)) != 0u) {
    let surf_z = textureLoad(depth_tex, vec2<i32>(inp.clip_pos.xy), 0);
    let coplanar_tol = max(z_step * 1.5, max(1.0 - surf_z, 1.0 / 128.0) / 256.0);
    if (abs(inp.clip_pos.z - surf_z) > coplanar_tol) {
      discard;
    }
  }

  let textured = (op.flags & (1u << 13u)) != 0u;
  let persp = (op.flags & (1u << 2u)) != 0u;
  let tlut_en = (op.flags & (1u << 3u)) != 0u;
  let tlut_ia16 = (op.flags & (1u << 4u)) != 0u;
  let bilerp = ((op.flags & (1u << 5u)) != 0u) && (cycle_type < 2u);
  let use_tile1 = (op.flags & (1u << 14u)) != 0u;
  let is_copy = cycle_type == 2u;

  var s = inp.stw.x;
  var t = inp.stw.y;
  if (persp) {
    s = st_p.x;
    t = st_p.y;
  }

  let lod_en = (op.om_hi & (1u << 16u)) != 0u;
  var lod_frac = 1.0;
  var t0_idx = 0u;
  var t1_idx = 1u;
  if (lod_en) {
    let max_lvl = (op.prim_lod_z >> 13u) & 7u;
    let step_v = max(select(dst_dx_l, dst_dx_p, persp), select(dst_dy_l, dst_dy_p, persp)) * u_frame.scale;
    let dist = max(step_v.x, step_v.y);
    let sharpen = (op.om_hi & (1u << 17u)) != 0u;
    let detail = (op.om_hi & (1u << 18u)) != 0u;
    let min_lod = f32((op.prim_lod_z >> 8u) & 0x1Fu) / 32.0;
    if (dist < 1.0) {
      if (detail) {
        t0_idx = 0u;
        t1_idx = 1u;
        lod_frac = clamp(max(dist, min_lod), 0.0, 1.0);
      } else if (sharpen) {
        t0_idx = 0u;
        t1_idx = 0u;
        lod_frac = clamp(max(dist, min_lod), 0.0, 1.0);
      } else {
        t0_idx = 0u;
        t1_idx = 0u;
        lod_frac = 0.0;
      }
    } else {
      let lvl_u = u32(floor(log2(dist)));
      let base_off = select(0u, 1u, detail);
      if (lvl_u >= max_lvl) {
        t0_idx = min(base_off + max_lvl, 7u);
        t1_idx = t0_idx;
        lod_frac = 1.0;
      } else {
        t0_idx = min(base_off + lvl_u, 7u);
        t1_idx = min(base_off + lvl_u + 1u, 7u);
        lod_frac = clamp(dist / exp2(f32(lvl_u)) - 1.0, 0.0, 1.0);
      }
      lod_frac = max(lod_frac, min_lod);
    }
  }

  var tex0 = vec4<f32>(1.0);
  var tex1 = vec4<f32>(1.0);
  if (textured) {
    if ((op.flags & (1u << 15u)) != 0u) {
      tex0 = sample_fb_tile(op.tile0_1, op.tile0_2, op.tile0_3, op.fb_tex_origin, s, t, bilerp);
      if (use_tile1) {
        tex1 = sample_tile(op.tmem_slot, op.tile1_0, op.tile1_1, op.tile1_2, op.tile1_3, s, t, bilerp, tlut_en, tlut_ia16, is_copy);
      }
    } else if (lod_en) {
      let lbase = op.fb_tex_origin * 8u;
      let lt0 = lod_tiles[lbase + t0_idx];
      tex0 = sample_tile(op.tmem_slot, lt0.x, lt0.y, lt0.z, lt0.w, s, t, bilerp, tlut_en, tlut_ia16, is_copy);
      if (use_tile1) {
        if (t1_idx == t0_idx) {
          tex1 = tex0;
        } else {
          let lt1 = lod_tiles[lbase + t1_idx];
          tex1 = sample_tile(op.tmem_slot, lt1.x, lt1.y, lt1.z, lt1.w, s, t, bilerp, tlut_en, tlut_ia16, is_copy);
        }
      }
    } else {
      tex0 = sample_tile(op.tmem_slot, op.tile0_0, op.tile0_1, op.tile0_2, op.tile0_3, s, t, bilerp, tlut_en, tlut_ia16, is_copy);
      if (use_tile1) {
        tex1 = sample_tile(op.tmem_slot, op.tile1_0, op.tile1_1, op.tile1_2, op.tile1_3, s, t, bilerp, tlut_en, tlut_ia16, is_copy);
      }
    }
  }

  if (is_copy) {
    if (((op.om_lo & 1u) != 0u) && tex0.a < 0.5) {
      discard;
    }
    return tex0;
  }

  let prim = unpack_rgba8(op.prim_color);
  let env = unpack_rgba8(op.env_color);
  let shade = clamp(inp.color, vec4<f32>(0.0), vec4<f32>(1.0));
  let prim_lod = f32(op.prim_lod_z & 0xFFu) / 255.0;
  let noise = fract(sin(dot(inp.clip_pos.xy, vec2<f32>(12.9898, 78.233))) * 43758.5453);
  let cc_step = 1.0 / 255.0;

  let hi = op.cc_hi;
  let lo = op.cc_lo;
  var comb = vec4<f32>(0.0);
  var alpha_tested = 1.0;

  if (cycle_type == 1u) {
    // Cycle 0
    let a_r0 = cc_rgb_a((hi >> 20u) & 0xFu, comb, tex0, tex1, prim, shade, env, noise);
    let b_r0 = cc_rgb_b((lo >> 28u) & 0xFu, comb, tex0, tex1, prim, shade, env);
    let c_r0 = cc_rgb_c((hi >> 15u) & 0x1Fu, comb, tex0, tex1, prim, shade, env, prim_lod, lod_frac);
    let d_r0 = cc_rgb_d((lo >> 15u) & 0x7u, comb, tex0, tex1, prim, shade, env);
    let a_a0 = cc_a_abd((hi >> 12u) & 0x7u, comb, tex0, tex1, prim, shade, env);
    let b_a0 = cc_a_abd((lo >> 12u) & 0x7u, comb, tex0, tex1, prim, shade, env);
    let c_a0 = cc_a_c((hi >> 9u) & 0x7u, tex0, tex1, prim, shade, env, prim_lod, lod_frac);
    let d_a0 = cc_a_abd((lo >> 9u) & 0x7u, comb, tex0, tex1, prim, shade, env);
    comb = vec4<f32>((a_r0 - b_r0) * c_r0 + d_r0, (a_a0 - b_a0) * c_a0 + d_a0);
    alpha_tested = clamp(cc_wrap(comb, vec4<f32>(-0.5 - cc_step), vec4<f32>(1.5 + cc_step)).a, 0.0, 1.0);
    let c1_mul_comb = (hi & 0x1Fu) == 0u;
    let c_lo = select(vec4<f32>(-0.5 - cc_step), vec4<f32>(-1.0 - cc_step, -1.0 - cc_step, -1.0 - cc_step, -0.5 - cc_step), c1_mul_comb);
    let c_hi = select(vec4<f32>(1.5 + cc_step), vec4<f32>(1.0 + cc_step, 1.0 + cc_step, 1.0 + cc_step, 1.5 + cc_step), c1_mul_comb);
    comb = cc_wrap(comb, c_lo, c_hi);
  }

  // Cycle 1 (also active combiner slot in 1-cycle mode; in 2-cycle mode tex0/tex1 swap on cycle 1).
  let c1_t0 = select(tex0, tex1, cycle_type == 1u);
  let c1_t1 = select(tex1, tex0, cycle_type == 1u);
  let a_r1 = cc_rgb_a((hi >> 5u) & 0xFu, comb, c1_t0, c1_t1, prim, shade, env, noise);
  let b_r1 = cc_rgb_b((lo >> 24u) & 0xFu, comb, c1_t0, c1_t1, prim, shade, env);
  let c_r1 = cc_rgb_c(hi & 0x1Fu, comb, c1_t0, c1_t1, prim, shade, env, prim_lod, lod_frac);
  let d_r1 = cc_rgb_d((lo >> 6u) & 0x7u, comb, c1_t0, c1_t1, prim, shade, env);
  let a_a1 = cc_a_abd((lo >> 21u) & 0x7u, comb, c1_t0, c1_t1, prim, shade, env);
  let b_a1 = cc_a_abd((lo >> 3u) & 0x7u, comb, c1_t0, c1_t1, prim, shade, env);
  let c_a1 = cc_a_c((lo >> 18u) & 0x7u, c1_t0, c1_t1, prim, shade, env, prim_lod, lod_frac);
  let d_a1 = cc_a_abd(lo & 0x7u, comb, c1_t0, c1_t1, prim, shade, env);
  let c1_raw = vec4<f32>((a_r1 - b_r1) * c_r1 + d_r1, (a_a1 - b_a1) * c_a1 + d_a1);
  let out_comb = clamp(cc_wrap(c1_raw, vec4<f32>(-0.5 - cc_step), vec4<f32>(1.5 + cc_step)), vec4<f32>(0.0), vec4<f32>(1.0));
  if (cycle_type == 0u) {
    alpha_tested = out_comb.a;
  }

  // Alpha compare (threshold & dither) and CVG_X_ALPHA zero-coverage cutout.
  // When ALPHA_CVG_SEL is set without CVG_X_ALPHA, pixel alpha is full interior coverage (1.0).
  let alpha_cvg_sel = (op.om_lo & 0x2000u) != 0u;
  let cvg_x_alpha = (op.om_lo & 0x1000u) != 0u;
  let acmp_alpha = select(alpha_tested, 1.0, alpha_cvg_sel && !cvg_x_alpha);
  let acmp = op.om_lo & 3u;
  if (acmp == 1u) {
    if (floor(acmp_alpha * 255.0 + 0.5) < f32(op.blend_color & 0xFFu)) {
      discard;
    }
  } else if (acmp == 3u) {
    if (acmp_alpha < noise) {
      discard;
    }
  }
  if (cvg_x_alpha) {
    if (out_comb.a < 0.125) {
      discard;
    }
  }

  // Full 1-cycle / 2-cycle N64 hardware blender (US Patent 6,331,856 SetOtherModes).
  let fog = unpack_rgba8(op.fog_color);
  let bl_c = unpack_rgba8(op.blend_color);
  let force_blend = (op.om_lo & 0x4000u) != 0u;
  let p0 = (op.om_lo >> 30u) & 3u;
  let p1 = (op.om_lo >> 28u) & 3u;
  let a0 = (op.om_lo >> 26u) & 3u;
  let a1 = (op.om_lo >> 24u) & 3u;
  let m0 = (op.om_lo >> 22u) & 3u;
  let m1 = (op.om_lo >> 20u) & 3u;
  let b0 = (op.om_lo >> 18u) & 3u;
  let b1 = (op.om_lo >> 16u) & 3u;

  var out_rgb = out_comb.rgb;
  var out_a = 1.0;

  let dbl_mem = (cycle_type == 1u)
    && force_blend
    && (m0 == 1u && b0 == 0u && p0 != 1u && a0 != 3u)
    && (m1 == 1u && b1 == 0u && p1 == 0u && a1 != 3u);
  if (dbl_mem) {
    out_rgb = bl_pm(p0, out_comb.rgb, bl_c.rgb, fog.rgb);
    out_a = bl_a(a0, out_comb.a, fog.a, shade.a) * bl_a(a1, out_comb.a, fog.a, shade.a);
  } else {
    var passed = false;
    var passed_sel = 0u;
    var blended_mem = false;
    let cycles = select(1u, 2u, cycle_type == 1u);
    for (var ci = 0u; ci < cycles; ci++) {
      let is_last = (ci + 1u) == cycles;
      var cp = select(p0, p1, ci == 1u);
      let ca = select(a0, a1, ci == 1u);
      var cm = select(m0, m1, ci == 1u);
      let cb = select(b0, b1, ci == 1u);
      let in_rgb = select(out_comb.rgb, out_rgb, ci == 1u && !passed);
      if (is_last && !force_blend) {
        if (passed && cp == 0u) { cp = passed_sel; }
        if (cp == 1u) {
          out_a = 0.0;
        } else {
          out_rgb = bl_pm(cp, in_rgb, bl_c.rgb, fog.rgb);
          if (!(blended_mem && cp == 0u)) {
            out_a = 1.0;
          }
        }
      } else {
        if (passed) {
          if (cp == 0u) { cp = passed_sel; }
          else if (cm == 0u) { cm = passed_sel; }
        }
        let is_pass = (ca == 3u) || (cb == 3u) || (cp == cm && cb == 0u);
        if (is_pass) {
          let kept = select(cp, cm, ca == 3u);
          if (!is_last) {
            passed = true;
            passed_sel = kept;
          } else if (kept == 1u) {
            out_a = 0.0;
          } else {
            out_rgb = bl_pm(kept, in_rgb, bl_c.rgb, fog.rgb);
            if (!(blended_mem && kept == 0u)) {
              out_a = 1.0;
            }
          }
        } else if (cp == 1u || cm == 1u) {
          let av = bl_a(ca, out_comb.a, fog.a, shade.a);
          out_rgb = bl_pm(select(cp, cm, cp == 1u), in_rgb, bl_c.rgb, fog.rgb);
          out_a = select(av, 1.0 - av, cp == 1u);
          blended_mem = true;
          passed = false;
        } else {
          let av = bl_a(ca, out_comb.a, fog.a, shade.a);
          let bv = bl_b(cb, av);
          let sum = (bl_pm(cp, in_rgb, bl_c.rgb, fog.rgb) * av + bl_pm(cm, in_rgb, bl_c.rgb, fog.rgb) * bv) % (1.0 + 8.0 / 255.0);
          out_rgb = sum / max(av + bv, 1.0 / 255.0);
          out_a = 1.0;
          passed = false;
        }
      }
    }
  }

  return vec4<f32>(clamp(out_rgb, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(out_a, 0.0, 1.0));
}
`;

const WGSL_PRESENT = /* wgsl */ `
struct PresentUniforms {
  mode: u32,      // 0 = blank, 1 = GPU target, 2 = RDRAM 16bpp, 3 = RDRAM 32bpp
  vi_w: u32,
  vi_h: u32,
  vi_stride: u32,
  out_w: u32,
  out_h: u32,
  fxaa: u32,
  gamma: u32,
  uv_scale: vec2<f32>,
  uv_offset: vec2<f32>,
};

@group(0) @binding(0) var<uniform> u_pres: PresentUniforms;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var src_samp: sampler;
@group(0) @binding(3) var<storage, read> rdram_fb: array<u32>;

struct VsOut {
  @builtin(position) pos: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex
fn vs_present(@builtin(vertex_index) vid: u32) -> VsOut {
  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
  var uv = array<vec2<f32>, 3>(vec2<f32>(0.0, 1.0), vec2<f32>(2.0, 1.0), vec2<f32>(0.0, -1.0));
  var o: VsOut;
  o.pos = vec4<f32>(p[vid], 0.0, 1.0);
  o.uv = uv[vid];
  return o;
}

fn read_rdram_u8(byte_off: u32) -> u32 {
  let w = rdram_fb[byte_off >> 2u];
  return (w >> ((byte_off & 3u) * 8u)) & 0xFFu;
}

fn sample_fxaa(uv: vec2<f32>) -> vec3<f32> {
  let dims = vec2<f32>(textureDimensions(src_tex, 0));
  let inv = vec2<f32>(1.0) / max(dims, vec2<f32>(1.0));
  let cM = textureSampleLevel(src_tex, src_samp, uv, 0.0).rgb;
  if (u_pres.fxaa == 0u) {
    return cM;
  }
  let cNW = textureSampleLevel(src_tex, src_samp, uv + vec2<f32>(-inv.x, -inv.y), 0.0).rgb;
  let cNE = textureSampleLevel(src_tex, src_samp, uv + vec2<f32>(inv.x, -inv.y), 0.0).rgb;
  let cSW = textureSampleLevel(src_tex, src_samp, uv + vec2<f32>(-inv.x, inv.y), 0.0).rgb;
  let cSE = textureSampleLevel(src_tex, src_samp, uv + vec2<f32>(inv.x, inv.y), 0.0).rgb;
  let luma = vec3<f32>(0.299, 0.587, 0.114);
  let lM = dot(cM, luma);
  let lNW = dot(cNW, luma);
  let lNE = dot(cNE, luma);
  let lSW = dot(cSW, luma);
  let lSE = dot(cSE, luma);
  let lMin = min(lM, min(min(lNW, lNE), min(lSW, lSE)));
  let lMax = max(lM, max(max(lNW, lNE), max(lSW, lSE)));
  if (lMax - lMin < max(0.0312, lMax * 0.125)) {
    return cM;
  }
  var dir = vec2<f32>(-((lNW + lNE) - (lSW + lSE)), (lNW + lSW) - (lNE + lSE));
  let dirReduce = max((lNW + lNE + lSW + lSE) * 0.03125, 0.0078125);
  let rcpDirMin = 1.0 / (min(abs(dir.x), abs(dir.y)) + dirReduce);
  dir = clamp(dir * rcpDirMin, vec2<f32>(-8.0), vec2<f32>(8.0)) * inv;
  let rgbA = 0.5 * (
    textureSampleLevel(src_tex, src_samp, uv + dir * (1.0 / 3.0 - 0.5), 0.0).rgb +
    textureSampleLevel(src_tex, src_samp, uv + dir * (2.0 / 3.0 - 0.5), 0.0).rgb
  );
  let rgbB = rgbA * 0.5 + 0.25 * (
    textureSampleLevel(src_tex, src_samp, uv + dir * -0.5, 0.0).rgb +
    textureSampleLevel(src_tex, src_samp, uv + dir * 0.5, 0.0).rgb
  );
  let lB = dot(rgbB, luma);
  return select(rgbB, rgbA, lB < lMin || lB > lMax);
}

fn read_rdram_px(x: u32, y: u32, is_32: bool) -> vec3<f32> {
  if (!is_32) {
    let off = (y * u_pres.vi_stride + x) * 2u;
    let hi = read_rdram_u8(off);
    let lo = read_rdram_u8(off + 1u);
    let px = (hi << 8u) | lo;
    return vec3<f32>(
      f32((px >> 11u) & 31u) / 31.0,
      f32((px >> 6u) & 31u) / 31.0,
      f32((px >> 1u) & 31u) / 31.0,
    );
  }
  let off = (y * u_pres.vi_stride + x) * 4u;
  return vec3<f32>(
    f32(read_rdram_u8(off)) / 255.0,
    f32(read_rdram_u8(off + 1u)) / 255.0,
    f32(read_rdram_u8(off + 2u)) / 255.0,
  );
}

@fragment
fn fs_present(inp: VsOut) -> @location(0) vec4<f32> {
  if (u_pres.mode == 0u) {
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
  }
  var rgb = vec3<f32>(0.0);
  if (u_pres.mode == 1u) {
    rgb = sample_fxaa(inp.uv * u_pres.uv_scale + u_pres.uv_offset);
  } else {
    let max_x = max(u_pres.vi_stride, 1u) - 1u;
    let max_y = max(u_pres.vi_h, 1u) - 1u;
    let sx = clamp(inp.uv.x * f32(u_pres.vi_w) - 0.5 + u_pres.uv_offset.x, 0.0, f32(max_x));
    let sy = clamp(inp.uv.y * f32(u_pres.vi_h) - 0.5, 0.0, f32(max_y));
    let x0 = u32(floor(sx));
    let y0 = u32(floor(sy));
    let x1 = min(x0 + 1u, max_x);
    let y1 = min(y0 + 1u, max_y);
    let fx = fract(sx);
    let fy = fract(sy);
    let is_32 = u_pres.mode == 3u;
    let c00 = read_rdram_px(x0, y0, is_32);
    let c10 = read_rdram_px(x1, y0, is_32);
    let c01 = read_rdram_px(x0, y1, is_32);
    let c11 = read_rdram_px(x1, y1, is_32);
    rgb = mix(mix(c00, c10, fx), mix(c01, c11, fx), fy);
  }
  if (u_pres.gamma != 0u) {
    rgb = sqrt(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)));
  }
  return vec4<f32>(rgb, 1.0);
}
`;

/**
 * Packs a 1x RGBA8 GPU readback image into an `"N64F"` feedback payload:
 * 16-byte little-endian header `[dramAddr, width, height, bpp]` followed by
 * `width * height * bpp` big-endian N64 RGBA5551 (`bpp=2`) or RGBA8888 (`bpp=4`) bytes.
 */
function packN64FbPayload(dramAddr, w, h, bpp, rgba, srcRowStride, flipY, reuseBuf) {
  const byteLen = 16 + w * h * bpp;
  const out = reuseBuf && reuseBuf.byteLength >= byteLen ? reuseBuf : new Uint8Array(byteLen);
  const dv = new DataView(out.buffer, out.byteOffset, 16);
  dv.setUint32(0, dramAddr >>> 0, true);
  dv.setUint32(4, w >>> 0, true);
  dv.setUint32(8, h >>> 0, true);
  dv.setUint32(12, bpp >>> 0, true);
  let d = 16;
  if (bpp === 4) {
    for (let y = 0; y < h; y++) {
      const sy = flipY ? h - 1 - y : y;
      let s = sy * srcRowStride;
      for (let x = 0; x < w; x++) {
        out[d++] = rgba[s++];
        out[d++] = rgba[s++];
        out[d++] = rgba[s++];
        out[d++] = rgba[s++];
      }
    }
  } else {
    for (let y = 0; y < h; y++) {
      const sy = flipY ? h - 1 - y : y;
      let s = sy * srcRowStride;
      for (let x = 0; x < w; x++) {
        const r5 = (rgba[s] >>> 3) & 31;
        const g5 = (rgba[s + 1] >>> 3) & 31;
        const b5 = (rgba[s + 2] >>> 3) & 31;
        s += 4;
        const px = (r5 << 11) | (g5 << 6) | (b5 << 1) | 1;
        out[d++] = px >>> 8;
        out[d++] = px & 0xff;
      }
    }
  }
  return out.subarray(0, byteLen);
}

class WebGpuN64Renderer {
  constructor(ctx) {
    this._device = ctx.device;
    this._gpuContext = ctx.context;
    this._canvas = ctx.canvas;
    this._format = ctx.format;
    this._onFeedback = ctx.onFeedback || null;
    this._destroyed = false;
    this._targets = new Map();
    this._depthTex = null;
    this._depthView = null;
    this._depthW = 0;
    this._depthH = 0;
    this._pipelines = new Map();
    this._scale = 1;
    this._rbTex = null;
    this._rbView = null;
    this._rbW = 0;
    this._rbH = 0;
    this._rbStagingBuf = null;
    this._rbStagingCap = 0;
    this._rbInFlight = false;
    this._rbPayload = null;

    const dev = this._device;
    this._rdpModule = dev.createShaderModule({ code: WGSL_RDP });
    this._presModule = dev.createShaderModule({ code: WGSL_PRESENT });

    this._frameUniformBuf = dev.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._tmemBuf = dev.createBuffer({
      size: TMEM_CACHE_SLOTS * TMEM_BYTES,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._drawOpsCap = 256 * N64R_DRAW_OP_BYTES;
    this._drawOpsBuf = dev.createBuffer({
      size: this._drawOpsCap,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._vertsCap = 4096 * N64R_VERTEX_BYTES;
    this._vertsBuf = dev.createBuffer({
      size: this._vertsCap,
      usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
    });
    this._lodTilesCap = 64 * 128;
    this._lodTilesBuf = dev.createBuffer({
      size: this._lodTilesCap,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });

    this._sampler = dev.createSampler({ magFilter: "linear", minFilter: "linear" });
    this._dummyTex = dev.createTexture({
      size: [1, 1],
      format: "rgba8unorm",
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.RENDER_ATTACHMENT,
    });
    this._dummyView = this._dummyTex.createView();
    this._dummyDepthTex = dev.createTexture({
      size: [1, 1],
      format: "depth24plus",
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.RENDER_ATTACHMENT,
    });
    this._dummyDepthView = this._dummyDepthTex.createView();
    this._fbCopyTex = null;
    this._fbCopyView = null;
    this._fbCopyW = 0;
    this._fbCopyH = 0;
    this._depthCopyTex = null;
    this._depthCopyView = null;
    this._depthCopyW = 0;
    this._depthCopyH = 0;
    this._fbBgCache = new Map();

    this._rdpBgl = dev.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "read-only-storage" } },
        { binding: 2, visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT, buffer: { type: "read-only-storage" } },
        { binding: 3, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "float" } },
        { binding: 4, visibility: GPUShaderStage.FRAGMENT, sampler: { type: "filtering" } },
        { binding: 5, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "depth" } },
        { binding: 6, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "read-only-storage" } },
      ],
    });
    this._rdpLayout = dev.createPipelineLayout({ bindGroupLayouts: [this._rdpBgl] });
    this._rebuildRdpBindGroup();

    this._presUniformBuf = dev.createBuffer({
      size: 48,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._rdramFbCap = 640 * 480 * 4;
    this._rdramFbBuf = dev.createBuffer({
      size: this._rdramFbCap,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });

    this._presBgl = dev.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "float" } },
        { binding: 2, visibility: GPUShaderStage.FRAGMENT, sampler: { type: "filtering" } },
        { binding: 3, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "read-only-storage" } },
      ],
    });
    this._presPipeline = dev.createRenderPipeline({
      layout: dev.createPipelineLayout({ bindGroupLayouts: [this._presBgl] }),
      vertex: { module: this._presModule, entryPoint: "vs_present" },
      fragment: {
        module: this._presModule,
        entryPoint: "fs_present",
        targets: [{ format: this._format }],
      },
      primitive: { topology: "triangle-list" },
    });

    // Dedicated linear 1x downsample pipeline targeting rgba8unorm for async RDRAM writeback
    // (CPU-readback effects such as Mario Kart 64's Luigi Raceway jumbotron).
    this._rbUniformBuf = dev.createBuffer({
      size: 48,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    const rbInit = new ArrayBuffer(48);
    new Uint32Array(rbInit, 0, 8).set([1, 320, 240, 320, 320, 240, 0, 0]);
    new Float32Array(rbInit, 32, 4).set([1.0, 1.0, 0.0, 0.0]);
    dev.queue.writeBuffer(this._rbUniformBuf, 0, rbInit);
    this._rbPipeline = dev.createRenderPipeline({
      layout: dev.createPipelineLayout({ bindGroupLayouts: [this._presBgl] }),
      vertex: { module: this._presModule, entryPoint: "vs_present" },
      fragment: {
        module: this._presModule,
        entryPoint: "fs_present",
        targets: [{ format: "rgba8unorm" }],
      },
      primitive: { topology: "triangle-list" },
    });

    this._clearDepthPipeline = dev.createRenderPipeline({
      layout: this._rdpLayout,
      vertex: {
        module: this._rdpModule,
        entryPoint: "vs_main",
        buffers: [this._vertexBufferLayout()],
      },
      fragment: {
        module: this._rdpModule,
        entryPoint: "fs_main",
        targets: [{ format: "rgba8unorm", writeMask: 0 }],
      },
      depthStencil: {
        format: "depth24plus",
        depthWriteEnabled: true,
        depthCompare: "always",
      },
      primitive: { topology: "triangle-list", cullMode: "none" },
    });

    // Pre-warm all 16 RDP pipeline variants asynchronously so gameplay never hitches.
    for (let key = 0; key < 16; key++) {
      this._createPipelineAsync(key);
    }
  }

  _vertexBufferLayout() {
    return {
      arrayStride: N64R_VERTEX_BYTES,
      attributes: [
        { shaderLocation: 0, offset: 0, format: "float32x4" },
        { shaderLocation: 1, offset: 16, format: "float32x4" },
        { shaderLocation: 2, offset: 32, format: "float32x4" },
      ],
    };
  }

  _pipelineDescriptor(key) {
    const zCompare = (key & 1) !== 0;
    const zUpdate = (key & 2) !== 0;
    const blend = (key & 4) !== 0;
    const decal = (key & 8) !== 0;
    const target = { format: "rgba8unorm" };
    if (blend) {
      target.blend = {
        color: { srcFactor: "src-alpha", dstFactor: "one-minus-src-alpha", operation: "add" },
        alpha: { srcFactor: "one", dstFactor: "one-minus-src-alpha", operation: "add" },
      };
    }
    return {
      layout: this._rdpLayout,
      vertex: {
        module: this._rdpModule,
        entryPoint: "vs_main",
        buffers: [this._vertexBufferLayout()],
      },
      fragment: {
        module: this._rdpModule,
        entryPoint: "fs_main",
        targets: [target],
      },
      depthStencil: {
        format: "depth24plus",
        depthWriteEnabled: zUpdate,
        depthCompare: decal ? "always" : zCompare ? "less-equal" : "always",
      },
      primitive: { topology: "triangle-list", cullMode: "none" },
    };
  }

  _createPipelineAsync(key) {
    this._device
      .createRenderPipelineAsync(this._pipelineDescriptor(key))
      .then((pipe) => {
        if (!this._pipelines.has(key)) this._pipelines.set(key, pipe);
      })
      .catch(() => {});
  }

  _getPipeline(key) {
    let pipe = this._pipelines.get(key);
    if (!pipe) {
      pipe = this._device.createRenderPipeline(this._pipelineDescriptor(key));
      this._pipelines.set(key, pipe);
    }
    return pipe;
  }

  _rebuildRdpBindGroup() {
    this._fbBgCache.clear();
    this._rdpBg = this._makeRdpBindGroup(this._dummyView, this._dummyDepthView);
  }

  _makeRdpBindGroup(fbView, depthView) {
    const dv = depthView || this._dummyDepthView;
    const key = fbView === this._dummyView && dv === this._dummyDepthView ? "default" : null;
    if (key && this._fbBgCache.has(key)) return this._fbBgCache.get(key);
    const bg = this._device.createBindGroup({
      layout: this._rdpBgl,
      entries: [
        { binding: 0, resource: { buffer: this._frameUniformBuf } },
        { binding: 1, resource: { buffer: this._tmemBuf } },
        { binding: 2, resource: { buffer: this._drawOpsBuf } },
        { binding: 3, resource: fbView },
        { binding: 4, resource: this._sampler },
        { binding: 5, resource: dv },
        { binding: 6, resource: { buffer: this._lodTilesBuf } },
      ],
    });
    if (key) this._fbBgCache.set(key, bg);
    return bg;
  }

  _ensureDepthCopy(w, h) {
    if (this._depthCopyTex && this._depthCopyW === w && this._depthCopyH === h) return this._depthCopyTex;
    if (this._depthCopyTex) {
      this._depthCopyTex.destroy();
    }
    this._depthCopyW = w;
    this._depthCopyH = h;
    this._depthCopyTex = this._device.createTexture({
      size: [w, h],
      format: "depth24plus",
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
    });
    this._depthCopyView = this._depthCopyTex.createView();
    return this._depthCopyTex;
  }

  _ensureFbCopy(w, h) {
    if (this._fbCopyTex && this._fbCopyW === w && this._fbCopyH === h) return this._fbCopyTex;
    if (this._fbCopyTex) {
      this._fbBgCache.delete(this._fbCopyView);
      this._fbCopyTex.destroy();
    }
    this._fbCopyW = w;
    this._fbCopyH = h;
    this._fbCopyTex = this._device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
    });
    this._fbCopyView = this._fbCopyTex.createView();
    return this._fbCopyTex;
  }

  _resetTargets() {
    for (const t of this._targets.values()) {
      this._fbBgCache.delete(t.view);
      t.tex.destroy();
      if (t.depthTex) t.depthTex.destroy();
    }
    this._targets.clear();
  }

  _ensureDepth(w, h) {
    if (this._depthTex && this._depthW >= w && this._depthH >= h) return;
    if (this._depthTex) this._depthTex.destroy();
    this._depthW = Math.max(w, this._depthW, 320);
    this._depthH = Math.max(h, this._depthH, 240);
    this._depthTex = this._device.createTexture({
      size: [this._depthW, this._depthH],
      format: "depth24plus",
      usage: GPUTextureUsage.RENDER_ATTACHMENT,
    });
    this._depthView = this._depthTex.createView();
  }

  _getOrCreateTarget(dramAddr, w1x, h1x, scale) {
    const pw = Math.max(1, w1x * scale);
    const ph = Math.max(1, h1x * scale);
    let entry = this._targets.get(dramAddr);
    if (entry && entry.pw === pw && entry.ph === ph) {
      return entry;
    }
    if (entry) {
      this._fbBgCache.delete(entry.view);
      entry.tex.destroy();
      if (entry.depthTex) entry.depthTex.destroy();
    }
    const tex = this._device.createTexture({
      size: [pw, ph],
      format: "rgba8unorm",
      usage:
        GPUTextureUsage.RENDER_ATTACHMENT |
        GPUTextureUsage.TEXTURE_BINDING |
        GPUTextureUsage.COPY_SRC,
    });
    entry = { dramAddr, w1x, h1x, pw, ph, bpp: 2, tex, view: tex.createView(), cleared: false };
    this._targets.set(dramAddr, entry);
    return entry;
  }

  setFeedbackHandler(fn) {
    this._onFeedback = typeof fn === "function" ? fn : null;
  }

  _ensureReadback(w, h) {
    const dev = this._device;
    const rowStride = (w * 4 + 255) & ~255;
    const needed = rowStride * h;
    if (!this._rbTex || this._rbW !== w || this._rbH !== h) {
      if (this._rbTex) this._rbTex.destroy();
      this._rbW = w;
      this._rbH = h;
      this._rbTex = dev.createTexture({
        size: [w, h],
        format: "rgba8unorm",
        usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.COPY_SRC,
      });
      this._rbView = this._rbTex.createView();
    }
    if (!this._rbStagingBuf || this._rbStagingCap < needed) {
      if (this._rbStagingBuf) this._rbStagingBuf.destroy();
      this._rbStagingCap = Math.max(needed, 320 * 240 * 4);
      this._rbStagingBuf = dev.createBuffer({
        size: this._rbStagingCap,
        usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ,
      });
    }
    return rowStride;
  }

  _findViTarget(viOrigin, viStride) {
    if (this._targets.has(viOrigin)) return this._targets.get(viOrigin);
    let best = null;
    let bestDiff = viStride * 8 + 1;
    for (const [addr, entry] of this._targets) {
      if (viOrigin >= addr && viOrigin - addr < bestDiff) {
        bestDiff = viOrigin - addr;
        best = entry;
      }
    }
    return best;
  }

  resize() {}

  present(packet) {
    const packetBytes = packet?.bytes ?? packet;
    const p = parseN64rPacket(packetBytes);
    const dev = this._device;

    if (p.resetTargets || p.scale !== this._scale) {
      this._resetTargets();
      this._scale = p.scale;
    }

    // 1. Upload dirty 4 KiB TMEM cache slots.
    for (const up of p.tmemUploads) {
      if (up.slot < TMEM_CACHE_SLOTS) {
        dev.queue.writeBuffer(this._tmemBuf, up.slot * TMEM_BYTES, up.data);
      }
    }

    // 2. Upload draw ops and vertices.
    if (p.drawOpsBytes.byteLength > this._drawOpsCap) {
      this._drawOpsBuf.destroy();
      this._drawOpsCap = Math.max(this._drawOpsCap * 2, p.drawOpsBytes.byteLength);
      this._drawOpsBuf = dev.createBuffer({
        size: this._drawOpsCap,
        usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
      });
      this._rebuildRdpBindGroup();
    }
    if (p.drawOpsBytes.byteLength > 0) {
      dev.queue.writeBuffer(this._drawOpsBuf, 0, p.drawOpsBytes);
    }

    if (p.vertsBytes.byteLength > this._vertsCap) {
      this._vertsBuf.destroy();
      this._vertsCap = Math.max(this._vertsCap * 2, p.vertsBytes.byteLength);
      this._vertsBuf = dev.createBuffer({
        size: this._vertsCap,
        usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
      });
    }
    if (p.vertsBytes.byteLength > 0) {
      dev.queue.writeBuffer(this._vertsBuf, 0, p.vertsBytes);
    }

    if (p.lodTilesBytes.byteLength > this._lodTilesCap) {
      this._lodTilesBuf.destroy();
      this._lodTilesCap = Math.max(this._lodTilesCap * 2, p.lodTilesBytes.byteLength);
      this._lodTilesBuf = dev.createBuffer({
        size: this._lodTilesCap,
        usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
      });
      this._rebuildRdpBindGroup();
    }
    if (p.lodTilesBytes.byteLength > 0) {
      dev.queue.writeBuffer(this._lodTilesBuf, 0, p.lodTilesBytes);
    }

    // 3. Ensure all referenced targets and a shared depth buffer of matching size exist.
    let maxW = p.outW;
    let maxH = p.outH;
    const frameTargets = [];
    let rbTarget = null;
    for (const td of p.targets) {
      const t = this._getOrCreateTarget(td.dramAddr, td.width, td.height, p.scale);
      t.bpp = ((td.formatSize >>> 4) & 3) === 3 ? 4 : 2;
      frameTargets.push(t);
      if (t.w1x >= 160 && t.h1x >= 120) {
        rbTarget = t;
      }
      if (t.pw > maxW) maxW = t.pw;
      if (t.ph > maxH) maxH = t.ph;
    }
    this._ensureDepth(maxW, maxH);

    // 4. Execute RDP draw ops grouped by target.
    const enc = dev.createCommandEncoder();
    let curTarget = null;
    let pass = null;
    let curPipe = null;

    const getTargetDepthView = (target) => {
      if (!target.depthTex || target.depthW !== target.pw || target.depthH !== target.ph) {
        if (target.depthTex) target.depthTex.destroy();
        target.depthTex = dev.createTexture({
          size: [target.pw, target.ph],
          format: "depth24plus",
          usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.COPY_SRC,
        });
        target.depthView = target.depthTex.createView();
        target.depthW = target.pw;
        target.depthH = target.ph;
        target.depthCleared = false;
      }
      return target.depthView;
    };

    // Track current active color target for depth clears (since N64 shares one depth buffer across targets).
    let activeColorTarget = frameTargets.length > 0 ? frameTargets[0] : null;
    const ops = p.drawOpsU32;
    let uniformNeedsSubmit = false;
    // Because WebGPU `queue.writeBuffer` applies BEFORE the command encoder submits, if multiple
    // targets with different dimensions occur in one frame we flush per target dimension change.
    let activeEnc = enc;

    let curBg = null;

    const flushAndBegin = (target) => {
      if (pass && curTarget === target) return;
      if (pass) {
        pass.end();
        pass = null;
        curPipe = null;
        curBg = null;
      }
      if (curTarget && (curTarget.w1x !== target.w1x || curTarget.h1x !== target.h1x) && uniformNeedsSubmit) {
        dev.queue.submit([activeEnc.finish()]);
        activeEnc = dev.createCommandEncoder();
      }
      const depthView = getTargetDepthView(target);
      const colorLoad = target.cleared ? "load" : "clear";
      const depthLoad = target.depthCleared ? "load" : "clear";
      target.cleared = true;
      target.depthCleared = true;
      dev.queue.writeBuffer(
        this._frameUniformBuf,
        0,
        new Float32Array([target.w1x, target.h1x, p.scale, 0]),
      );
      uniformNeedsSubmit = true;
      pass = activeEnc.beginRenderPass({
        colorAttachments: [
          {
            view: target.view,
            loadOp: colorLoad,
            storeOp: "store",
            clearValue: { r: 0, g: 0, b: 0, a: 1 },
          },
        ],
        depthStencilAttachment: {
          view: depthView,
          depthLoadOp: depthLoad,
          depthStoreOp: "store",
          depthClearValue: 1.0,
        },
      });
      pass.setBindGroup(0, this._rdpBg);
      curBg = this._rdpBg;
      pass.setVertexBuffer(0, this._vertsBuf);
      pass.setViewport(0, 0, target.pw, target.ph, 0, 1);
      curTarget = target;
    };

    for (let i = 0; i < p.drawOpCount; i++) {
      const base = i * 28;
      const opKind = ops[base + 0];
      const targetIdx = ops[base + 1];
      const firstVertex = ops[base + 2];
      const vertexCount = ops[base + 3];
      const flags = ops[base + 5];
      const sc0 = ops[base + 6];
      const sc1 = ops[base + 7];
      const fbTexIdx = ops[base + 26];

      let target = null;
      if (opKind === OP_CLEAR_DEPTH) {
        // Associate depth clear with the next color draw's target (handles start-of-frame Z-clear).
        for (let j = i + 1; j < p.drawOpCount; j++) {
          if (ops[j * 28] !== OP_CLEAR_DEPTH) {
            target = frameTargets[ops[j * 28 + 1]] || null;
            break;
          }
        }
        if (!target) target = activeColorTarget;
        if (!target) continue;
        for (const ft of frameTargets) {
          if (ft !== curTarget && ft !== target) ft.depthCleared = false;
        }
      } else {
        target = frameTargets[targetIdx];
        if (!target) continue;
        activeColorTarget = target;
      }

      // If sampling from a GPU color framebuffer (e.g. MK64 jumbotron) or executing a coplanar
      // Z_MODE_DEC decal draw, snapshot the color/depth attachment before opening the pass.
      let wantFbView = this._dummyView;
      let wantDepthView = this._dummyDepthView;
      const isDecal = opKind !== OP_CLEAR_DEPTH && (flags & DRAW_FLAG_Z_DECAL) !== 0;
      if (opKind !== OP_CLEAR_DEPTH && (flags & DRAW_FLAG_FB_TEX0) !== 0) {
        const srcFb = frameTargets[fbTexIdx];
        if (srcFb) {
          if (srcFb === target) {
            if (pass) {
              pass.end();
              pass = null;
              curPipe = null;
              curBg = null;
            }
            const dstCopy = this._ensureFbCopy(srcFb.pw, srcFb.ph);
            activeEnc.copyTextureToTexture(
              { texture: srcFb.tex },
              { texture: dstCopy },
              [srcFb.pw, srcFb.ph, 1],
            );
            wantFbView = this._fbCopyView;
          } else {
            wantFbView = srcFb.view;
          }
        }
      }
      if (isDecal) {
        if (pass) {
          pass.end();
          pass = null;
          curPipe = null;
          curBg = null;
        }
        getTargetDepthView(target);
        if (!target.depthCleared) {
          const clrPass = activeEnc.beginRenderPass({
            colorAttachments: [
              {
                view: target.view,
                loadOp: target.cleared ? "load" : "clear",
                storeOp: "store",
                clearValue: { r: 0, g: 0, b: 0, a: 1 },
              },
            ],
            depthStencilAttachment: {
              view: target.depthView,
              depthLoadOp: "clear",
              depthStoreOp: "store",
              depthClearValue: 1.0,
            },
          });
          clrPass.end();
          target.cleared = true;
          target.depthCleared = true;
        }
        const dstDepth = this._ensureDepthCopy(target.pw, target.ph);
        activeEnc.copyTextureToTexture(
          { texture: target.depthTex },
          { texture: dstDepth },
          [target.pw, target.ph, 1],
        );
        wantDepthView = this._depthCopyView;
      }
      const wantBg =
        wantFbView === this._dummyView && wantDepthView === this._dummyDepthView
          ? this._rdpBg
          : this._makeRdpBindGroup(wantFbView, wantDepthView);

      flushAndBegin(target);
      if (wantBg !== curBg) {
        pass.setBindGroup(0, wantBg);
        curBg = wantBg;
      }

      const sx0 = Math.max(0, Math.min(target.pw, (sc0 & 0xFFFF) * p.scale));
      const sy0 = Math.max(0, Math.min(target.ph, (sc0 >>> 16) * p.scale));
      const sx1 = Math.max(sx0, Math.min(target.pw, (sc1 & 0xFFFF) * p.scale));
      const sy1 = Math.max(sy0, Math.min(target.ph, (sc1 >>> 16) * p.scale));
      if (sx1 <= sx0 || sy1 <= sy0) continue;
      pass.setScissorRect(sx0, sy0, sx1 - sx0, sy1 - sy0);

      let pipe;
      if (opKind === OP_CLEAR_DEPTH) {
        pipe = this._clearDepthPipeline;
      } else {
        const key =
          ((flags & DRAW_FLAG_Z_COMPARE) !== 0 ? 1 : 0) |
          ((flags & DRAW_FLAG_Z_UPDATE) !== 0 ? 2 : 0) |
          ((flags & DRAW_FLAG_ALPHA_BLEND) !== 0 ? 4 : 0) |
          ((flags & DRAW_FLAG_Z_DECAL) !== 0 ? 8 : 0);
        pipe = this._getPipeline(key);
      }
      if (pipe !== curPipe) {
        pass.setPipeline(pipe);
        curPipe = pipe;
      }
      pass.draw(vertexCount, 1, firstVertex, i);
    }

    if (pass) {
      pass.end();
      pass = null;
    }

    // 5. VI Present pass to canvas swapchain.
    if (this._canvas.width !== p.outW || this._canvas.height !== p.outH) {
      this._canvas.width = p.outW;
      this._canvas.height = p.outH;
    }

    let presMode = 0;
    let srcView = this._dummyView;
    let uvScaleX = 1.0;
    let uvScaleY = 1.0;
    let uvOffX = 0.0;
    let uvOffY = 0.0;
    if (!p.viBlank) {
      if (p.viFromRdram && p.rdramFb && p.rdramFb.byteLength > 0) {
        presMode = p.vi32bpp ? 3 : 2;
        uvOffX = p.viXOff || 0;
        if (p.rdramFb.byteLength > this._rdramFbCap) {
          this._rdramFbBuf.destroy();
          this._rdramFbCap = Math.max(this._rdramFbCap * 2, p.rdramFb.byteLength);
          this._rdramFbBuf = dev.createBuffer({
            size: this._rdramFbCap,
            usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
          });
        }
        dev.queue.writeBuffer(this._rdramFbBuf, 0, p.rdramFb);
      } else {
        const viTarget = this._findViTarget(p.viOrigin, p.viStride);
        if (viTarget) {
          presMode = 1;
          srcView = viTarget.view;
          const bpp = p.vi32bpp ? 4 : 2;
          const fbRowBytes = Math.max(1, viTarget.w1x * bpp);
          const rowStep = Math.max(1, Math.round(p.viStride / Math.max(1, viTarget.w1x)));
          const yOff = Math.floor(Math.max(0, p.viOrigin - viTarget.dramAddr) / fbRowBytes);
          uvOffX = Math.min(0.25, (p.viXOff || 0) / Math.max(1, viTarget.w1x));
          uvOffY = Math.min(0.25, yOff / Math.max(1, viTarget.h1x));
          uvScaleX = Math.min(1.0 - uvOffX, p.viWidth / Math.max(1, viTarget.w1x));
          uvScaleY = Math.min(1.0 - uvOffY, (p.viHeight * rowStep) / Math.max(1, viTarget.h1x));
        }
      }
    }

    const presData = new ArrayBuffer(48);
    new Uint32Array(presData, 0, 8).set([
      presMode, p.viWidth, p.viHeight, p.viStride, p.outW, p.outH, p.fxaa ? 1 : 0, p.viGamma ? 1 : 0,
    ]);
    new Float32Array(presData, 32, 4).set([uvScaleX, uvScaleY, uvOffX, uvOffY]);
    dev.queue.writeBuffer(this._presUniformBuf, 0, presData);
    const presBg = dev.createBindGroup({
      layout: this._presBgl,
      entries: [
        { binding: 0, resource: { buffer: this._presUniformBuf } },
        { binding: 1, resource: srcView },
        { binding: 2, resource: this._sampler },
        { binding: 3, resource: { buffer: this._rdramFbBuf } },
      ],
    });

    const swapView = this._gpuContext.getCurrentTexture().createView();
    const presPass = activeEnc.beginRenderPass({
      colorAttachments: [
        {
          view: swapView,
          loadOp: "clear",
          storeOp: "store",
          clearValue: { r: 0, g: 0, b: 0, a: 1 },
        },
      ],
    });
    presPass.setPipeline(this._presPipeline);
    presPass.setBindGroup(0, presBg);
    presPass.setViewport(0, 0, p.outW, p.outH, 0, 1);
    presPass.draw(3);
    presPass.end();

    // 6. Optional non-blocking 1x linear downsample + async GPU->RDRAM writeback (`"N64F"`) so
    // CPU-readback effects (e.g. Mario Kart 64's Luigi Raceway jumbotron) receive rendered pixels.
    let rbJob = null;
    if (this._onFeedback && !this._rbInFlight && rbTarget && !p.viBlank && !p.viFromRdram) {
      const rw = rbTarget.w1x;
      const rh = rbTarget.h1x;
      const rbStride = this._ensureReadback(rw, rh);
      const rbBg = dev.createBindGroup({
        layout: this._presBgl,
        entries: [
          { binding: 0, resource: { buffer: this._rbUniformBuf } },
          { binding: 1, resource: rbTarget.view },
          { binding: 2, resource: this._sampler },
          { binding: 3, resource: { buffer: this._rdramFbBuf } },
        ],
      });
      const rbPass = activeEnc.beginRenderPass({
        colorAttachments: [
          {
            view: this._rbView,
            loadOp: "clear",
            storeOp: "store",
            clearValue: { r: 0, g: 0, b: 0, a: 1 },
          },
        ],
      });
      rbPass.setPipeline(this._rbPipeline);
      rbPass.setBindGroup(0, rbBg);
      rbPass.setViewport(0, 0, rw, rh, 0, 1);
      rbPass.draw(3);
      rbPass.end();
      activeEnc.copyTextureToBuffer(
        { texture: this._rbTex },
        { buffer: this._rbStagingBuf, bytesPerRow: rbStride, rowsPerImage: rh },
        { width: rw, height: rh },
      );
      rbJob = { dramAddr: rbTarget.dramAddr, w: rw, h: rh, bpp: rbTarget.bpp || 2, stride: rbStride };
    }

    dev.queue.submit([activeEnc.finish()]);

    if (rbJob) {
      this._rbInFlight = true;
      const buf = this._rbStagingBuf;
      buf
        .mapAsync(GPUMapMode.READ, 0, rbJob.stride * rbJob.h)
        .then(() => {
          if (this._destroyed) {
            try { buf.unmap(); } catch {}
            return;
          }
          const mapped = new Uint8Array(buf.getMappedRange(0, rbJob.stride * rbJob.h));
          const payload = packN64FbPayload(
            rbJob.dramAddr,
            rbJob.w,
            rbJob.h,
            rbJob.bpp,
            mapped,
            rbJob.stride,
            false,
            this._rbPayload,
          );
          this._rbPayload = payload.buffer === this._rbPayload?.buffer ? this._rbPayload : new Uint8Array(payload.buffer);
          buf.unmap();
          this._rbInFlight = false;
          this._onFeedback?.("N64F", payload);
        })
        .catch(() => {
          this._rbInFlight = false;
        });
    }

    return {
      outWidth: p.outW,
      outHeight: p.outH,
      scale: p.scale,
      summary: p.viBlank
        ? "VI blank"
        : p.viFromRdram
          ? `RDRAM ${p.viWidth}x${p.viHeight}`
          : `${p.drawOpCount} ops, ${p.vertexCount / 3 | 0} tris, ${p.scale}x`,
    };
  }

  destroy() {
    this._destroyed = true;
    for (const t of this._targets.values()) {
      t.tex.destroy();
      if (t.depthTex) t.depthTex.destroy();
    }
    this._targets.clear();
    if (this._depthTex) this._depthTex.destroy();
    for (const b of [
      this._frameUniformBuf,
      this._tmemBuf,
      this._drawOpsBuf,
      this._vertsBuf,
      this._lodTilesBuf,
      this._presUniformBuf,
      this._rbUniformBuf,
      this._rbStagingBuf,
      this._rdramFbBuf,
    ]) {
      if (b) b.destroy();
    }
    if (this._rbTex) this._rbTex.destroy();
    if (this._dummyTex) this._dummyTex.destroy();
    if (this._dummyDepthTex) this._dummyDepthTex.destroy();
    if (this._fbCopyTex) this._fbCopyTex.destroy();
    if (this._depthCopyTex) this._depthCopyTex.destroy();
    this._fbBgCache.clear();
  }
}

// ============================================================================
// WebGL2 Renderer (GLSL ES 3.00)
// ============================================================================

const GLSL_RDP_VS = `#version 300 es
precision highp float;
precision highp int;

layout(location = 0) in vec4 a_pos_z;
layout(location = 1) in vec4 a_color;
layout(location = 2) in vec4 a_stw;

uniform vec2 u_target_size;
uniform uvec4 u_op[7];

out vec4 v_color;
out vec3 v_stw;

void main() {
  uint op_kind = u_op[0].x;
  uint flags = u_op[1].y;
  uint prim_lod_z = u_op[3].w;

  float nx = (a_pos_z.x / max(u_target_size.x, 1.0)) * 2.0 - 1.0;
  float ny = 1.0 - (a_pos_z.y / max(u_target_size.y, 1.0)) * 2.0;
  float z = a_pos_z.z;
  if ((flags & (1u << 12u)) != 0u) {
    z = float((prim_lod_z >> 16u) & 0x7FFFu) / 32768.0;
  }
  if (op_kind == 1u) {
    z = 1.0;
  }
  gl_Position = vec4(nx, ny, clamp(z, 0.0, 1.0) * 2.0 - 1.0, 1.0);
  v_color = a_color;
  v_stw = a_stw.xyz;
}
`;

const GLSL_RDP_FS = `#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;

uniform usampler2D u_tmem;
uniform sampler2D u_fb_tex;
uniform float u_scale;
uniform uvec4 u_op[7];
uniform uvec4 u_lod_tiles[8];

in vec4 v_color;
in vec3 v_stw;
out vec4 fragColor;

vec4 unpack_rgba8(uint c) {
  return vec4(
    float((c >> 24u) & 0xFFu) / 255.0,
    float((c >> 16u) & 0xFFu) / 255.0,
    float((c >> 8u) & 0xFFu) / 255.0,
    float(c & 0xFFu) / 255.0
  );
}

uint read_tmem_u8(uint slot, uint addr) {
  uint a = addr & 0xFFFu;
  uint word = texelFetch(u_tmem, ivec2(int(a >> 2u), int(slot)), 0).r;
  return (word >> ((a & 3u) * 8u)) & 0xFFu;
}

vec4 decode_tlut(uint slot, uint idx, bool ia16) {
  uint addr = (0x800u + (idx & 0xFFu) * 8u) & 0xFF8u;
  uint hi = read_tmem_u8(slot, addr);
  uint lo = read_tmem_u8(slot, addr + 1u);
  if (ia16) {
    float i = float(hi) / 255.0;
    float a = float(lo) / 255.0;
    return vec4(i, i, i, a);
  }
  uint px = (hi << 8u) | lo;
  return vec4(
    float((px >> 11u) & 31u) / 31.0,
    float((px >> 6u) & 31u) / 31.0,
    float((px >> 1u) & 31u) / 31.0,
    float(px & 1u)
  );
}

uint wrap_coord(int c_in, uint cm, uint mask, int max_c, bool is_copy) {
  int c = c_in;
  if (((cm & 2u) != 0u) || (mask == 0u && !is_copy)) {
    c = clamp(c, 0, max(max_c, 0));
  }
  if (mask > 0u) {
    int m = 1 << int(min(mask, 10u));
    int mb = m - 1;
    if ((cm & 1u) != 0u) {
      if ((c & m) != 0) c = mb - (c & mb);
      else c = c & mb;
    } else {
      c = c & mb;
    }
  } else {
    c = max(c, 0);
  }
  return uint(c);
}

vec4 fetch_texel(uint slot, uvec4 tile, int iu_raw, int iv_raw, bool tlut_en, bool tlut_ia16, bool is_copy) {
  uint fmt = tile.x & 7u;
  uint sz = (tile.x >> 3u) & 3u;
  uint line = (tile.x >> 5u) & 0x1FFu;
  uint tmem = (tile.x >> 14u) & 0x1FFu;
  uint pal = (tile.x >> 23u) & 0xFu;

  uint cm_s = tile.y & 3u;
  uint mask_s = (tile.y >> 2u) & 0xFu;
  uint cm_t = (tile.y >> 10u) & 3u;
  uint mask_t = (tile.y >> 12u) & 0xFu;

  int uls = int(tile.z & 0xFFFu);
  int ult = int((tile.z >> 16u) & 0xFFFu);
  int lrs = int(tile.w & 0xFFFu);
  int lrt = int((tile.w >> 16u) & 0xFFFu);
  int max_s = max(0, (lrs - uls) >> 2);
  int max_t = max(0, (lrt - ult) >> 2);

  uint iu = wrap_coord(iu_raw, cm_s, mask_s, max_s, is_copy);
  uint iv = wrap_coord(iv_raw, cm_t, mask_t, max_t, is_copy);

  uint tmem_row = tmem * 8u + iv * line * 8u;
  uint xor_odd = (iv & 1u) << 2u;

  if (sz == 0u) {
    uint addr = (tmem_row + (iu >> 1u)) ^ xor_odd;
    uint b = read_tmem_u8(slot, addr);
    uint nib = ((iu & 1u) == 0u) ? (b >> 4u) : (b & 0xFu);
    if (fmt == 2u || tlut_en) {
      return decode_tlut(slot, (pal << 4u) | nib, tlut_ia16);
    } else if (fmt == 3u) {
      float i = float(nib >> 1u) / 7.0;
      return vec4(i, i, i, float(nib & 1u));
    } else {
      float i = float(nib) / 15.0;
      return vec4(i, i, i, i);
    }
  } else if (sz == 1u) {
    uint addr = (tmem_row + iu) ^ xor_odd;
    uint b = read_tmem_u8(slot, addr);
    if (fmt == 2u || tlut_en) {
      return decode_tlut(slot, b, tlut_ia16);
    } else if (fmt == 3u) {
      float i = float(b >> 4u) / 15.0;
      float a = float(b & 0xFu) / 15.0;
      return vec4(i, i, i, a);
    } else {
      float i = float(b) / 255.0;
      return vec4(i, i, i, i);
    }
  } else if (sz == 2u) {
    uint addr = (tmem_row + iu * 2u) ^ xor_odd;
    uint b0 = read_tmem_u8(slot, addr);
    uint b1 = read_tmem_u8(slot, addr + 1u);
    if (fmt == 3u) {
      float i = float(b0) / 255.0;
      float a = float(b1) / 255.0;
      return vec4(i, i, i, a);
    } else {
      uint px = (b0 << 8u) | b1;
      return vec4(
        float((px >> 11u) & 31u) / 31.0,
        float((px >> 6u) & 31u) / 31.0,
        float((px >> 1u) & 31u) / 31.0,
        float(px & 1u)
      );
    }
  } else {
    uint lo_addr = ((tmem_row + iu * 2u) ^ xor_odd) & 0x7FFu;
    float r = float(read_tmem_u8(slot, lo_addr)) / 255.0;
    float g = float(read_tmem_u8(slot, (lo_addr + 1u) & 0x7FFu)) / 255.0;
    float b = float(read_tmem_u8(slot, 0x800u | lo_addr)) / 255.0;
    float a = float(read_tmem_u8(slot, 0x800u | ((lo_addr + 1u) & 0x7FFu))) / 255.0;
    return vec4(r, g, b, a);
  }
}

float shift_st(float coord, uint shift) {
  if (shift == 0u) return coord;
  if (shift <= 10u) return coord / float(1u << shift);
  return coord * float(1u << (16u - shift));
}

vec4 sample_tile(uint slot, uvec4 tile, float s_in, float t_in, bool bilerp, bool tlut_en, bool tlut_ia16, bool is_copy) {
  if (slot >= 1024u) return vec4(1.0);
  uint shift_s = (tile.y >> 6u) & 0xFu;
  uint shift_t = (tile.y >> 16u) & 0xFu;
  float uls = float(tile.z & 0xFFFu) * 0.25;
  float ult = float((tile.z >> 16u) & 0xFFFu) * 0.25;
  float u = roundEven((shift_st(s_in, shift_s) - uls) * 128.0) / 128.0;
  float v = roundEven((shift_st(t_in, shift_t) - ult) * 128.0) / 128.0;

  if (!bilerp) {
    return fetch_texel(slot, tile, int(floor(u)), int(floor(v)), tlut_en, tlut_ia16, is_copy);
  }
  int iu = int(floor(u));
  int iv = int(floor(v));
  float fx = fract(u);
  float fy = fract(v);
  vec4 c10 = fetch_texel(slot, tile, iu + 1, iv, tlut_en, tlut_ia16, is_copy);
  vec4 c01 = fetch_texel(slot, tile, iu, iv + 1, tlut_en, tlut_ia16, is_copy);
  if (fx + fy <= 1.0) {
    vec4 c00 = fetch_texel(slot, tile, iu, iv, tlut_en, tlut_ia16, is_copy);
    return c00 + fx * (c10 - c00) + fy * (c01 - c00);
  } else {
    vec4 c11 = fetch_texel(slot, tile, iu + 1, iv + 1, tlut_en, tlut_ia16, is_copy);
    return c11 + (1.0 - fx) * (c01 - c11) + (1.0 - fy) * (c10 - c11);
  }
}

vec4 sample_fb_tile(uvec4 tile, uint fb_origin, float s_in, float t_in, bool bilerp) {
  uint shift_s = (tile.y >> 6u) & 0xFu;
  uint shift_t = (tile.y >> 16u) & 0xFu;
  float uls = float(tile.z & 0xFFFu) * 0.25;
  float ult = float((tile.z >> 16u) & 0xFFFu) * 0.25;
  float lrs = float(tile.w & 0xFFFu) * 0.25;
  float lrt = float((tile.w >> 16u) & 0xFFFu) * 0.25;
  float u = shift_st(s_in, shift_s) - uls;
  float v = shift_st(t_in, shift_t) - ult;
  if (lrs > uls) u = clamp(u, 0.0, lrs - uls);
  if (lrt > ult) v = clamp(v, 0.0, lrt - ult);
  float src_x = float(fb_origin & 0xFFFFu);
  float src_y = float(fb_origin >> 16u);
  vec2 fb_1x = max(vec2(textureSize(u_fb_tex, 0)) / max(u_scale, 1.0), vec2(1.0));
  float half_off = bilerp ? 0.5 : 0.0;
  vec2 uv = clamp(vec2(src_x + u + half_off, src_y + v + half_off) / fb_1x, vec2(0.0), vec2(1.0));
  // WebGL2 FBO textures are bottom-up (y=0 at top of N64 target is v=1.0).
  vec4 c = texture(u_fb_tex, vec2(uv.x, 1.0 - uv.y));
  return vec4(c.rgb, 1.0);
}

vec3 cc_rgb_a(uint sel, vec4 comb, vec4 t0, vec4 t1, vec4 prim, vec4 shade, vec4 env, float noise) {
  if (sel == 0u) return comb.rgb;
  if (sel == 1u) return t0.rgb;
  if (sel == 2u) return t1.rgb;
  if (sel == 3u) return prim.rgb;
  if (sel == 4u) return shade.rgb;
  if (sel == 5u) return env.rgb;
  if (sel == 6u) return vec3(1.0);
  if (sel == 7u) return vec3(noise);
  return vec3(0.0);
}

vec3 cc_rgb_b(uint sel, vec4 comb, vec4 t0, vec4 t1, vec4 prim, vec4 shade, vec4 env) {
  if (sel == 0u) return comb.rgb;
  if (sel == 1u) return t0.rgb;
  if (sel == 2u) return t1.rgb;
  if (sel == 3u) return prim.rgb;
  if (sel == 4u) return shade.rgb;
  if (sel == 5u) return env.rgb;
  return vec3(0.0);
}

vec3 cc_rgb_c(uint sel, vec4 comb, vec4 t0, vec4 t1, vec4 prim, vec4 shade, vec4 env, float prim_lod, float lod_frac) {
  if (sel == 0u) return comb.rgb;
  if (sel == 1u) return t0.rgb;
  if (sel == 2u) return t1.rgb;
  if (sel == 3u) return prim.rgb;
  if (sel == 4u) return shade.rgb;
  if (sel == 5u) return env.rgb;
  if (sel == 7u) return vec3(comb.a);
  if (sel == 8u) return vec3(t0.a);
  if (sel == 9u) return vec3(t1.a);
  if (sel == 10u) return vec3(prim.a);
  if (sel == 11u) return vec3(shade.a);
  if (sel == 12u) return vec3(env.a);
  if (sel == 13u) return vec3(lod_frac);
  if (sel == 14u) return vec3(prim_lod);
  return vec3(0.0);
}

vec3 cc_rgb_d(uint sel, vec4 comb, vec4 t0, vec4 t1, vec4 prim, vec4 shade, vec4 env) {
  if (sel == 0u) return comb.rgb;
  if (sel == 1u) return t0.rgb;
  if (sel == 2u) return t1.rgb;
  if (sel == 3u) return prim.rgb;
  if (sel == 4u) return shade.rgb;
  if (sel == 5u) return env.rgb;
  if (sel == 6u) return vec3(1.0);
  return vec3(0.0);
}

float cc_a_abd(uint sel, vec4 comb, vec4 t0, vec4 t1, vec4 prim, vec4 shade, vec4 env) {
  if (sel == 0u) return comb.a;
  if (sel == 1u) return t0.a;
  if (sel == 2u) return t1.a;
  if (sel == 3u) return prim.a;
  if (sel == 4u) return shade.a;
  if (sel == 5u) return env.a;
  if (sel == 6u) return 1.0;
  return 0.0;
}

float cc_a_c(uint sel, vec4 t0, vec4 t1, vec4 prim, vec4 shade, vec4 env, float prim_lod, float lod_frac) {
  if (sel == 0u) return lod_frac;
  if (sel == 1u) return t0.a;
  if (sel == 2u) return t1.a;
  if (sel == 3u) return prim.a;
  if (sel == 4u) return shade.a;
  if (sel == 5u) return env.a;
  if (sel == 6u) return prim_lod;
  return 0.0;
}

vec4 cc_wrap(vec4 v, vec4 lo, vec4 hi) {
  vec4 rng = hi - lo;
  v += rng * step(v, lo);
  return v - rng * step(hi, v);
}

vec3 bl_pm(uint sel, vec3 cur, vec3 bl_rgb, vec3 fog_rgb) {
  if (sel == 0u) return cur;
  if (sel == 2u) return bl_rgb;
  if (sel == 3u) return fog_rgb;
  return vec3(1.0);
}

float bl_a(uint sel, float comb_a, float fog_a, float shade_a) {
  if (sel == 0u) return comb_a;
  if (sel == 1u) return fog_a;
  if (sel == 2u) return shade_a;
  return 0.0;
}

float bl_b(uint sel, float a) {
  if (sel == 0u) return 1.0 - a;
  if (sel == 3u) return 0.0;
  return 1.0;
}

void main() {
  uint op_kind = u_op[0].x;
  if (op_kind == 1u) {
    fragColor = vec4(0.0);
    return;
  }
  uint tmem_slot = u_op[1].x;
  uint flags = u_op[1].y;
  uint cycle_type = flags & 3u;
  if (cycle_type == 3u) {
    fragColor = unpack_rgba8(u_op[3].z);
    return;
  }

  bool textured = (flags & (1u << 13u)) != 0u;
  bool persp = (flags & (1u << 2u)) != 0u;
  bool tlut_en = (flags & (1u << 3u)) != 0u;
  bool tlut_ia16 = (flags & (1u << 4u)) != 0u;
  bool bilerp = ((flags & (1u << 5u)) != 0u) && (cycle_type < 2u);
  bool use_tile1 = (flags & (1u << 14u)) != 0u;
  bool is_copy = cycle_type == 2u;

  float s = v_stw.x;
  float t = v_stw.y;
  if (persp) {
    float w = abs(v_stw.z) < 1e-6 ? 1.0 : v_stw.z;
    s /= w;
    t /= w;
  }

  uint om_hi = u_op[6].x;
  uint om_lo = u_op[6].y;
  bool lod_en = (om_hi & (1u << 16u)) != 0u;
  float lod_frac = 1.0;
  uint t0_idx = 0u;
  uint t1_idx = 1u;
  if (lod_en) {
    uint max_lvl = (u_op[3].w >> 13u) & 7u;
    vec2 st_v = vec2(s, t);
    vec2 step_v = max(abs(dFdx(st_v)), abs(dFdy(st_v))) * u_scale;
    float dist = max(step_v.x, step_v.y);
    bool sharpen = (om_hi & (1u << 17u)) != 0u;
    bool detail = (om_hi & (1u << 18u)) != 0u;
    float min_lod = float((u_op[3].w >> 8u) & 0x1Fu) / 32.0;
    if (dist < 1.0) {
      if (detail) {
        t0_idx = 0u;
        t1_idx = 1u;
        lod_frac = clamp(max(dist, min_lod), 0.0, 1.0);
      } else if (sharpen) {
        t0_idx = 0u;
        t1_idx = 0u;
        lod_frac = clamp(max(dist, min_lod), 0.0, 1.0);
      } else {
        t0_idx = 0u;
        t1_idx = 0u;
        lod_frac = 0.0;
      }
    } else {
      uint lvl_u = uint(floor(log2(dist)));
      uint base_off = detail ? 1u : 0u;
      if (lvl_u >= max_lvl) {
        t0_idx = min(base_off + max_lvl, 7u);
        t1_idx = t0_idx;
        lod_frac = 1.0;
      } else {
        t0_idx = min(base_off + lvl_u, 7u);
        t1_idx = min(base_off + lvl_u + 1u, 7u);
        lod_frac = clamp(dist / exp2(float(lvl_u)) - 1.0, 0.0, 1.0);
      }
      lod_frac = max(lod_frac, min_lod);
    }
  }

  vec4 tex0 = vec4(1.0);
  vec4 tex1 = vec4(1.0);
  if (textured) {
    if ((flags & (1u << 15u)) != 0u) {
      tex0 = sample_fb_tile(u_op[4], u_op[6].w, s, t, bilerp);
      if (use_tile1) {
        tex1 = sample_tile(tmem_slot, u_op[5], s, t, bilerp, tlut_en, tlut_ia16, is_copy);
      }
    } else if (lod_en) {
      uvec4 lt0 = u_lod_tiles[t0_idx];
      tex0 = sample_tile(tmem_slot, lt0, s, t, bilerp, tlut_en, tlut_ia16, is_copy);
      if (use_tile1) {
        if (t1_idx == t0_idx) {
          tex1 = tex0;
        } else {
          uvec4 lt1 = u_lod_tiles[t1_idx];
          tex1 = sample_tile(tmem_slot, lt1, s, t, bilerp, tlut_en, tlut_ia16, is_copy);
        }
      }
    } else {
      tex0 = sample_tile(tmem_slot, u_op[4], s, t, bilerp, tlut_en, tlut_ia16, is_copy);
      if (use_tile1) {
        tex1 = sample_tile(tmem_slot, u_op[5], s, t, bilerp, tlut_en, tlut_ia16, is_copy);
      }
    }
  }

  if (is_copy) {
    if (((om_lo & 1u) != 0u) && tex0.a < 0.5) discard;
    fragColor = tex0;
    return;
  }

  uint hi = u_op[2].x;
  uint lo = u_op[2].y;
  vec4 env = unpack_rgba8(u_op[2].z);
  vec4 prim = unpack_rgba8(u_op[2].w);
  vec4 blend_c = unpack_rgba8(u_op[3].x);
  vec4 fog_c = unpack_rgba8(u_op[3].y);
  float prim_lod = float(u_op[3].w & 0xFFu) / 255.0;

  vec4 shade = clamp(v_color, 0.0, 1.0);
  float noise = fract(sin(dot(gl_FragCoord.xy, vec2(12.9898, 78.233))) * 43758.5453);
  float cc_step = 1.0 / 255.0;
  vec4 comb = vec4(0.0);
  float alpha_tested = 1.0;

  if (cycle_type == 1u) {
    vec3 a_r0 = cc_rgb_a((hi >> 20u) & 0xFu, comb, tex0, tex1, prim, shade, env, noise);
    vec3 b_r0 = cc_rgb_b((lo >> 28u) & 0xFu, comb, tex0, tex1, prim, shade, env);
    vec3 c_r0 = cc_rgb_c((hi >> 15u) & 0x1Fu, comb, tex0, tex1, prim, shade, env, prim_lod, lod_frac);
    vec3 d_r0 = cc_rgb_d((lo >> 15u) & 0x7u, comb, tex0, tex1, prim, shade, env);
    float a_a0 = cc_a_abd((hi >> 12u) & 0x7u, comb, tex0, tex1, prim, shade, env);
    float b_a0 = cc_a_abd((lo >> 12u) & 0x7u, comb, tex0, tex1, prim, shade, env);
    float c_a0 = cc_a_c((hi >> 9u) & 0x7u, tex0, tex1, prim, shade, env, prim_lod, lod_frac);
    float d_a0 = cc_a_abd((lo >> 9u) & 0x7u, comb, tex0, tex1, prim, shade, env);
    comb = vec4((a_r0 - b_r0) * c_r0 + d_r0, (a_a0 - b_a0) * c_a0 + d_a0);
    alpha_tested = clamp(cc_wrap(comb, vec4(-0.5 - cc_step), vec4(1.5 + cc_step)).a, 0.0, 1.0);
    bool c1_mul_comb = (hi & 0x1Fu) == 0u;
    vec4 c_lo = c1_mul_comb ? vec4(-1.0 - cc_step, -1.0 - cc_step, -1.0 - cc_step, -0.5 - cc_step) : vec4(-0.5 - cc_step);
    vec4 c_hi = c1_mul_comb ? vec4(1.0 + cc_step, 1.0 + cc_step, 1.0 + cc_step, 1.5 + cc_step) : vec4(1.5 + cc_step);
    comb = cc_wrap(comb, c_lo, c_hi);
  }

  vec4 c1_t0 = (cycle_type == 1u) ? tex1 : tex0;
  vec4 c1_t1 = (cycle_type == 1u) ? tex0 : tex1;
  vec3 a_r1 = cc_rgb_a((hi >> 5u) & 0xFu, comb, c1_t0, c1_t1, prim, shade, env, noise);
  vec3 b_r1 = cc_rgb_b((lo >> 24u) & 0xFu, comb, c1_t0, c1_t1, prim, shade, env);
  vec3 c_r1 = cc_rgb_c(hi & 0x1Fu, comb, c1_t0, c1_t1, prim, shade, env, prim_lod, lod_frac);
  vec3 d_r1 = cc_rgb_d((lo >> 6u) & 0x7u, comb, c1_t0, c1_t1, prim, shade, env);
  float a_a1 = cc_a_abd((lo >> 21u) & 0x7u, comb, c1_t0, c1_t1, prim, shade, env);
  float b_a1 = cc_a_abd((lo >> 3u) & 0x7u, comb, c1_t0, c1_t1, prim, shade, env);
  float c_a1 = cc_a_c((lo >> 18u) & 0x7u, c1_t0, c1_t1, prim, shade, env, prim_lod, lod_frac);
  float d_a1 = cc_a_abd(lo & 0x7u, comb, c1_t0, c1_t1, prim, shade, env);
  vec4 c1_raw = vec4((a_r1 - b_r1) * c_r1 + d_r1, (a_a1 - b_a1) * c_a1 + d_a1);
  vec4 out_comb = clamp(cc_wrap(c1_raw, vec4(-0.5 - cc_step), vec4(1.5 + cc_step)), 0.0, 1.0);
  if (cycle_type == 0u) alpha_tested = out_comb.a;

  bool alpha_cvg_sel = (om_lo & 0x2000u) != 0u;
  bool cvg_x_alpha = (om_lo & 0x1000u) != 0u;
  float acmp_alpha = (alpha_cvg_sel && !cvg_x_alpha) ? 1.0 : alpha_tested;
  uint acmp = om_lo & 3u;
  if (acmp == 1u) {
    if (floor(acmp_alpha * 255.0 + 0.5) < float(u_op[3].x & 0xFFu)) discard;
  } else if (acmp == 3u) {
    if (acmp_alpha < noise) discard;
  }
  if (cvg_x_alpha) {
    if (out_comb.a < 0.125) discard;
  }

  bool force_blend = (om_lo & 0x4000u) != 0u;
  uint p0 = (om_lo >> 30u) & 3u;
  uint p1 = (om_lo >> 28u) & 3u;
  uint a0 = (om_lo >> 26u) & 3u;
  uint a1 = (om_lo >> 24u) & 3u;
  uint m0 = (om_lo >> 22u) & 3u;
  uint m1 = (om_lo >> 20u) & 3u;
  uint b0 = (om_lo >> 18u) & 3u;
  uint b1 = (om_lo >> 16u) & 3u;

  vec3 out_rgb = out_comb.rgb;
  float out_a = 1.0;

  bool dbl_mem = (cycle_type == 1u)
    && force_blend
    && (m0 == 1u && b0 == 0u && p0 != 1u && a0 != 3u)
    && (m1 == 1u && b1 == 0u && p1 == 0u && a1 != 3u);
  if (dbl_mem) {
    out_rgb = bl_pm(p0, out_comb.rgb, blend_c.rgb, fog_c.rgb);
    out_a = bl_a(a0, out_comb.a, fog_c.a, shade.a) * bl_a(a1, out_comb.a, fog_c.a, shade.a);
  } else {
    bool passed = false;
    uint passed_sel = 0u;
    bool blended_mem = false;
    uint cycles = (cycle_type == 1u) ? 2u : 1u;
    for (uint ci = 0u; ci < cycles; ci++) {
      bool is_last = (ci + 1u) == cycles;
      uint cp = (ci == 1u) ? p1 : p0;
      uint ca = (ci == 1u) ? a1 : a0;
      uint cm = (ci == 1u) ? m1 : m0;
      uint cb = (ci == 1u) ? b1 : b0;
      vec3 in_rgb = (ci == 1u && !passed) ? out_rgb : out_comb.rgb;
      if (is_last && !force_blend) {
        if (passed && cp == 0u) cp = passed_sel;
        if (cp == 1u) {
          out_a = 0.0;
        } else {
          out_rgb = bl_pm(cp, in_rgb, blend_c.rgb, fog_c.rgb);
          if (!(blended_mem && cp == 0u)) out_a = 1.0;
        }
      } else {
        if (passed) {
          if (cp == 0u) cp = passed_sel;
          else if (cm == 0u) cm = passed_sel;
        }
        bool is_pass = (ca == 3u) || (cb == 3u) || (cp == cm && cb == 0u);
        if (is_pass) {
          uint kept = (ca == 3u) ? cm : cp;
          if (!is_last) {
            passed = true;
            passed_sel = kept;
          } else if (kept == 1u) {
            out_a = 0.0;
          } else {
            out_rgb = bl_pm(kept, in_rgb, blend_c.rgb, fog_c.rgb);
            if (!(blended_mem && kept == 0u)) out_a = 1.0;
          }
        } else if (cp == 1u || cm == 1u) {
          float av = bl_a(ca, out_comb.a, fog_c.a, shade.a);
          out_rgb = bl_pm((cp == 1u) ? cm : cp, in_rgb, blend_c.rgb, fog_c.rgb);
          out_a = (cp == 1u) ? (1.0 - av) : av;
          blended_mem = true;
          passed = false;
        } else {
          float av = bl_a(ca, out_comb.a, fog_c.a, shade.a);
          float bv = bl_b(cb, av);
          vec3 sum = mod(bl_pm(cp, in_rgb, blend_c.rgb, fog_c.rgb) * av + bl_pm(cm, in_rgb, blend_c.rgb, fog_c.rgb) * bv, 1.0 + 8.0 / 255.0);
          out_rgb = sum / max(av + bv, 1.0 / 255.0);
          out_a = 1.0;
          passed = false;
        }
      }
    }
  }

  fragColor = vec4(clamp(out_rgb, 0.0, 1.0), clamp(out_a, 0.0, 1.0));
}
`;

const GLSL_PRES_VS = `#version 300 es
precision highp float;
out vec2 v_uv;
void main() {
  const vec2 pos[3] = vec2[3](vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
  const vec2 uv[3]  = vec2[3](vec2(0.0, 0.0),   vec2(2.0, 0.0),  vec2(0.0, 2.0));
  gl_Position = vec4(pos[gl_VertexID], 0.0, 1.0);
  v_uv = uv[gl_VertexID];
}
`;

const GLSL_PRES_FS = `#version 300 es
precision highp float;
precision highp int;

uniform sampler2D u_tex;
uniform int u_mode; // 0 = blank, 1 = GPU target (GL bottom-up matches screen), 2 = RDRAM RGBA8 (top-down)
uniform int u_fxaa;
uniform int u_gamma;
uniform vec2 u_uv_scale;
uniform vec2 u_uv_offset;

in vec2 v_uv;
out vec4 fragColor;

vec3 sample_fxaa(vec2 uv) {
  vec2 inv = vec2(1.0) / max(vec2(textureSize(u_tex, 0)), vec2(1.0));
  vec3 cM = texture(u_tex, uv).rgb;
  if (u_fxaa == 0) return cM;
  vec3 cNW = texture(u_tex, uv + vec2(-inv.x, -inv.y)).rgb;
  vec3 cNE = texture(u_tex, uv + vec2(inv.x, -inv.y)).rgb;
  vec3 cSW = texture(u_tex, uv + vec2(-inv.x, inv.y)).rgb;
  vec3 cSE = texture(u_tex, uv + vec2(inv.x, inv.y)).rgb;
  const vec3 luma = vec3(0.299, 0.587, 0.114);
  float lM = dot(cM, luma);
  float lNW = dot(cNW, luma);
  float lNE = dot(cNE, luma);
  float lSW = dot(cSW, luma);
  float lSE = dot(cSE, luma);
  float lMin = min(lM, min(min(lNW, lNE), min(lSW, lSE)));
  float lMax = max(lM, max(max(lNW, lNE), max(lSW, lSE)));
  if (lMax - lMin < max(0.0312, lMax * 0.125)) return cM;
  vec2 dir = vec2(-((lNW + lNE) - (lSW + lSE)), (lNW + lSW) - (lNE + lSE));
  float dirReduce = max((lNW + lNE + lSW + lSE) * 0.03125, 0.0078125);
  float rcpDirMin = 1.0 / (min(abs(dir.x), abs(dir.y)) + dirReduce);
  dir = clamp(dir * rcpDirMin, vec2(-8.0), vec2(8.0)) * inv;
  vec3 rgbA = 0.5 * (texture(u_tex, uv + dir * (1.0 / 3.0 - 0.5)).rgb + texture(u_tex, uv + dir * (2.0 / 3.0 - 0.5)).rgb);
  vec3 rgbB = rgbA * 0.5 + 0.25 * (texture(u_tex, uv + dir * -0.5).rgb + texture(u_tex, uv + dir * 0.5).rgb);
  float lB = dot(rgbB, luma);
  return (lB < lMin || lB > lMax) ? rgbA : rgbB;
}

void main() {
  if (u_mode == 0) {
    fragColor = vec4(0.0, 0.0, 0.0, 1.0);
    return;
  }
  vec2 uv = (u_mode == 2)
    ? vec2(v_uv.x, 1.0 - v_uv.y)
    : vec2(v_uv.x * u_uv_scale.x + u_uv_offset.x, 1.0 - ((1.0 - v_uv.y) * u_uv_scale.y + u_uv_offset.y));
  vec3 rgb = sample_fxaa(uv);
  if (u_gamma != 0) {
    rgb = sqrt(clamp(rgb, vec3(0.0), vec3(1.0)));
  }
  fragColor = vec4(rgb, 1.0);
}
`;

function compileGlProgram(gl, vsSrc, fsSrc) {
  const compile = (type, src) => {
    const sh = gl.createShader(type);
    gl.shaderSource(sh, src);
    gl.compileShader(sh);
    if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
      const log = gl.getShaderInfoLog(sh);
      gl.deleteShader(sh);
      throw new Error(`N64R WebGL2 shader compile failed: ${log}`);
    }
    return sh;
  };
  const vs = compile(gl.VERTEX_SHADER, vsSrc);
  const fs = compile(gl.FRAGMENT_SHADER, fsSrc);
  const prog = gl.createProgram();
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    const log = gl.getProgramInfoLog(prog);
    gl.deleteProgram(prog);
    throw new Error(`N64R WebGL2 program link failed: ${log}`);
  }
  return prog;
}

class WebGl2N64Renderer {
  constructor(ctx) {
    const gl = ctx.gl;
    this._gl = gl;
    this._canvas = ctx.canvas;
    this._onFeedback = ctx.onFeedback || null;
    this._targets = new Map();
    this._scale = 1;
    this._rbTex = null;
    this._rbFbo = null;
    this._rbW = 0;
    this._rbH = 0;
    this._rbPbo = null;
    this._rbPboCap = 0;
    this._rbSync = null;
    this._rbPending = null;
    this._rbRgba = null;
    this._rbPayload = null;

    this._progRdp = compileGlProgram(gl, GLSL_RDP_VS, GLSL_RDP_FS);
    this._locTargetSize = gl.getUniformLocation(this._progRdp, "u_target_size");
    this._locOp = gl.getUniformLocation(this._progRdp, "u_op");
    this._locTmem = gl.getUniformLocation(this._progRdp, "u_tmem");
    this._locFbTex = gl.getUniformLocation(this._progRdp, "u_fb_tex");
    this._locScale = gl.getUniformLocation(this._progRdp, "u_scale");
    this._locLodTiles = gl.getUniformLocation(this._progRdp, "u_lod_tiles");

    this._progPres = compileGlProgram(gl, GLSL_PRES_VS, GLSL_PRES_FS);
    this._locPresTex = gl.getUniformLocation(this._progPres, "u_tex");
    this._locPresMode = gl.getUniformLocation(this._progPres, "u_mode");
    this._locPresFxaa = gl.getUniformLocation(this._progPres, "u_fxaa");
    this._locPresGamma = gl.getUniformLocation(this._progPres, "u_gamma");
    this._locPresUvScale = gl.getUniformLocation(this._progPres, "u_uv_scale");
    this._locPresUvOffset = gl.getUniformLocation(this._progPres, "u_uv_offset");

    this._fbCopyTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._fbCopyTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    this._fbCopyW = 0;
    this._fbCopyH = 0;

    // 1024 x 1024 R32UI texture holding all 1024 x 4 KiB TMEM cache slots (1 row per slot).
    this._tmemTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._tmemTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texStorage2D(gl.TEXTURE_2D, 1, gl.R32UI, 1024, TMEM_CACHE_SLOTS);

    this._rdramTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._rdramTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    this._rdramRgba = new Uint8Array(640 * 480 * 4);

    this._vbo = gl.createBuffer();
    this._vao = gl.createVertexArray();
    gl.bindVertexArray(this._vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this._vbo);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 4, gl.FLOAT, false, N64R_VERTEX_BYTES, 0);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 4, gl.FLOAT, false, N64R_VERTEX_BYTES, 16);
    gl.enableVertexAttribArray(2);
    gl.vertexAttribPointer(2, 4, gl.FLOAT, false, N64R_VERTEX_BYTES, 32);

    this._emptyVao = gl.createVertexArray();
    gl.bindVertexArray(null);
  }

  _resetTargets() {
    const gl = this._gl;
    for (const t of this._targets.values()) {
      gl.deleteFramebuffer(t.fbo);
      gl.deleteTexture(t.tex);
      gl.deleteRenderbuffer(t.depthRb);
    }
    this._targets.clear();
  }

  _getOrCreateTarget(dramAddr, w1x, h1x, scale) {
    const gl = this._gl;
    const pw = Math.max(1, w1x * scale);
    const ph = Math.max(1, h1x * scale);
    let entry = this._targets.get(dramAddr);
    if (entry && entry.pw === pw && entry.ph === ph) return entry;
    if (entry) {
      gl.deleteFramebuffer(entry.fbo);
      gl.deleteTexture(entry.tex);
      gl.deleteRenderbuffer(entry.depthRb);
    }
    const tex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, pw, ph);

    const depthRb = gl.createRenderbuffer();
    gl.bindRenderbuffer(gl.RENDERBUFFER, depthRb);
    gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT24, pw, ph);

    const fbo = gl.createFramebuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
    gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, depthRb);
    gl.viewport(0, 0, pw, ph);
    gl.disable(gl.SCISSOR_TEST);
    gl.colorMask(true, true, true, true);
    gl.depthMask(true);
    gl.clearColor(0, 0, 0, 1);
    gl.clearDepth(1.0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);

    entry = { dramAddr, w1x, h1x, pw, ph, bpp: 2, tex, depthRb, fbo };
    this._targets.set(dramAddr, entry);
    return entry;
  }

  setFeedbackHandler(fn) {
    this._onFeedback = typeof fn === "function" ? fn : null;
  }

  _ensureReadback(w, h) {
    const gl = this._gl;
    if (!this._rbTex || this._rbW !== w || this._rbH !== h) {
      if (this._rbFbo) gl.deleteFramebuffer(this._rbFbo);
      if (this._rbTex) gl.deleteTexture(this._rbTex);
      this._rbW = w;
      this._rbH = h;
      this._rbTex = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, this._rbTex);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, w, h);
      this._rbFbo = gl.createFramebuffer();
      gl.bindFramebuffer(gl.FRAMEBUFFER, this._rbFbo);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this._rbTex, 0);
    }
    const needed = w * h * 4;
    if (!this._rbPbo || this._rbPboCap < needed) {
      if (this._rbPbo) gl.deleteBuffer(this._rbPbo);
      this._rbPboCap = Math.max(needed, 320 * 240 * 4);
      this._rbPbo = gl.createBuffer();
      gl.bindBuffer(gl.PIXEL_PACK_BUFFER, this._rbPbo);
      gl.bufferData(gl.PIXEL_PACK_BUFFER, this._rbPboCap, gl.STREAM_READ);
      gl.bindBuffer(gl.PIXEL_PACK_BUFFER, null);
    }
    if (!this._rbRgba || this._rbRgba.byteLength < needed) {
      this._rbRgba = new Uint8Array(needed);
    }
  }

  _pollReadback() {
    if (!this._rbSync || !this._rbPending) return;
    const gl = this._gl;
    if (gl.getSyncParameter(this._rbSync, gl.SYNC_STATUS) !== gl.SIGNALED) return;
    gl.deleteSync(this._rbSync);
    this._rbSync = null;
    const job = this._rbPending;
    this._rbPending = null;
    if (!this._onFeedback) return;
    const len = job.w * job.h * 4;
    gl.bindBuffer(gl.PIXEL_PACK_BUFFER, this._rbPbo);
    gl.getBufferSubData(gl.PIXEL_PACK_BUFFER, 0, this._rbRgba, 0, len);
    gl.bindBuffer(gl.PIXEL_PACK_BUFFER, null);
    const payload = packN64FbPayload(
      job.dramAddr,
      job.w,
      job.h,
      job.bpp,
      this._rbRgba,
      job.w * 4,
      true,
      this._rbPayload,
    );
    this._rbPayload = payload.buffer === this._rbPayload?.buffer ? this._rbPayload : new Uint8Array(payload.buffer);
    this._onFeedback("N64F", payload);
  }

  _findViTarget(viOrigin, viStride) {
    if (this._targets.has(viOrigin)) return this._targets.get(viOrigin);
    let best = null;
    let bestDiff = viStride * 8 + 1;
    for (const [addr, entry] of this._targets) {
      if (viOrigin >= addr && viOrigin - addr < bestDiff) {
        bestDiff = viOrigin - addr;
        best = entry;
      }
    }
    return best;
  }

  resize() {}

  present(packet) {
    const packetBytes = packet?.bytes ?? packet;
    const p = parseN64rPacket(packetBytes);
    const gl = this._gl;

    // Drain any completed non-blocking PBO readback from the previous frame.
    this._pollReadback();

    if (p.resetTargets || p.scale !== this._scale) {
      this._resetTargets();
      this._scale = p.scale;
    }

    // 1. Upload dirty 4 KiB TMEM slots (1 row each in 1024x256 R32UI texture).
    if (p.tmemUploads.length > 0) {
      gl.bindTexture(gl.TEXTURE_2D, this._tmemTex);
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
      for (const up of p.tmemUploads) {
        if (up.slot >= TMEM_CACHE_SLOTS) continue;
        const u32 =
          up.data.byteOffset % 4 === 0
            ? new Uint32Array(up.data.buffer, up.data.byteOffset, 1024)
            : new Uint32Array(up.data.slice().buffer);
        gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, up.slot, 1024, 1, gl.RED_INTEGER, gl.UNSIGNED_INT, u32);
      }
    }

    // 2. Upload frame vertex buffer.
    if (p.vertsBytes.byteLength > 0) {
      gl.bindBuffer(gl.ARRAY_BUFFER, this._vbo);
      gl.bufferData(gl.ARRAY_BUFFER, p.vertsBytes, gl.STREAM_DRAW);
    }

    // 3. Ensure targets.
    const frameTargets = [];
    let rbTarget = null;
    for (const td of p.targets) {
      const t = this._getOrCreateTarget(td.dramAddr, td.width, td.height, p.scale);
      t.bpp = ((td.formatSize >>> 4) & 3) === 3 ? 4 : 2;
      frameTargets.push(t);
      if (t.w1x >= 160 && t.h1x >= 120) {
        rbTarget = t;
      }
    }

    // 4. Execute RDP draw ops.
    if (p.drawOpCount > 0) {
      gl.useProgram(this._progRdp);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this._tmemTex);
      gl.uniform1i(this._locTmem, 0);
      gl.uniform1i(this._locFbTex, 1);
      gl.uniform1f(this._locScale, p.scale);
      gl.bindVertexArray(this._vao);
      gl.enable(gl.SCISSOR_TEST);
      gl.enable(gl.DEPTH_TEST);
      gl.disable(gl.CULL_FACE);
      gl.blendFuncSeparate(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA, gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

      let curTarget = null;
      let activeColorTarget = frameTargets.length > 0 ? frameTargets[0] : null;
      const ops = p.drawOpsU32;

      for (let i = 0; i < p.drawOpCount; i++) {
        const base = i * 28;
        const opKind = ops[base + 0];
        const targetIdx = ops[base + 1];
        const firstVertex = ops[base + 2];
        const vertexCount = ops[base + 3];
        const flags = ops[base + 5];
        const sc0 = ops[base + 6];
        const sc1 = ops[base + 7];

        let target = null;
        if (opKind === OP_CLEAR_DEPTH) {
          for (let j = i + 1; j < p.drawOpCount; j++) {
            if (ops[j * 28] !== OP_CLEAR_DEPTH) {
              target = frameTargets[ops[j * 28 + 1]] || null;
              break;
            }
          }
          if (!target) target = activeColorTarget;
          if (!target) continue;
        } else {
          target = frameTargets[targetIdx];
          if (!target) continue;
          activeColorTarget = target;
        }

        if (target !== curTarget) {
          gl.bindFramebuffer(gl.FRAMEBUFFER, target.fbo);
          gl.viewport(0, 0, target.pw, target.ph);
          gl.uniform2f(this._locTargetSize, target.w1x, target.h1x);
          curTarget = target;
        }

        const sx0 = Math.max(0, Math.min(target.pw, (sc0 & 0xFFFF) * p.scale));
        const sy0 = Math.max(0, Math.min(target.ph, (sc0 >>> 16) * p.scale));
        const sx1 = Math.max(sx0, Math.min(target.pw, (sc1 & 0xFFFF) * p.scale));
        const sy1 = Math.max(sy0, Math.min(target.ph, (sc1 >>> 16) * p.scale));
        if (sx1 <= sx0 || sy1 <= sy0) continue;
        gl.scissor(sx0, target.ph - sy1, sx1 - sx0, sy1 - sy0);

        if (opKind === OP_CLEAR_DEPTH) {
          gl.colorMask(false, false, false, false);
          gl.depthMask(true);
          gl.depthFunc(gl.ALWAYS);
          gl.disable(gl.BLEND);
          gl.disable(gl.POLYGON_OFFSET_FILL);
        } else {
          gl.colorMask(true, true, true, true);
          gl.depthMask((flags & DRAW_FLAG_Z_UPDATE) !== 0);
          gl.depthFunc((flags & DRAW_FLAG_Z_COMPARE) !== 0 ? gl.LEQUAL : gl.ALWAYS);
          if ((flags & DRAW_FLAG_Z_DECAL) !== 0) {
            gl.enable(gl.POLYGON_OFFSET_FILL);
            gl.polygonOffset(-2.0, -2.0);
          } else {
            gl.disable(gl.POLYGON_OFFSET_FILL);
          }
          if ((flags & DRAW_FLAG_ALPHA_BLEND) !== 0) {
            gl.enable(gl.BLEND);
          } else {
            gl.disable(gl.BLEND);
          }
        }

        if (opKind !== OP_CLEAR_DEPTH && (flags & DRAW_FLAG_FB_TEX0) !== 0) {
          const srcFb = frameTargets[ops[base + 26]];
          if (srcFb) {
            gl.activeTexture(gl.TEXTURE1);
            if (srcFb === target) {
              gl.bindTexture(gl.TEXTURE_2D, this._fbCopyTex);
              if (this._fbCopyW !== srcFb.pw || this._fbCopyH !== srcFb.ph) {
                gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, srcFb.pw, srcFb.ph, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
                this._fbCopyW = srcFb.pw;
                this._fbCopyH = srcFb.ph;
              }
              gl.disable(gl.SCISSOR_TEST);
              gl.copyTexSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 0, 0, srcFb.pw, srcFb.ph);
              gl.enable(gl.SCISSOR_TEST);
            } else {
              gl.bindTexture(gl.TEXTURE_2D, srcFb.tex);
            }
          }
        }

        if (
          opKind !== OP_CLEAR_DEPTH &&
          (flags & DRAW_FLAG_FB_TEX0) === 0 &&
          (ops[base + 24] & (1 << 16)) !== 0 &&
          p.lodTilesU32
        ) {
          const lOff = ops[base + 27] * 32;
          if (lOff + 32 <= p.lodTilesU32.length) {
            gl.uniform4uiv(this._locLodTiles, p.lodTilesU32.subarray(lOff, lOff + 32));
          }
        }
        gl.uniform4uiv(this._locOp, ops.subarray(base, base + 28));
        gl.drawArrays(gl.TRIANGLES, firstVertex, vertexCount);
      }
      gl.colorMask(true, true, true, true);
      gl.depthMask(true);
      gl.disable(gl.SCISSOR_TEST);
      gl.disable(gl.DEPTH_TEST);
      gl.disable(gl.BLEND);
      gl.disable(gl.POLYGON_OFFSET_FILL);
    }

    // 5. VI Present pass to default canvas framebuffer.
    if (this._canvas.width !== p.outW || this._canvas.height !== p.outH) {
      this._canvas.width = p.outW;
      this._canvas.height = p.outH;
    }

    let presMode = 0;
    let srcTex = this._rdramTex;
    let uvScaleX = 1.0;
    let uvScaleY = 1.0;
    let uvOffX = 0.0;
    let uvOffY = 0.0;
    if (!p.viBlank) {
      if (p.viFromRdram && p.rdramFb && p.rdramFb.byteLength > 0 && p.viWidth > 0 && p.viHeight > 0) {
        presMode = 2;
        const needed = p.viWidth * p.viHeight * 4;
        if (this._rdramRgba.byteLength < needed) {
          this._rdramRgba = new Uint8Array(needed);
        }
        const rgba = this._rdramRgba;
        const fb = p.rdramFb;
        const fbLen = fb.byteLength;
        const xOff = Math.floor(p.viXOff || 0);
        if (p.vi32bpp) {
          const maxX = Math.max(1, p.viStride) - 1;
          for (let y = 0; y < p.viHeight; y++) {
            const row = y * p.viStride * 4;
            for (let x = 0; x < p.viWidth; x++) {
              const s = row + Math.min(x + xOff, maxX) * 4;
              const d = (y * p.viWidth + x) * 4;
              if (s + 3 < fbLen) {
                rgba[d] = fb[s];
                rgba[d + 1] = fb[s + 1];
                rgba[d + 2] = fb[s + 2];
                rgba[d + 3] = 255;
              }
            }
          }
        } else {
          const maxX = Math.max(1, p.viStride) - 1;
          for (let y = 0; y < p.viHeight; y++) {
            const row = y * p.viStride * 2;
            for (let x = 0; x < p.viWidth; x++) {
              const s = row + Math.min(x + xOff, maxX) * 2;
              const d = (y * p.viWidth + x) * 4;
              if (s + 1 < fbLen) {
                const px = (fb[s] << 8) | fb[s + 1];
                const r5 = (px >> 11) & 31;
                const g5 = (px >> 6) & 31;
                const b5 = (px >> 1) & 31;
                rgba[d] = (r5 << 3) | (r5 >> 2);
                rgba[d + 1] = (g5 << 3) | (g5 >> 2);
                rgba[d + 2] = (b5 << 3) | (b5 >> 2);
                rgba[d + 3] = 255;
              }
            }
          }
        }
        gl.bindTexture(gl.TEXTURE_2D, this._rdramTex);
        gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
        gl.texImage2D(
          gl.TEXTURE_2D,
          0,
          gl.RGBA8,
          p.viWidth,
          p.viHeight,
          0,
          gl.RGBA,
          gl.UNSIGNED_BYTE,
          rgba.subarray(0, needed),
        );
      } else {
        const viTarget = this._findViTarget(p.viOrigin, p.viStride);
        if (viTarget) {
          presMode = 1;
          srcTex = viTarget.tex;
          const bpp = p.vi32bpp ? 4 : 2;
          const fbRowBytes = Math.max(1, viTarget.w1x * bpp);
          const rowStep = Math.max(1, Math.round(p.viStride / Math.max(1, viTarget.w1x)));
          const yOff = Math.floor(Math.max(0, p.viOrigin - viTarget.dramAddr) / fbRowBytes);
          uvOffX = Math.min(0.25, (p.viXOff || 0) / Math.max(1, viTarget.w1x));
          uvOffY = Math.min(0.25, yOff / Math.max(1, viTarget.h1x));
          uvScaleX = Math.min(1.0 - uvOffX, p.viWidth / Math.max(1, viTarget.w1x));
          uvScaleY = Math.min(1.0 - uvOffY, (p.viHeight * rowStep) / Math.max(1, viTarget.h1x));
        }
      }
    }

    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, p.outW, p.outH);
    gl.useProgram(this._progPres);
    gl.uniform1i(this._locPresMode, presMode);
    gl.uniform1i(this._locPresFxaa, p.fxaa ? 1 : 0);
    gl.uniform1i(this._locPresGamma, p.viGamma ? 1 : 0);
    gl.uniform2f(this._locPresUvScale, uvScaleX, uvScaleY);
    gl.uniform2f(this._locPresUvOffset, uvOffX, uvOffY);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, srcTex);
    gl.uniform1i(this._locPresTex, 0);
    gl.bindVertexArray(this._emptyVao);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    // 6. Optional non-blocking 1x PBO readback (`"N64F"`) for CPU-readback effects.
    if (this._onFeedback && !this._rbSync && rbTarget && !p.viBlank && !p.viFromRdram) {
      const rw = rbTarget.w1x;
      const rh = rbTarget.h1x;
      this._ensureReadback(rw, rh);
      gl.disable(gl.SCISSOR_TEST);
      gl.bindFramebuffer(gl.READ_FRAMEBUFFER, rbTarget.fbo);
      gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, this._rbFbo);
      gl.blitFramebuffer(0, 0, rbTarget.pw, rbTarget.ph, 0, 0, rw, rh, gl.COLOR_BUFFER_BIT, gl.LINEAR);
      gl.bindFramebuffer(gl.READ_FRAMEBUFFER, this._rbFbo);
      gl.bindBuffer(gl.PIXEL_PACK_BUFFER, this._rbPbo);
      gl.readPixels(0, 0, rw, rh, gl.RGBA, gl.UNSIGNED_BYTE, 0);
      gl.bindBuffer(gl.PIXEL_PACK_BUFFER, null);
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      this._rbSync = gl.fenceSync(gl.SYNC_GPU_COMMANDS_COMPLETE, 0);
      this._rbPending = { dramAddr: rbTarget.dramAddr, w: rw, h: rh, bpp: rbTarget.bpp || 2 };
    }

    return {
      outWidth: p.outW,
      outHeight: p.outH,
      scale: p.scale,
      summary: p.viBlank
        ? "VI blank"
        : p.viFromRdram
          ? `RDRAM ${p.viWidth}x${p.viHeight}`
          : `${p.drawOpCount} ops, ${p.vertexCount / 3 | 0} tris, ${p.scale}x`,
    };
  }

  destroy() {
    const gl = this._gl;
    this._resetTargets();
    if (this._progRdp) gl.deleteProgram(this._progRdp);
    if (this._progPres) gl.deleteProgram(this._progPres);
    if (this._tmemTex) gl.deleteTexture(this._tmemTex);
    if (this._rdramTex) gl.deleteTexture(this._rdramTex);
    if (this._fbCopyTex) gl.deleteTexture(this._fbCopyTex);
    if (this._rbSync) gl.deleteSync(this._rbSync);
    if (this._rbFbo) gl.deleteFramebuffer(this._rbFbo);
    if (this._rbTex) gl.deleteTexture(this._rbTex);
    if (this._rbPbo) gl.deleteBuffer(this._rbPbo);
    if (this._vbo) gl.deleteBuffer(this._vbo);
    if (this._vao) gl.deleteVertexArray(this._vao);
    if (this._emptyVao) gl.deleteVertexArray(this._emptyVao);
  }
}

/**
 * Registers the Nintendo 64 `N64R` hardware GPU renderers with `forge-wasm`'s GPU presenter.
 */
export function register(registerGpuRenderer) {
  registerGpuRenderer("N64R", {
    webgpu: (ctx) => new WebGpuN64Renderer(ctx),
    webgl2: (ctx) => new WebGl2N64Renderer(ctx),
  });
}

//! Headless programmatic WASM-path visual & CPU compare lab for `n64emu`.
//!
//! Runs a game (or sweeps a directory of ROMs) on exact desktop `n64-rdp` (Vulkan) while feeding
//! the exact 64-bit RDP command stream into `PacketRdp` -> `"N64R"` -> the literal `WGSL_RDP` and
//! `WGSL_PRESENT` shaders from `apps/n64emu-wasm/n64emu-gpu.mjs` via native `wgpu`, computing
//! per-frame PSNR / MAE / divergent pixel ratios and emitting 3-panel visual diff PNGs for the
//! worst frames. Optionally also verifies the portable `fast_hle` CPU interpreter.

#![forbid(unsafe_code)]

mod wgpu_n64;

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use n64_rdp_packet::PacketRdp;
use n64emu_core::{Console, Options, Pad};

use crate::wgpu_n64::{WgpuN64Runner, parse_n64r};

const NO_PADS: [Pad; 4] = [Pad { buttons: 0, x: 0, y: 0 }; 4];

struct Config {
    gpu: Option<String>,
    mjs_path: PathBuf,
    roms: Vec<PathBuf>,
    out_dir: PathBuf,
    frames: u64,
    sample_every: u64,
    scale: u32,
    use_hle_console: bool,
    cpu_check: bool,
    save_all_diffs: bool,
    psnr_threshold: f64,
    dump_ops_frame: Option<u64>,
}

struct FrameMetrics {
    frame: u64,
    psnr: f64,
    mae: f64,
    bad_pct: f64,
    ops: u32,
    tris: u32,
    tmem_ups: usize,
    fb_tex_ops: u32,
    vi_from_rdram: bool,
}

struct WorstSnapshot {
    frame: u64,
    psnr: f64,
    w: u32,
    h: u32,
    ref_rgba: Vec<u8>,
    cand_rgba: Vec<u8>,
}

struct GameSummary {
    name: String,
    ok: bool,
    note: String,
    frames_compared: usize,
    min_psnr: f64,
    avg_psnr: f64,
    worst_frame: u64,
    worst_mae: f64,
    worst_bad_pct: f64,
    total_ops: u64,
    total_tris: u64,
    fb_tex_ops: u64,
    elapsed_s: f64,
    fast_hle_ms: Option<f64>,
}

fn read_rom(path: &Path) -> Result<Vec<u8>, String> {
    let raw = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if forge_zip::is_zip(&raw) {
        let archive = forge_zip::Archive::open(&raw)
            .map_err(|e| format!("zip open {}: {e}", path.display()))?;
        let idx = archive
            .entries()
            .iter()
            .position(|entry| {
                let lower = entry.name().to_ascii_lowercase();
                !entry.is_dir()
                    && (lower.ends_with(".z64")
                        || lower.ends_with(".v64")
                        || lower.ends_with(".n64"))
            })
            .ok_or_else(|| format!("no N64 ROM inside {}", path.display()))?;
        archive
            .read_entry(idx, 128 << 20)
            .map_err(|e| format!("zip extract from {}: {e}", path.display()))
    } else {
        Ok(raw)
    }
}

/// Resamples the `[u0..u1] x [v0..v1]` normalized sub-rectangle of `src` (`sw x sh` RGBA8) to
/// `dw x dh` RGBA8 using bilinear filtering.
#[allow(clippy::too_many_arguments)]
fn resample_subrect_rgba(
    src: &[u8],
    sw: u32,
    sh: u32,
    u0: f32,
    u1: f32,
    v0: f32,
    v1: f32,
    dw: u32,
    dh: u32,
) -> Vec<u8> {
    if sw == dw && sh == dh && u0 == 0.0 && u1 == 1.0 && v0 == 0.0 && v1 == 1.0 {
        return src.to_vec();
    }
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    for y in 0..dh {
        let v = v0 + ((y as f32 + 0.5) / dh as f32) * (v1 - v0);
        let sy = (v * sh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        for x in 0..dw {
            let u = u0 + ((x as f32 + 0.5) / dw as f32) * (u1 - u0);
            let sx = (u * sw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f32;
            let i00 = ((y0 * sw + x0) * 4) as usize;
            let i10 = ((y0 * sw + x1) * 4) as usize;
            let i01 = ((y1 * sw + x0) * 4) as usize;
            let i11 = ((y1 * sw + x1) * 4) as usize;
            let d = ((y * dw + x) * 4) as usize;
            for c in 0..3 {
                let top = src[i00 + c] as f32 * (1.0 - fx) + src[i10 + c] as f32 * fx;
                let bot = src[i01 + c] as f32 * (1.0 - fx) + src[i11 + c] as f32 * fx;
                out[d + c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            out[d + 3] = 255;
        }
    }
    out
}

/// Resamples `src` (`sw x sh` RGBA8) to `dw x dh` RGBA8 using bilinear filtering.
fn resize_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    resample_subrect_rgba(src, sw, sh, 0.0, 1.0, 0.0, 1.0, dw, dh)
}

/// Computes `(psnr_db, mae_0_255, bad_pixel_pct)` between two equal-sized RGB(A) buffers.
fn compare_rgba(ref_rgba: &[u8], cand_rgba: &[u8]) -> (f64, f64, f64) {
    let pixels = (ref_rgba.len().min(cand_rgba.len())) / 4;
    if pixels == 0 {
        return (99.0, 0.0, 0.0);
    }
    let mut mse_sum = 0.0f64;
    let mut abs_sum = 0.0f64;
    let mut bad = 0u64;
    for i in 0..pixels {
        let o = i * 4;
        let dr = (ref_rgba[o] as i32 - cand_rgba[o] as i32).abs();
        let dg = (ref_rgba[o + 1] as i32 - cand_rgba[o + 1] as i32).abs();
        let db = (ref_rgba[o + 2] as i32 - cand_rgba[o + 2] as i32).abs();
        mse_sum += (dr * dr + dg * dg + db * db) as f64;
        abs_sum += (dr + dg + db) as f64;
        if dr.max(dg).max(db) > 16 {
            bad += 1;
        }
    }
    let mse = mse_sum / (pixels as f64 * 3.0);
    let psnr = if mse <= 1e-9 { 99.0 } else { 10.0 * (255.0 * 255.0 / mse).log10() };
    let mae = abs_sum / (pixels as f64 * 3.0);
    let bad_pct = (bad as f64 * 100.0) / pixels as f64;
    (psnr, mae, bad_pct)
}

fn is_nearly_black(rgba: &[u8]) -> bool {
    let mut non_dark = 0usize;
    for px in rgba.as_chunks::<4>().0.iter().step_by(4) {
        if px[0] > 8 || px[1] > 8 || px[2] > 8 {
            non_dark += 1;
            if non_dark > 16 {
                return false;
            }
        }
    }
    true
}

/// Writes a 3-panel PNG: `[Desktop Exact | WASM WGSL | 4x Amplified Diff Heatmap]`.
fn write_triptych_png(
    path: &Path,
    w: u32,
    h: u32,
    ref_rgba: &[u8],
    cand_rgba: &[u8],
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
    }
    let gap = 4u32;
    let total_w = w * 3 + gap * 2;
    let mut img = vec![0u8; (total_w * h * 4) as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let s = (y * w as usize + x) * 4;
            let d0 = (y * total_w as usize + x) * 4;
            let d1 = (y * total_w as usize + (w + gap) as usize + x) * 4;
            let d2 = (y * total_w as usize + (w * 2 + gap * 2) as usize + x) * 4;

            img[d0..d0 + 4].copy_from_slice(&ref_rgba[s..s + 4]);
            img[d1..d1 + 4].copy_from_slice(&cand_rgba[s..s + 4]);

            let dr = (ref_rgba[s] as i32 - cand_rgba[s] as i32).abs();
            let dg = (ref_rgba[s + 1] as i32 - cand_rgba[s + 1] as i32).abs();
            let db = (ref_rgba[s + 2] as i32 - cand_rgba[s + 2] as i32).abs();
            let err = dr.max(dg).max(db);
            img[d2] = (err * 4).min(255) as u8;
            img[d2 + 1] = ((dr + dg + db) * 2 / 3).min(255) as u8;
            img[d2 + 2] = if err > 16 { 220 } else { (err * 2).min(255) as u8 };
            img[d2 + 3] = 255;
        }
        // Subtle gray separator bars
        for g in 0..gap as usize {
            let s0 = (y * total_w as usize + w as usize + g) * 4;
            let s1 = (y * total_w as usize + (w * 2 + gap) as usize + g) * 4;
            img[s0..s0 + 4].copy_from_slice(&[64, 64, 64, 255]);
            img[s1..s1 + 4].copy_from_slice(&[64, 64, 64, 255]);
        }
    }

    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), total_w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| format!("png header: {e}"))?;
    writer.write_image_data(&img).map_err(|e| format!("png write: {e}"))
}

fn sanitize_name(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

fn run_game(rom_path: &Path, cfg: &Config, runner: &mut WgpuN64Runner) -> GameSummary {
    let t0 = Instant::now();
    let display_name = rom_path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let rom = match read_rom(rom_path) {
        Ok(b) => b,
        Err(why) => {
            return GameSummary {
                name: display_name,
                ok: false,
                note: why,
                frames_compared: 0,
                min_psnr: 0.0,
                avg_psnr: 0.0,
                worst_frame: 0,
                worst_mae: 0.0,
                worst_bad_pct: 0.0,
                total_ops: 0,
                total_tris: 0,
                fb_tex_ops: 0,
                elapsed_s: t0.elapsed().as_secs_f64(),
                fast_hle_ms: None,
            };
        }
    };

    let mut opts = Options::default();
    opts.graphics.device = cfg.gpu.clone();
    if cfg.use_hle_console {
        opts.settings[6] = 1; // cpu_hle
        opts.settings[7] = 1; // rsp_hle
    }

    let mut console = match Console::new(&rom, &opts) {
        Ok(c) => c,
        Err(why) => {
            return GameSummary {
                name: display_name,
                ok: false,
                note: format!("open failed: {why}"),
                frames_compared: 0,
                min_psnr: 0.0,
                avg_psnr: 0.0,
                worst_frame: 0,
                worst_mae: 0.0,
                worst_bad_pct: 0.0,
                total_ops: 0,
                total_tris: 0,
                fb_tex_ops: 0,
                elapsed_s: t0.elapsed().as_secs_f64(),
                fast_hle_ms: None,
            };
        }
    };

    if cfg.scale > 1 {
        let _ = console.set_render_scale(cfg.scale);
    }
    console.enable_rdp_tap();

    let rdram_size = console.memory().len() as u32;
    let mut shadow_rdp = PacketRdp::new(rdram_size);
    shadow_rdp.set_render_scale(cfg.scale);
    runner.reset();

    let mut pkt_buf = Vec::new();
    let mut ref_rgba = Vec::new();
    let mut samples: Vec<FrameMetrics> = Vec::new();
    let mut worst_img: Option<WorstSnapshot> = None;
    let mut total_ops = 0u64;
    let mut total_tris = 0u64;
    let mut total_fb_tex_ops = 0u64;

    for frame in 1..=cfg.frames {
        // Gentle periodic Start press after intro so title screens advance in sweeps.
        let mut pads = NO_PADS;
        if (frame >= 420 && frame % 180 < 5) || (frame >= 600 && frame % 240 < 5) {
            pads[0].buttons = 1 << 3; // Start
        }
        if let Err(why) = console.run_frame(pads, false) {
            return GameSummary {
                name: display_name,
                ok: false,
                note: format!("run_frame {frame} failed: {why}"),
                frames_compared: samples.len(),
                min_psnr: 0.0,
                avg_psnr: 0.0,
                worst_frame: frame,
                worst_mae: 0.0,
                worst_bad_pct: 0.0,
                total_ops,
                total_tris,
                fb_tex_ops: total_fb_tex_ops,
                elapsed_s: t0.elapsed().as_secs_f64(),
                fast_hle_ms: None,
            };
        }

        let words = console.take_rdp_tap();
        let vi_regs = console.vi_registers();
        let want_compare = frame % cfg.sample_every == 0 || frame == cfg.frames;
        let want_dump =
            cfg.dump_ops_frame.is_some_and(|df| frame >= df.saturating_sub(2) && frame <= df);
        if !words.is_empty() || want_compare || want_dump {
            shadow_rdp.copy_rdram_snapshot(console.memory());
        }
        if !words.is_empty() {
            shadow_rdp.commands(&words);
        }

        let _ = shadow_rdp.write_packet(&vi_regs, &mut pkt_buf);
        let parsed = match parse_n64r(&pkt_buf) {
            Ok(p) => p,
            Err(why) => {
                return GameSummary {
                    name: display_name,
                    ok: false,
                    note: why,
                    frames_compared: samples.len(),
                    min_psnr: 0.0,
                    avg_psnr: 0.0,
                    worst_frame: frame,
                    worst_mae: 0.0,
                    worst_bad_pct: 0.0,
                    total_ops,
                    total_tris,
                    fb_tex_ops: total_fb_tex_ops,
                    elapsed_s: t0.elapsed().as_secs_f64(),
                    fast_hle_ms: None,
                };
            }
        };

        total_ops += u64::from(parsed.draw_op_count);
        total_tris += u64::from(parsed.vertex_count / 3);
        let mut frame_fb_ops = 0u32;
        for i in 0..parsed.draw_op_count as usize {
            if (parsed.draw_ops_u32[i * 28 + 5] & (1 << 15)) != 0 {
                frame_fb_ops += 1;
            }
        }
        total_fb_tex_ops += u64::from(frame_fb_ops);

        if want_dump {
            println!(
                "--- DUMP {display_name} frame={frame} vi_ctrl=0x{:08X} vi_orig=0x{:06X} vi={}x{} stride={} h=({},{}) v=({},{}) xscale=0x{:X} yscale=0x{:X} rdram={} ops={} ---",
                vi_regs[0],
                parsed.vi_origin,
                parsed.vi_width,
                parsed.vi_height,
                parsed.vi_stride,
                (vi_regs[9] >> 16) & 0x3FF,
                vi_regs[9] & 0x3FF,
                (vi_regs[10] >> 16) & 0x3FF,
                vi_regs[10] & 0x3FF,
                vi_regs[12] & 0xFFF,
                vi_regs[13] & 0xFFF,
                parsed.vi_from_rdram,
                parsed.draw_op_count
            );
            for (ti, t) in parsed.targets.iter().enumerate() {
                println!("  target[{ti}] addr=0x{:06X} {}x{} fmt=0x{:X}", t.0, t.1, t.2, t.3);
            }
            for oi in 0..parsed.draw_op_count.min(140) as usize {
                let b = oi * 28;
                let u = &parsed.draw_ops_u32[b..b + 28];
                let fv = u[2] as usize;
                let vc = u[3] as usize;
                let (mut minx, mut maxx, mut miny, mut maxy) = (1e9f32, -1e9f32, 1e9f32, -1e9f32);
                for vi in fv..(fv + vc).min(parsed.vertex_count as usize) {
                    let x = f32::from_le_bytes(
                        parsed.verts_bytes[vi * 48..vi * 48 + 4].try_into().unwrap(),
                    );
                    let y = f32::from_le_bytes(
                        parsed.verts_bytes[vi * 48 + 4..vi * 48 + 8].try_into().unwrap(),
                    );
                    minx = minx.min(x);
                    maxx = maxx.max(x);
                    miny = miny.min(y);
                    maxy = maxy.max(y);
                }
                println!(
                    "  op[{oi:02}] kind={} tgt={} vc={} slot={} flg=0x{:04X} sc=({},{})-({},{}) box=({:.1},{:.1})-({:.1},{:.1}) om={:08X}_{:08X} cc={:08X}_{:08X} fill={:08X} prim={:08X} env={:08X} bl={:08X} t0={:08X},{:08X},{:08X},{:08X} fb=({},{:08X})",
                    u[0],
                    u[1],
                    vc,
                    u[4] as i32,
                    u[5],
                    u[6] & 0xFFFF,
                    u[6] >> 16,
                    u[7] & 0xFFFF,
                    u[7] >> 16,
                    minx,
                    miny,
                    maxx,
                    maxy,
                    u[24],
                    u[25],
                    u[8],
                    u[9],
                    u[14],
                    u[11],
                    u[10],
                    u[12],
                    u[16],
                    u[17],
                    u[18],
                    u[19],
                    u[26] as i32,
                    u[27],
                );
            }
        }

        // Execute every frame on wgpu so persistent GPU framebuffers stay in sync across double-buffering!
        let cand_out = runner.run_packet(&parsed, want_compare && !parsed.vi_blank);

        if want_compare && !parsed.vi_blank {
            let ref_pic = if cfg.scale > 1 {
                console.picture_scaled(&mut ref_rgba)
            } else {
                console.picture(&mut ref_rgba)
            };
            if let (Ok(pic), Some((cw, ch, cand_rgba))) = (ref_pic, cand_out)
                && pic.width > 0
                && pic.height > 0
                && (!is_nearly_black(&ref_rgba) || !is_nearly_black(&cand_rgba))
            {
                // Exact `n64-rdp` strips the first 8 and last 7 active VI dots horizontally (e.g.
                // 625 out of 640 dots), while `PacketRdp` presents the full active VI span. Crop
                // `cand_rgba` to the exact same sub-rectangle before pixel comparison.
                let h_start = (vi_regs[9] >> 16) & 0x3FF;
                let h_end = vi_regs[9] & 0x3FF;
                let h_vis = h_end.saturating_sub(h_start);
                let v_start = (vi_regs[10] >> 16) & 0x3FF;
                let v_end = vi_regs[10] & 0x3FF;
                let v_vis = v_end.saturating_sub(v_start) / 2;
                let ref_w1x = (pic.width / cfg.scale.max(1)).max(1);
                let ref_h1x = (pic.height / cfg.scale.max(1)).max(1);
                let (u0, u1) = if h_vis > 15 && ref_w1x + 8 <= h_vis {
                    (8.0 / h_vis as f32, (8.0 + ref_w1x as f32) / h_vis as f32)
                } else {
                    (0.0, 1.0)
                };
                let v1 = if v_vis > 0 && ref_h1x < v_vis {
                    (ref_h1x as f32 / v_vis as f32).clamp(0.1, 1.0)
                } else {
                    1.0
                };
                let ref_norm = resize_rgba(&ref_rgba, pic.width, pic.height, cw, ch);
                let cand_norm = resample_subrect_rgba(&cand_rgba, cw, ch, u0, u1, 0.0, v1, cw, ch);
                let (psnr, mae, bad_pct) = compare_rgba(&ref_norm, &cand_norm);
                samples.push(FrameMetrics {
                    frame,
                    psnr,
                    mae,
                    bad_pct,
                    ops: parsed.draw_op_count,
                    tris: parsed.vertex_count / 3,
                    tmem_ups: parsed.tmem_uploads.len(),
                    fb_tex_ops: frame_fb_ops,
                    vi_from_rdram: parsed.vi_from_rdram,
                });

                let is_worse = worst_img.as_ref().is_none_or(|w| psnr < w.psnr);
                if is_worse {
                    worst_img = Some(WorstSnapshot {
                        frame,
                        psnr,
                        w: cw,
                        h: ch,
                        ref_rgba: ref_norm.clone(),
                        cand_rgba: cand_norm.clone(),
                    });
                }
                if cfg.save_all_diffs && psnr < cfg.psnr_threshold {
                    let fname =
                        format!("{}_f{:04}_psnr{:.1}.png", sanitize_name(rom_path), frame, psnr);
                    let _ =
                        write_triptych_png(&cfg.out_dir.join(fname), cw, ch, &ref_norm, &cand_norm);
                }
            }
        }
    }

    if let Some(w) = worst_img
        && w.psnr < cfg.psnr_threshold
    {
        let fname =
            format!("{}_worst_f{:04}_psnr{:.1}.png", sanitize_name(rom_path), w.frame, w.psnr);
        let _ = write_triptych_png(&cfg.out_dir.join(fname), w.w, w.h, &w.ref_rgba, &w.cand_rgba);
    }

    // Optional portable `fast_hle.rs` CPU sanity check (verifies no hangs/crashes + native speed).
    let fast_hle_ms = if cfg.cpu_check {
        let mut hle_opts = Options::default();
        hle_opts.graphics.device = cfg.gpu.clone();
        hle_opts.settings[6] = 0; // start exact then switch to portable fast_hle.rs
        hle_opts.settings[7] = 1; // rsp_hle
        if let Ok(mut c2) = Console::new(&rom, &hle_opts) {
            c2.use_fast_hle_cpu();
            let ct0 = Instant::now();
            let check_frames = cfg.frames.min(300);
            let mut ok_cpu = true;
            for _ in 0..check_frames {
                if c2.run_frame(NO_PADS, true).is_err() {
                    ok_cpu = false;
                    break;
                }
            }
            if ok_cpu {
                Some(ct0.elapsed().as_secs_f64() * 1000.0 / check_frames as f64)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    if samples.is_empty() {
        return GameSummary {
            name: display_name,
            ok: true,
            note: "no non-blank sampled frames".into(),
            frames_compared: 0,
            min_psnr: 0.0,
            avg_psnr: 0.0,
            worst_frame: 0,
            worst_mae: 0.0,
            worst_bad_pct: 0.0,
            total_ops,
            total_tris,
            fb_tex_ops: total_fb_tex_ops,
            elapsed_s: t0.elapsed().as_secs_f64(),
            fast_hle_ms,
        };
    }

    let worst = samples.iter().min_by(|a, b| a.psnr.total_cmp(&b.psnr)).unwrap();
    let avg_psnr = samples.iter().map(|s| s.psnr).sum::<f64>() / samples.len() as f64;
    let note = format!(
        "worst f{} (ops={} tris={} tmem={} fb={} rdram={})",
        worst.frame, worst.ops, worst.tris, worst.tmem_ups, worst.fb_tex_ops, worst.vi_from_rdram
    );
    GameSummary {
        name: display_name,
        ok: true,
        note,
        frames_compared: samples.len(),
        min_psnr: worst.psnr,
        avg_psnr,
        worst_frame: worst.frame,
        worst_mae: worst.mae,
        worst_bad_pct: worst.bad_pct,
        total_ops,
        total_tris,
        fb_tex_ops: total_fb_tex_ops,
        elapsed_s: t0.elapsed().as_secs_f64(),
        fast_hle_ms,
    }
}

fn parse_args() -> Result<Config, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut gpu = None;
    let mut mjs_path = PathBuf::from("apps/n64emu-wasm/n64emu-gpu.mjs");
    let mut roms = Vec::new();
    let mut out_dir = PathBuf::from("/tmp/n64-wasm-compare");
    let mut frames = 750u64;
    let mut sample_every = 75u64;
    let mut scale = 1u32;
    let mut use_hle_console = true;
    let mut cpu_check = false;
    let mut save_all_diffs = false;
    let mut psnr_threshold = 32.0f64;
    let mut dump_ops_frame = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--gpu" => {
                i += 1;
                gpu = Some(args.get(i).ok_or("--gpu needs value")?.clone());
            }
            "--mjs" => {
                i += 1;
                mjs_path = PathBuf::from(args.get(i).ok_or("--mjs needs path")?);
            }
            "--out" => {
                i += 1;
                out_dir = PathBuf::from(args.get(i).ok_or("--out needs dir")?);
            }
            "--frames" => {
                i += 1;
                frames =
                    args.get(i).ok_or("--frames needs N")?.parse().map_err(|e| format!("{e}"))?;
            }
            "--sample-every" => {
                i += 1;
                sample_every = args
                    .get(i)
                    .ok_or("--sample-every needs N")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--scale" => {
                i += 1;
                scale =
                    args.get(i).ok_or("--scale needs N")?.parse().map_err(|e| format!("{e}"))?;
            }
            "--exact-console" => use_hle_console = false,
            "--cpu-check" => cpu_check = true,
            "--save-all-diffs" => save_all_diffs = true,
            "--psnr-threshold" => {
                i += 1;
                psnr_threshold = args
                    .get(i)
                    .ok_or("--psnr-threshold needs float")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--dump-ops" => {
                i += 1;
                dump_ops_frame = Some(
                    args.get(i)
                        .ok_or("--dump-ops needs frame")?
                        .parse()
                        .map_err(|e| format!("{e}"))?,
                );
            }
            "--rom" => {
                i += 1;
                roms.push(PathBuf::from(args.get(i).ok_or("--rom needs path")?));
            }
            other if !other.starts_with("--") => roms.push(PathBuf::from(other)),
            flag => return Err(format!("unknown flag {flag}")),
        }
        i += 1;
    }
    if roms.is_empty() {
        return Err("usage: n64emu-wasm-compare [--gpu NAME] [--frames 750] [--sample-every 75] [--scale 1] [--out DIR] [--cpu-check] ROM...".into());
    }
    Ok(Config {
        gpu,
        mjs_path,
        roms,
        out_dir,
        frames,
        sample_every: sample_every.max(1),
        scale: scale.clamp(1, 4),
        use_hle_console,
        cpu_check,
        save_all_diffs,
        psnr_threshold,
        dump_ops_frame,
    })
}

fn main() -> ExitCode {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(why) => {
            eprintln!("error: {why}");
            return ExitCode::FAILURE;
        }
    };
    let mut runner = match WgpuN64Runner::new(&cfg.mjs_path) {
        Ok(r) => r,
        Err(why) => {
            eprintln!("error: {why}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "n64emu-wasm-compare: wgpu=\"{}\" wgsl=\"{}\" scale={}x frames={} sample_every={} roms={}",
        runner.adapter_name(),
        cfg.mjs_path.display(),
        cfg.scale,
        cfg.frames,
        cfg.sample_every,
        cfg.roms.len()
    );

    let mut summaries = Vec::with_capacity(cfg.roms.len());
    for (idx, rom_path) in cfg.roms.iter().enumerate() {
        let s = run_game(rom_path, &cfg, &mut runner);
        println!(
            "[{:02}/{:02}] {:38} | cmp={:2} minPSNR={:5.2} avgPSNR={:5.2} MAE={:5.2} bad={:5.1}% | {:.1}s | {}",
            idx + 1,
            cfg.roms.len(),
            &s.name[..s.name.len().min(38)],
            s.frames_compared,
            s.min_psnr,
            s.avg_psnr,
            s.worst_mae,
            s.worst_bad_pct,
            s.elapsed_s,
            s.note
        );
        summaries.push(s);
    }

    summaries.sort_by(|a, b| a.min_psnr.total_cmp(&b.min_psnr));
    println!("\n=== RANKED SUMMARY (WORST MIN-PSNR FIRST) ===");
    println!(
        "{:<40} {:>6} {:>7} {:>7} {:>6} {:>6} {:>6} {:>8} {:>9} {:>7}",
        "Game", "Frames", "MinPSNR", "AvgPSNR", "MAE", "Bad%", "WrstF", "Ops", "Tris", "FB-Tex"
    );
    for s in &summaries {
        if !s.ok {
            println!("{:<40} FAILED: {}", &s.name[..s.name.len().min(40)], s.note);
            continue;
        }
        println!(
            "{:<40} {:>6} {:>7.2} {:>7.2} {:>6.2} {:>5.1}% {:>6} {:>8} {:>9} {:>7}  {}",
            &s.name[..s.name.len().min(40)],
            s.frames_compared,
            s.min_psnr,
            s.avg_psnr,
            s.worst_mae,
            s.worst_bad_pct,
            s.worst_frame,
            s.total_ops,
            s.total_tris,
            s.fb_tex_ops,
            if let Some(ms) = s.fast_hle_ms {
                format!("fast_hle={ms:.2}ms/f")
            } else {
                String::new()
            }
        );
    }
    println!("Diff PNGs (PSNR < {:.1} dB) saved in: {}", cfg.psnr_threshold, cfg.out_dir.display());
    ExitCode::SUCCESS
}

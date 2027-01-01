//! Headless programmatic WASM-path visual & CPU compare lab for `n64emu`.
//!
//! Runs a game (or sweeps a directory of ROMs) on exact desktop `n64-rdp` (Vulkan) while feeding
//! either the tapped 64-bit RDP stream (default shadow mode) or a standalone `PacketConsole`
//! (`--full-wasm`, with optional `"N64F"` 1x GPU->RDRAM writeback) through `"N64R"` into the
//! literal `WGSL_RDP` and `WGSL_PRESENT` shaders from `apps/n64emu-wasm/n64emu-gpu.mjs` via native
//! `wgpu`, computing per-frame PSNR / MAE / divergent pixel ratios and emitting 3-panel visual
//! diff PNGs via `forge-wasm-compare`.

#![forbid(unsafe_code)]

mod oracle;
mod sweep;
mod trace;
mod wgpu_n64;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use forge_wasm_compare::{
    GameReport, compare_rgba, is_nearly_black, print_ranked_summary, read_rom_or_zip,
    resample_subrect_rgba, resize_rgba, sanitize_filename, write_triptych_png,
};
use n64_rdp_packet::{N64F_FORMAT, PacketRdp};
use n64emu_core::{Console, Options, PacketConsole, Pad};

use crate::wgpu_n64::{WgpuN64Runner, parse_n64r};

const NO_PADS: [Pad; 4] = [Pad { buttons: 0, x: 0, y: 0 }; 4];
const N64_EXTS: &[&str] = &[".z64", ".v64", ".n64"];
const MAX_ROM_BYTES: u64 = 128 << 20;

enum Mode {
    ImageCompare,
    RecordTraces(PathBuf),
    MemCompare,
    AuditStates,
    SweepHealth,
}

struct Config {
    mode: Mode,
    gpu: Option<String>,
    mjs_path: PathBuf,
    roms: Vec<PathBuf>,
    out_dir: PathBuf,
    frames: u64,
    sample_every: u64,
    scale: u32,
    use_hle_console: bool,
    full_wasm: bool,
    writeback: bool,
    clear_fb: bool,
    roundtrip_state: bool,
    savestate: Option<PathBuf>,
    cpu_check: bool,
    save_all_diffs: bool,
    psnr_threshold: f64,
    dump_ops_frame: Option<u64>,
    threads: usize,
    dedupe_region: bool,
    target_frames: Vec<u64>,
    rgb_tol: u32,
    z_tol_milli: u32,
    bisect: bool,
    bisect_min_px: u32,
    limit: Option<usize>,
    play_inputs: Option<PathBuf>,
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

fn unwrap_savestate(raw: &[u8]) -> Result<&[u8], String> {
    if let Some(rest) = raw.strip_prefix(b"EMUFORG\x01") {
        if rest.len() < 16 || &rest[0..4] != b"FILE" {
            return Err("invalid EMUFORG savestate header".into());
        }
        let body_len = u64::from_le_bytes(rest[8..16].try_into().unwrap()) as usize;
        let start = 16usize.saturating_add(body_len);
        if start >= rest.len() {
            return Err("truncated EMUFORG savestate".into());
        }
        return Ok(&rest[start..]);
    }
    Ok(raw)
}

fn script_pads(frame: u64, has_savestate: bool) -> [Pad; 4] {
    let mut pads = NO_PADS;
    if !has_savestate && ((frame >= 420 && frame % 180 < 5) || (frame >= 600 && frame % 240 < 5)) {
        // Gentle periodic Start press (BUTTONS[3] = "start") after intro so title screens advance.
        pads[0].buttons = 1 << 3;
    }
    pads
}

fn dump_parsed_ops(
    display_name: &str,
    frame: u64,
    vi_regs: &[u32; 14],
    parsed: &wgpu_n64::ParsedN64r<'_>,
) {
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
            let x =
                f32::from_le_bytes(parsed.verts_bytes[vi * 48..vi * 48 + 4].try_into().unwrap());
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

fn align_vi_crop(
    ref_rgba: &[u8],
    (pic_w, pic_h): (u32, u32),
    cand_rgba: &[u8],
    (cw, ch): (u32, u32),
    vi_regs: &[u32; 14],
    scale: u32,
) -> (Vec<u8>, Vec<u8>) {
    let v_start = (vi_regs[10] >> 16) & 0x3FF;
    let v_end = vi_regs[10] & 0x3FF;
    let v_vis = v_end.saturating_sub(v_start) / 2;
    let ref_h1x = (pic_h / scale.max(1)).max(1);
    let v1 = if v_vis > 0 && ref_h1x < v_vis {
        (ref_h1x as f32 / v_vis as f32).clamp(0.1, 1.0)
    } else {
        1.0
    };
    let ref_norm = resize_rgba(ref_rgba, pic_w, pic_h, cw, ch);
    let cand_norm = resample_subrect_rgba(cand_rgba, cw, ch, 0.0, 1.0, 0.0, v1, cw, ch);
    (ref_norm, cand_norm)
}

fn failed_report(
    name: String,
    note: String,
    frames_compared: usize,
    worst_frame: u64,
) -> GameReport {
    GameReport {
        name,
        ok: false,
        note,
        frames_compared,
        min_psnr: 0.0,
        avg_psnr: 0.0,
        worst_frame,
        worst_mae: 0.0,
        worst_bad_pct: 0.0,
        extra: String::new(),
    }
}

fn run_game(
    rom_path: &Path,
    cfg: &Config,
    runner: &mut WgpuN64Runner,
    scripts: &[trace::PlayScript],
) -> GameReport {
    let t0 = Instant::now();
    let display_name = rom_path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let rom = match read_rom_or_zip(rom_path, N64_EXTS, MAX_ROM_BYTES) {
        Ok(b) => b,
        Err(why) => return failed_report(display_name, why, 0, 0),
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
            return failed_report(display_name, format!("Console::new failed: {why}"), 0, 0);
        }
    };
    if cfg.scale > 1 {
        let _ = console.set_render_scale(cfg.scale);
    }

    let mut shadow_rdp = if cfg.full_wasm {
        None
    } else {
        console.enable_rdp_tap();
        let mut rdp = PacketRdp::new(console.memory().len() as u32);
        rdp.set_render_scale(cfg.scale);
        Some(rdp)
    };

    let mut pkt_console = if cfg.full_wasm {
        match PacketConsole::new(&rom, &opts) {
            Ok(mut pc) => {
                let _ = pc.set_render_scale(cfg.scale);
                Some(pc)
            }
            Err(why) => {
                return failed_report(
                    display_name,
                    format!("PacketConsole::new failed: {why}"),
                    0,
                    0,
                );
            }
        }
    } else {
        None
    };

    runner.reset();

    let mut pkt_buf = Vec::new();
    let mut ref_rgba = Vec::new();
    if let Some(state_path) = &cfg.savestate {
        let raw = match std::fs::read(state_path) {
            Ok(b) => b,
            Err(why) => {
                return failed_report(
                    display_name,
                    format!("read savestate {}: {why}", state_path.display()),
                    0,
                    0,
                );
            }
        };
        let state = match unwrap_savestate(&raw) {
            Ok(s) => s,
            Err(why) => return failed_report(display_name, why, 0, 0),
        };
        if let Err(why) = console.load_state(state) {
            return failed_report(display_name, format!("Console::load_state: {why}"), 0, 0);
        }
        if let Some(pc) = pkt_console.as_mut()
            && let Err(why) = pc.load_state(state)
        {
            return failed_report(display_name, format!("PacketConsole::load_state: {why}"), 0, 0);
        }
        if cfg.roundtrip_state
            && let Some(pc) = pkt_console.as_mut()
        {
            // Verify bidirectional WASM (`PRDP`) -> Desktop (`RealRdp`) savestate portability:
            // save from PacketConsole and immediately load into desktop Vulkan Console.
            let wasm_state = match pc.save_state() {
                Ok(b) => b,
                Err(why) => {
                    return failed_report(
                        display_name,
                        format!("PacketConsole::save_state: {why}"),
                        0,
                        0,
                    );
                }
            };
            if let Err(why) = console.load_state(&wasm_state) {
                return failed_report(
                    display_name,
                    format!("Desktop Console::load_state(WASM PRDP): {why}"),
                    0,
                    0,
                );
            }
        }
    }

    let mut samples: Vec<FrameMetrics> = Vec::new();
    let mut cleared_targets: Vec<u32> = Vec::new();
    let mut worst_img: Option<WorstSnapshot> = None;
    let mut total_ops = 0u64;
    let mut total_tris = 0u64;
    let mut total_fb_tex_ops = 0u64;
    let mut writebacks = 0u64;

    let script = trace::find_script(scripts, &display_name);

    for frame in 1..=cfg.frames {
        let pads = if let Some(sc) = script {
            sc.pad_at(frame)
        } else {
            script_pads(frame, cfg.savestate.is_some())
        };
        if let Err(why) = console.run_frame(pads, false) {
            return failed_report(
                display_name,
                format!("run_frame {frame} failed: {why}"),
                samples.len(),
                frame,
            );
        }

        let want_compare = frame % cfg.sample_every == 0 || frame == cfg.frames;
        let want_dump =
            cfg.dump_ops_frame.is_some_and(|df| frame >= df.saturating_sub(2) && frame <= df);

        let vi_regs = if let Some(pc) = pkt_console.as_mut() {
            if let Err(why) = pc.run_frame(pads, true) {
                return failed_report(
                    display_name,
                    format!("PacketConsole run_frame {frame} failed: {why}"),
                    samples.len(),
                    frame,
                );
            }
            let _ = pc.write_gpu_packet(&mut pkt_buf);
            pc.vi_registers()
        } else {
            let words = console.take_rdp_tap();
            let vi = console.vi_registers();
            let rdp = shadow_rdp.as_mut().unwrap();
            if !words.is_empty() || want_compare || want_dump {
                rdp.copy_rdram_snapshot(console.memory());
            }
            if !words.is_empty() {
                rdp.commands(&words);
            }
            let _ = rdp.write_packet(&vi, &mut pkt_buf);
            vi
        };

        let parsed = match parse_n64r(&pkt_buf) {
            Ok(p) => p,
            Err(why) => return failed_report(display_name, why, samples.len(), frame),
        };

        if want_dump {
            dump_parsed_ops(&display_name, frame, &vi_regs, &parsed);
        }

        total_ops += u64::from(parsed.draw_op_count);
        total_tris += u64::from(parsed.vertex_count / 3);
        let mut frame_fb_ops = 0u32;
        for i in 0..parsed.draw_op_count as usize {
            if (parsed.draw_ops_u32[i * 28 + 5] & (1 << 15)) != 0 {
                frame_fb_ops += 1;
            }
        }
        total_fb_tex_ops += u64::from(frame_fb_ops);

        let cand_out = runner.run_packet(&parsed, want_compare && !parsed.vi_blank);

        // In --full-wasm mode, optionally deliver the 1x GPU->"N64F" readback into PacketConsole
        // RDRAM (simulating WebGpuN64Renderer / WebGl2N64Renderer's async feedback channel).
        if let Some(pc) = pkt_console.as_mut() {
            if cfg.clear_fb {
                // Simulate a cold WASM boot where desktop `n64-rdp` never populated RDRAM
                // framebuffers: zero each color target's RDRAM slice once on first sighting
                // before any N64F writeback populates it.
                for &(addr, w1x, h1x, fmt_sz) in &parsed.targets {
                    let bpp = if (fmt_sz >> 4) == 3 { 4u32 } else { 2u32 };
                    if w1x >= 160 && h1x >= 120 && !cleared_targets.contains(&addr) {
                        cleared_targets.push(addr);
                        let start = (addr & 0x00FF_FFFF) as usize;
                        let len = (w1x * h1x * bpp) as usize;
                        let mem = pc.memory_mut();
                        if start + len <= mem.len() {
                            mem[start..start + len].fill(0);
                        }
                    }
                }
            }
            if cfg.writeback
                && let Some(payload) = runner.readback_n64f(&parsed)
            {
                pc.apply_gpu_feedback(N64F_FORMAT, &payload);
                writebacks += 1;
            }
        }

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
                let (ref_norm, cand_norm) = align_vi_crop(
                    &ref_rgba,
                    (pic.width, pic.height),
                    &cand_rgba,
                    (cw, ch),
                    &console.vi_registers(),
                    cfg.scale,
                );
                let m = compare_rgba(&ref_norm, &cand_norm);
                samples.push(FrameMetrics {
                    frame,
                    psnr: m.psnr_db,
                    mae: m.mae,
                    bad_pct: m.bad_pixel_pct,
                    ops: parsed.draw_op_count,
                    tris: parsed.vertex_count / 3,
                    tmem_ups: parsed.tmem_uploads.len(),
                    fb_tex_ops: frame_fb_ops,
                    vi_from_rdram: parsed.vi_from_rdram,
                });

                if worst_img.as_ref().is_none_or(|w| m.psnr_db < w.psnr) {
                    worst_img = Some(WorstSnapshot {
                        frame,
                        psnr: m.psnr_db,
                        w: cw,
                        h: ch,
                        ref_rgba: ref_norm.clone(),
                        cand_rgba: cand_norm.clone(),
                    });
                }
                if cfg.save_all_diffs && m.psnr_db < cfg.psnr_threshold {
                    let fname = format!(
                        "{}_f{:04}_psnr{:.1}.png",
                        sanitize_filename(rom_path),
                        frame,
                        m.psnr_db
                    );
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
            format!("{}_worst_f{:04}_psnr{:.1}.png", sanitize_filename(rom_path), w.frame, w.psnr);
        let _ = write_triptych_png(&cfg.out_dir.join(fname), w.w, w.h, &w.ref_rgba, &w.cand_rgba);
    }

    let fast_hle_ms = if cfg.cpu_check {
        let mut hle_opts = Options::default();
        hle_opts.graphics.device = cfg.gpu.clone();
        hle_opts.settings[6] = 0;
        hle_opts.settings[7] = 1;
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
            ok_cpu.then(|| ct0.elapsed().as_secs_f64() * 1000.0 / check_frames as f64)
        } else {
            None
        }
    } else {
        None
    };

    let elapsed_s = t0.elapsed().as_secs_f64();
    let mut extra = format!("{total_ops:>8} {total_tris:>9} {total_fb_tex_ops:>7}");
    if cfg.full_wasm {
        extra.push_str(&format!("  wb={writebacks}"));
    }
    if let Some(ms) = fast_hle_ms {
        extra.push_str(&format!("  fast_hle={ms:.2}ms/f"));
    }

    if samples.is_empty() {
        return GameReport {
            name: display_name,
            ok: true,
            note: format!("no non-blank sampled frames ({elapsed_s:.1}s)"),
            frames_compared: 0,
            min_psnr: 0.0,
            avg_psnr: 0.0,
            worst_frame: 0,
            worst_mae: 0.0,
            worst_bad_pct: 0.0,
            extra,
        };
    }

    let worst = samples.iter().min_by(|a, b| a.psnr.total_cmp(&b.psnr)).unwrap();
    let avg_psnr = samples.iter().map(|s| s.psnr).sum::<f64>() / samples.len() as f64;
    let note = format!(
        "{elapsed_s:.1}s | worst f{} (ops={} tris={} tmem={} fb={} rdram={})",
        worst.frame, worst.ops, worst.tris, worst.tmem_ups, worst.fb_tex_ops, worst.vi_from_rdram
    );
    GameReport {
        name: display_name,
        ok: true,
        note,
        frames_compared: samples.len(),
        min_psnr: worst.psnr,
        avg_psnr,
        worst_frame: worst.frame,
        worst_mae: worst.mae,
        worst_bad_pct: worst.bad_pct,
        extra,
    }
}

fn parse_args() -> Result<Config, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut mode = Mode::ImageCompare;
    let mut gpu = None;
    let mut mjs_path = PathBuf::from("apps/n64emu-wasm/n64emu-gpu.mjs");
    let mut roms = Vec::new();
    let mut out_dir = PathBuf::from("/tmp/n64-wasm-compare");
    let mut frames = 750u64;
    let mut sample_every = 75u64;
    let mut scale = 1u32;
    let mut use_hle_console = true;
    let mut full_wasm = false;
    let mut writeback = true;
    let mut clear_fb = false;
    let mut roundtrip_state = false;
    let mut savestate = None;
    let mut cpu_check = false;
    let mut save_all_diffs = false;
    let mut psnr_threshold = 32.0f64;
    let mut dump_ops_frame = None;
    let mut threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8).min(24);
    let mut dedupe_region = true;
    let mut target_frames = vec![220u64, 460, 720];
    let mut rgb_tol = 16u32;
    let mut z_tol_milli = 50u32;
    let mut bisect = false;
    let mut bisect_min_px = 32u32;
    let mut limit = None;
    let mut play_inputs = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--record-traces" => {
                i += 1;
                mode = Mode::RecordTraces(PathBuf::from(
                    args.get(i).ok_or("--record-traces needs output dir")?,
                ));
            }
            "--mem-compare" => mode = Mode::MemCompare,
            "--audit-states" => mode = Mode::AuditStates,
            "--sweep-health" => mode = Mode::SweepHealth,
            "--bisect" => bisect = true,
            "--all-regions" => dedupe_region = false,
            "--threads" => {
                i += 1;
                threads =
                    args.get(i).ok_or("--threads needs N")?.parse().map_err(|e| format!("{e}"))?;
            }
            "--targets" => {
                i += 1;
                let spec = args.get(i).ok_or("--targets needs comma list")?;
                target_frames = spec
                    .split(',')
                    .map(|s| s.trim().parse::<u64>().map_err(|e| format!("{e}")))
                    .collect::<Result<Vec<_>, _>>()?;
            }
            "--rgb-tol" => {
                i += 1;
                rgb_tol =
                    args.get(i).ok_or("--rgb-tol needs N")?.parse().map_err(|e| format!("{e}"))?;
            }
            "--z-tol" => {
                i += 1;
                z_tol_milli =
                    args.get(i).ok_or("--z-tol needs N")?.parse().map_err(|e| format!("{e}"))?;
            }
            "--bisect-min" => {
                i += 1;
                bisect_min_px = args
                    .get(i)
                    .ok_or("--bisect-min needs N")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--play-inputs" => {
                i += 1;
                play_inputs = Some(PathBuf::from(args.get(i).ok_or("--play-inputs needs path")?));
            }
            "--limit" => {
                i += 1;
                limit = Some(
                    args.get(i).ok_or("--limit needs N")?.parse().map_err(|e| format!("{e}"))?,
                );
            }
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
            "--full-wasm" => full_wasm = true,
            "--no-writeback" => writeback = false,
            "--clear-fb" => clear_fb = true,
            "--roundtrip-state" => roundtrip_state = true,
            "--savestate" => {
                i += 1;
                savestate = Some(PathBuf::from(args.get(i).ok_or("--savestate needs path")?));
            }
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
        return Err(USAGE.into());
    }
    Ok(Config {
        mode,
        gpu,
        mjs_path,
        roms,
        out_dir,
        frames,
        sample_every: sample_every.max(1),
        scale: scale.clamp(1, 4),
        use_hle_console,
        full_wasm,
        writeback,
        clear_fb,
        roundtrip_state,
        savestate,
        cpu_check,
        save_all_diffs,
        psnr_threshold,
        dump_ops_frame,
        threads,
        dedupe_region,
        target_frames,
        rgb_tol,
        z_tol_milli,
        bisect,
        bisect_min_px,
        limit,
        play_inputs,
    })
}

const USAGE: &str = "usage: n64emu-wasm-compare [--record-traces DIR | --mem-compare [--bisect] | --audit-states | --sweep-health] [--gpu NAME] [--frames 750] [--targets 220,460,720] [--threads N] [--limit N] INPUT...";

fn main() -> ExitCode {
    if matches!(std::env::args().nth(1).as_deref(), Some("-h" | "--help" | "help")) {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(why) => {
            eprintln!("error: {why}");
            return ExitCode::FAILURE;
        }
    };

    match &cfg.mode {
        Mode::RecordTraces(trace_dir) => {
            let mut discovered = trace::discover_roms(&cfg.roms, cfg.dedupe_region);
            if let Some(lim) = cfg.limit {
                discovered.truncate(lim);
            }
            let state_raw = cfg.savestate.as_ref().and_then(|p| std::fs::read(p).ok());
            let state_slice = state_raw.as_deref().and_then(|b| unwrap_savestate(b).ok());
            let scripts = match &cfg.play_inputs {
                Some(p) => match trace::load_play_inputs(p) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::FAILURE;
                    }
                },
                None => Vec::new(),
            };
            trace::record_library_traces(
                &discovered,
                trace_dir,
                cfg.frames,
                &cfg.target_frames,
                cfg.threads,
                state_slice,
                &scripts,
            );
            return ExitCode::SUCCESS;
        }
        Mode::MemCompare => {
            let mut runner = match WgpuN64Runner::new(&cfg.mjs_path, cfg.gpu.as_deref()) {
                Ok(r) => r,
                Err(why) => {
                    eprintln!("error: {why}");
                    return ExitCode::FAILURE;
                }
            };
            if let Err(why) = oracle::run_mem_compare(
                &cfg.roms,
                &mut runner,
                cfg.gpu.as_deref(),
                cfg.rgb_tol,
                cfg.z_tol_milli,
                cfg.bisect,
                cfg.bisect_min_px,
                if cfg.save_all_diffs { Some(cfg.out_dir.as_path()) } else { None },
                cfg.scale,
            ) {
                eprintln!("error: {why}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Mode::AuditStates => {
            let mut runner = match WgpuN64Runner::new(&cfg.mjs_path, cfg.gpu.as_deref()) {
                Ok(r) => r,
                Err(why) => {
                    eprintln!("error: {why}");
                    return ExitCode::FAILURE;
                }
            };
            if let Err(why) =
                oracle::run_state_audit(&cfg.roms, &mut runner, cfg.gpu.as_deref(), cfg.rgb_tol)
            {
                eprintln!("error: {why}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Mode::SweepHealth => {
            let mut discovered = trace::discover_roms(&cfg.roms, cfg.dedupe_region);
            if let Some(lim) = cfg.limit {
                discovered.truncate(lim);
            }
            sweep::run_sweep_health(&discovered, cfg.frames, cfg.threads, &cfg.out_dir);
            return ExitCode::SUCCESS;
        }
        Mode::ImageCompare => {}
    }

    let mut runner = match WgpuN64Runner::new(&cfg.mjs_path, cfg.gpu.as_deref()) {
        Ok(r) => r,
        Err(why) => {
            eprintln!("error: {why}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "n64emu-wasm-compare: wgpu=\"{}\" wgsl=\"{}\" mode={} scale={}x frames={} sample_every={} roms={}",
        runner.adapter_name(),
        cfg.mjs_path.display(),
        if cfg.full_wasm {
            if cfg.writeback { "full-wasm+N64F" } else { "full-wasm(no-wb)" }
        } else {
            "shadow-tap"
        },
        cfg.scale,
        cfg.frames,
        cfg.sample_every,
        cfg.roms.len()
    );

    let scripts = match &cfg.play_inputs {
        Some(p) => match trace::load_play_inputs(p) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => Vec::new(),
    };

    let mut reports = Vec::with_capacity(cfg.roms.len());
    for (idx, rom_path) in cfg.roms.iter().enumerate() {
        let s = run_game(rom_path, &cfg, &mut runner, &scripts);
        println!(
            "[{:02}/{:02}] {:38} | cmp={:2} minPSNR={:5.2} avgPSNR={:5.2} MAE={:5.2} bad={:5.1}% | {}",
            idx + 1,
            cfg.roms.len(),
            &s.name[..s.name.len().min(38)],
            s.frames_compared,
            s.min_psnr,
            s.avg_psnr,
            s.worst_mae,
            s.worst_bad_pct,
            s.note
        );
        reports.push(s);
    }

    print_ranked_summary(&mut reports, "     Ops      Tris  FB-Tex");
    println!("Diff PNGs (PSNR < {:.1} dB) saved in: {}", cfg.psnr_threshold, cfg.out_dir.display());
    ExitCode::SUCCESS
}

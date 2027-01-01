//! Compact replayable RDP trace format (`.rdpt`) and parallel CPU-only ROM library harvester.
//!
//! Captures 64-bit RDP command streams, VI registers, and only the 4 KiB RDRAM pages touched by
//! texture loads / framebuffers using headless `PacketConsole` (zero Vulkan overhead during
//! recording, so 16+ CPU threads can sweep a full N64 library in seconds).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use forge_wasm_compare::{read_rom_or_zip, sanitize_filename};
use n64_rdp_packet::command_length;
use n64emu_core::{BUTTONS, Options, PacketConsole, Pad};

const RDPT_MAGIC: [u8; 4] = *b"RDPT";
const RDPT_VERSION: u32 = 1;
const PAGE_SIZE: usize = 4096;
const N64_EXTS: &[&str] = &[".z64", ".v64", ".n64"];
const MAX_ROM_BYTES: u64 = 128 << 20;

/// One timed input rule parsed from `tools/play-inputs.txt`.
#[derive(Clone, Debug)]
pub(crate) struct PlayInputRule {
    from: u64,
    to: u64,
    every: Option<u64>,
    buttons: u16,
    stick: Option<(i8, i8)>,
}

/// Complete gameplay input script for one game from `tools/play-inputs.txt`.
#[derive(Clone, Debug)]
pub(crate) struct PlayScript {
    pub(crate) title: String,
    pub(crate) play_frame: u64,
    pub(crate) rules: Vec<PlayInputRule>,
}

impl PlayScript {
    pub(crate) fn pad_at(&self, frame: u64) -> [Pad; 4] {
        let mut pads = [Pad { buttons: 0, x: 0, y: 0 }; 4];
        for r in &self.rules {
            if frame >= r.from && frame <= r.to {
                let active = match r.every {
                    Some(ev) => (frame - r.from) % ev < 5,
                    None => true,
                };
                if active {
                    pads[0].buttons |= r.buttons;
                    if let Some((x, y)) = r.stick {
                        pads[0].x = x;
                        pads[0].y = y;
                    }
                }
            }
        }
        pads
    }
}

/// Parses `tools/play-inputs.txt` into per-title gameplay input scripts.
pub(crate) fn load_play_inputs(path: &Path) -> Result<Vec<PlayScript>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut scripts: Vec<PlayScript> = Vec::new();
    let mut in_then = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let Some((title, tail)) = rest.split_once(']') else { continue };
            let play_frame = tail.trim().parse::<u64>().unwrap_or(1800);
            scripts.push(PlayScript {
                title: title.trim().to_string(),
                play_frame,
                rules: Vec::new(),
            });
            in_then = false;
            continue;
        }
        let Some(cur) = scripts.last_mut() else { continue };
        if line == "then" {
            in_then = true;
            continue;
        }
        let Some((span_spec, action)) = line.split_once(':') else { continue };
        let (range_part, every) = if let Some((r, e)) = span_spec.split_once('/') {
            (r, e.parse::<u64>().ok().filter(|&v| v > 0))
        } else {
            (span_spec, None)
        };
        let Some((f_s, t_s)) = range_part.split_once('-') else { continue };
        let (Ok(mut from), Ok(mut to)) = (f_s.parse::<u64>(), t_s.parse::<u64>()) else {
            continue;
        };
        if in_then {
            from += cur.play_frame;
            to += cur.play_frame;
        }
        let mut buttons = 0u16;
        let mut stick = None;
        if let Some((xs, ys)) = action.split_once(',') {
            if let (Ok(x), Ok(y)) = (xs.trim().parse::<i8>(), ys.trim().parse::<i8>()) {
                stick = Some((x, y));
            }
        } else {
            for tok in action.split('+') {
                let id = tok.trim();
                if let Some(bit) = BUTTONS.iter().position(|b| b.id == id) {
                    buttons |= 1u16 << bit;
                }
            }
        }
        cur.rules.push(PlayInputRule { from, to, every, buttons, stick });
    }
    Ok(scripts)
}

pub(crate) fn find_script<'a>(
    scripts: &'a [PlayScript],
    game_name: &str,
) -> Option<&'a PlayScript> {
    let base = game_name.split('(').next().unwrap_or(game_name).trim().to_ascii_lowercase();
    scripts.iter().find(|s| s.title.to_ascii_lowercase() == base)
}

/// One captured frame window inside a `.rdpt` trace.
#[derive(Clone, Debug)]
pub(crate) struct TraceFrame {
    /// Original emulator frame index.
    pub(crate) frame_num: u64,
    /// VI registers at end of this frame.
    pub(crate) vi_regs: [u32; 14],
    /// State-setup + frame 64-bit RDP command words.
    pub(crate) words: Vec<u64>,
    /// Sparse 4 KiB RDRAM pages `(page_byte_addr, page_bytes)` required to replay `words`.
    pub(crate) pages: Vec<(u32, Vec<u8>)>,
}

/// Replayable multi-frame RDP trace for one N64 game.
#[derive(Clone, Debug)]
pub(crate) struct RdpTrace {
    pub(crate) game_name: String,
    pub(crate) rdram_size: u32,
    pub(crate) frames: Vec<TraceFrame>,
}

/// Tracks persistent RDP register state across frames so any captured frame starts with the exact
/// active register state (`SetColorImage`, `SetZImage`, `SetScissor`, `SetOtherModes`, etc.).
#[derive(Clone, Default)]
struct RdpRegShadow {
    color_img: Option<u64>,
    z_img: Option<u64>,
    tex_img: Option<u64>,
    scissor: Option<u64>,
    other_modes: Option<u64>,
    combine: Option<u64>,
    env_color: Option<u64>,
    prim_color: Option<u64>,
    blend_color: Option<u64>,
    fog_color: Option<u64>,
    fill_color: Option<u64>,
    prim_depth: Option<u64>,
    tiles: [Option<u64>; 8],
    tile_sizes: [Option<u64>; 8],
}

impl RdpRegShadow {
    fn observe(&mut self, words: &[u64]) {
        let mut at = 0usize;
        while at < words.len() {
            let w0 = words[at];
            let len = command_length(w0);
            if at + len > words.len() {
                break;
            }
            let cmd = ((w0 >> 56) & 0x3F) as u8;
            match cmd {
                0x2D => self.scissor = Some(w0),
                0x2E => self.prim_depth = Some(w0),
                0x2F => self.other_modes = Some(w0),
                0x32 => self.tile_sizes[((w0 >> 24) & 7) as usize] = Some(w0),
                0x35 => self.tiles[((w0 >> 24) & 7) as usize] = Some(w0),
                0x37 => self.fill_color = Some(w0),
                0x38 => self.fog_color = Some(w0),
                0x39 => self.blend_color = Some(w0),
                0x3A => self.prim_color = Some(w0),
                0x3B => self.env_color = Some(w0),
                0x3C => self.combine = Some(w0),
                0x3D => self.tex_img = Some(w0),
                0x3E => self.z_img = Some(w0),
                0x3F => self.color_img = Some(w0),
                _ => {}
            }
            at += len;
        }
    }

    fn emit_prefix(&self, out: &mut Vec<u64>) {
        for w in [
            self.z_img,
            self.color_img,
            self.tex_img,
            self.scissor,
            self.other_modes,
            self.combine,
            self.env_color,
            self.prim_color,
            self.blend_color,
            self.fog_color,
            self.fill_color,
            self.prim_depth,
        ]
        .into_iter()
        .flatten()
        {
            out.push(w);
        }
        for i in 0..8 {
            if let Some(w) = self.tiles[i] {
                out.push(w);
            }
            if let Some(w) = self.tile_sizes[i] {
                out.push(w);
            }
        }
    }
}

/// Counts draw primitives (`Triangle`, `TexRect`, `FillRect`) in a command stream.
pub(crate) fn count_draw_cmds(words: &[u64]) -> (u32, u32) {
    let mut tris = 0u32;
    let mut rects = 0u32;
    let mut at = 0usize;
    while at < words.len() {
        let w0 = words[at];
        let len = command_length(w0);
        if at + len > words.len() {
            break;
        }
        let cmd = ((w0 >> 56) & 0x3F) as u8;
        match cmd {
            0x08..=0x0F => tris += 1,
            0x24 | 0x25 | 0x36 => rects += 1,
            _ => {}
        }
        at += len;
    }
    (tris, rects)
}

/// Computes every 4 KiB RDRAM page address touched by texture loads (`LoadTile`, `LoadBlock`,
/// `LoadTlut`) or referenced as color/Z targets inside `words`.
fn collect_referenced_pages(words: &[u64], rdram_len: usize) -> BTreeSet<u32> {
    let mut pages = BTreeSet::new();
    let mut mark_range = |start: usize, len: usize| {
        if start >= rdram_len || len == 0 {
            return;
        }
        let end = start.saturating_add(len).min(rdram_len);
        let p0 = start & !(PAGE_SIZE - 1);
        let p1 = (end.saturating_sub(1)) & !(PAGE_SIZE - 1);
        let mut p = p0;
        while p <= p1 {
            pages.insert(p as u32);
            p += PAGE_SIZE;
        }
    };

    let mut tex_addr = 0usize;
    let mut tex_w = 1usize;
    let mut tex_sz = 2usize;

    let mut at = 0usize;
    while at < words.len() {
        let w0 = words[at];
        let len = command_length(w0);
        if at + len > words.len() {
            break;
        }
        let cmd = ((w0 >> 56) & 0x3F) as u8;
        match cmd {
            0x3D => {
                // SetTextureImage
                tex_sz = ((w0 >> 51) & 3) as usize;
                tex_w = (((w0 >> 32) & 0x3FF) as usize) + 1;
                tex_addr = (w0 as usize) & 0x00FF_FFFF;
            }
            0x30 => {
                // LoadTlut
                let uls = ((w0 >> 44) & 0xFFF) as usize >> 2;
                let ult = ((w0 >> 32) & 0xFFF) as usize >> 2;
                let lrs = ((w0 >> 12) & 0xFFF) as usize >> 2;
                let count = lrs.saturating_sub(uls) + 1;
                let start = tex_addr + (ult * tex_w + uls) * 2;
                mark_range(start, count * 2 + 16);
            }
            0x33 => {
                // LoadBlock
                let uls = ((w0 >> 44) & 0xFFF) as usize;
                let ult = ((w0 >> 32) & 0xFFF) as usize;
                let lrs = ((w0 >> 12) & 0xFFF) as usize;
                let count = lrs.saturating_sub(uls) + 1;
                let (start, bytes) = match tex_sz {
                    0 => (tex_addr + (ult * tex_w + uls) / 2, count.div_ceil(2)),
                    1 => (tex_addr + ult * tex_w + uls, count),
                    2 => (tex_addr + (ult * tex_w + uls) * 2, count * 2),
                    _ => (tex_addr + (ult * tex_w + uls) * 4, count * 4),
                };
                mark_range(start, bytes.min(4096) + 64);
            }
            0x34 => {
                // LoadTile
                let x0 = ((w0 >> 44) & 0xFFF) as usize >> 2;
                let y0 = ((w0 >> 32) & 0xFFF) as usize >> 2;
                let x1 = ((w0 >> 12) & 0xFFF) as usize >> 2;
                let y1 = (w0 & 0xFFF) as usize >> 2;
                if x1 >= x0 && y1 >= y0 {
                    let row_start = y0 * tex_w + x0;
                    let row_end = y1 * tex_w + x1 + 1;
                    let (start, end) = match tex_sz {
                        0 => (tex_addr + row_start / 2, tex_addr + row_end.div_ceil(2)),
                        1 => (tex_addr + row_start, tex_addr + row_end),
                        2 => (tex_addr + row_start * 2, tex_addr + row_end * 2),
                        _ => (tex_addr + row_start * 4, tex_addr + row_end * 4),
                    };
                    mark_range(start, end.saturating_sub(start) + 64);
                }
            }
            _ => {}
        }
        at += len;
    }
    pages
}

impl RdpTrace {
    /// Serializes this trace to a compact binary `.rdpt` file.
    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        let mut out = Vec::with_capacity(64 * 1024);
        out.extend_from_slice(&RDPT_MAGIC);
        out.extend_from_slice(&RDPT_VERSION.to_le_bytes());
        out.extend_from_slice(&self.rdram_size.to_le_bytes());
        out.extend_from_slice(&(self.frames.len() as u32).to_le_bytes());
        let name_bytes = self.game_name.as_bytes();
        out.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(name_bytes);

        for f in &self.frames {
            out.extend_from_slice(&f.frame_num.to_le_bytes());
            for r in f.vi_regs {
                out.extend_from_slice(&r.to_le_bytes());
            }
            out.extend_from_slice(&(f.words.len() as u32).to_le_bytes());
            for &w in &f.words {
                out.extend_from_slice(&w.to_le_bytes());
            }
            out.extend_from_slice(&(f.pages.len() as u32).to_le_bytes());
            for (addr, data) in &f.pages {
                out.extend_from_slice(&addr.to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(data);
            }
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
    }

    /// Loads a `.rdpt` trace file from disk.
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        if raw.len() < 20 || raw[0..4] != RDPT_MAGIC {
            return Err(format!("invalid rdpt magic in {}", path.display()));
        }
        let mut off = 4usize;
        let read_u32 = |off: &mut usize| -> Result<u32, String> {
            if *off + 4 > raw.len() {
                return Err("truncated rdpt u32".into());
            }
            let v = u32::from_le_bytes(raw[*off..*off + 4].try_into().unwrap());
            *off += 4;
            Ok(v)
        };
        let read_u64 = |off: &mut usize| -> Result<u64, String> {
            if *off + 8 > raw.len() {
                return Err("truncated rdpt u64".into());
            }
            let v = u64::from_le_bytes(raw[*off..*off + 8].try_into().unwrap());
            *off += 8;
            Ok(v)
        };
        let ver = read_u32(&mut off)?;
        if ver != RDPT_VERSION {
            return Err(format!("unsupported rdpt version {ver}"));
        }
        let rdram_size = read_u32(&mut off)?;
        let frame_count = read_u32(&mut off)? as usize;
        let name_len = read_u32(&mut off)? as usize;
        if off + name_len > raw.len() {
            return Err("truncated game name".into());
        }
        let game_name = String::from_utf8_lossy(&raw[off..off + name_len]).into_owned();
        off += name_len;

        let mut frames = Vec::with_capacity(frame_count);
        for _ in 0..frame_count {
            let frame_num = read_u64(&mut off)?;
            let mut vi_regs = [0u32; 14];
            for r in &mut vi_regs {
                *r = read_u32(&mut off)?;
            }
            let word_count = read_u32(&mut off)? as usize;
            let mut words = Vec::with_capacity(word_count);
            for _ in 0..word_count {
                words.push(read_u64(&mut off)?);
            }
            let page_count = read_u32(&mut off)? as usize;
            let mut pages = Vec::with_capacity(page_count);
            for _ in 0..page_count {
                let addr = read_u32(&mut off)?;
                let len = read_u32(&mut off)? as usize;
                if off + len > raw.len() {
                    return Err("truncated rdpt page".into());
                }
                pages.push((addr, raw[off..off + len].to_vec()));
                off += len;
            }
            frames.push(TraceFrame { frame_num, vi_regs, words, pages });
        }
        Ok(Self { game_name, rdram_size, frames })
    }
}

/// Scripted input schedule for automated sweeps: boots past logos, pauses briefly on title/intro
/// screens (e.g. SM64 Mario face), then pulses Start + A to enter menus and 3D gameplay.
fn sweep_pads(frame: u64) -> [Pad; 4] {
    let mut pads = [Pad { buttons: 0, x: 0, y: 0 }; 4];
    let btn_a: u16 = 1 << 0;
    let btn_start: u16 = 1 << 3;
    if (260..266).contains(&frame) || (420..426).contains(&frame) || (560..566).contains(&frame) {
        pads[0].buttons = btn_start;
    } else if (330..336).contains(&frame)
        || (490..496).contains(&frame)
        || (660..666).contains(&frame)
        || (740..746).contains(&frame)
        || (820..826).contains(&frame)
        || (900..906).contains(&frame)
        || (980..986).contains(&frame)
        || (1060..1066).contains(&frame)
        || (1140..1146).contains(&frame)
    {
        pads[0].buttons = btn_a;
    } else if frame >= 1250 {
        // Gentle forward stick input during gameplay so characters move / render shadows.
        pads[0].y = 56;
    }
    pads
}

/// Records up to `targets.len()` active RDP frames from a single ROM using CPU-only `PacketConsole`.
pub(crate) fn record_rom_trace(
    rom_path: &Path,
    max_frames: u64,
    target_frames: &[u64],
    savestate: Option<&[u8]>,
    script: Option<&PlayScript>,
) -> Result<RdpTrace, String> {
    let display_name = rom_path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let rom = read_rom_or_zip(rom_path, N64_EXTS, MAX_ROM_BYTES)?;
    let opts = Options::default();
    let mut pc = PacketConsole::new(&rom, &opts).map_err(|e| format!("PacketConsole::new: {e}"))?;
    pc.enable_rdp_tap();
    if let Some(state) = savestate {
        pc.load_state(state).map_err(|e| format!("load_state: {e}"))?;
    }

    let rdram_size = pc.memory().len() as u32;
    let mut shadow = RdpRegShadow::default();
    let mut captured = Vec::new();
    let effective_targets: Vec<u64> = if let Some(sc) = script {
        vec![520, sc.play_frame + 60, sc.play_frame + 180, sc.play_frame + 300]
    } else {
        target_frames.to_vec()
    };
    let effective_max =
        if let Some(sc) = script { (sc.play_frame + 360).max(max_frames) } else { max_frames };
    let mut next_target_idx = 0usize;
    let mut best_fallback: Option<(u32, TraceFrame)> = None;
    let mut pkt_scratch = Vec::new();

    for frame in 1..=effective_max {
        let pads = if savestate.is_some() {
            [Pad { buttons: 0, x: 0, y: 0 }; 4]
        } else if let Some(sc) = script {
            sc.pad_at(frame)
        } else {
            sweep_pads(frame)
        };
        pc.run_frame(pads, true).map_err(|e| format!("run_frame {frame}: {e}"))?;
        let words = pc.take_rdp_tap();
        // Flush PacketRdp's internal queues every frame so memory stays bounded.
        let _ = pc.write_gpu_packet(&mut pkt_scratch);

        let vi_regs = pc.vi_registers();
        let color_type = vi_regs[0] & 3;
        let (tris, rects) = count_draw_cmds(&words);
        let draw_total = tris + rects;

        let build_snapshot = |shadow: &RdpRegShadow, pc: &mut PacketConsole| -> TraceFrame {
            let mut full_words = Vec::with_capacity(words.len() + 32);
            shadow.emit_prefix(&mut full_words);
            full_words.extend_from_slice(&words);
            let mem = pc.memory();
            let page_addrs = collect_referenced_pages(&full_words, mem.len());
            let mut pages = Vec::with_capacity(page_addrs.len());
            for addr in page_addrs {
                let start = addr as usize;
                let end = (start + PAGE_SIZE).min(mem.len());
                pages.push((addr, mem[start..end].to_vec()));
            }
            TraceFrame { frame_num: frame, vi_regs, words: full_words, pages }
        };

        if color_type >= 2 && draw_total >= 4 {
            // Keep the richest frame seen so far in case targets are late or sparse.
            let score = tris * 3 + rects;
            if best_fallback.as_ref().is_none_or(|(best, _)| score > *best) {
                best_fallback = Some((score, build_snapshot(&shadow, &mut pc)));
            }
        }

        if next_target_idx < effective_targets.len()
            && frame >= effective_targets[next_target_idx]
            && color_type >= 2
            && draw_total >= 6
        {
            captured.push(build_snapshot(&shadow, &mut pc));
            next_target_idx += 1;
            if next_target_idx >= effective_targets.len() {
                break;
            }
        }

        shadow.observe(&words);
    }

    if captured.is_empty()
        && let Some((_, fb)) = best_fallback
    {
        captured.push(fb);
    }

    Ok(RdpTrace { game_name: display_name, rdram_size, frames: captured })
}

/// Discovers ROM files in `dir`, optionally deduplicating multi-region / beta variants so one
/// canonical retail dump per title is selected (USA > Japan, USA > Europe > Japan).
pub(crate) fn discover_roms(inputs: &[PathBuf], dedupe_region: bool) -> Vec<PathBuf> {
    let mut raw = Vec::new();
    for p in inputs {
        if p.is_dir() {
            if let Ok(rd) = fs::read_dir(p) {
                for entry in rd.flatten() {
                    let ep = entry.path();
                    if ep.is_file() {
                        let ext = ep
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|s| s.to_ascii_lowercase())
                            .unwrap_or_default();
                        if matches!(ext.as_str(), "zip" | "z64" | "v64" | "n64") {
                            raw.push(ep);
                        }
                    }
                }
            }
        } else {
            raw.push(p.clone());
        }
    }
    raw.sort();
    if !dedupe_region {
        return raw;
    }

    let from_dir = inputs.iter().any(|p| p.is_dir());
    let mut by_title: BTreeMap<String, (i32, PathBuf)> = BTreeMap::new();
    for path in raw {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        // Skip non-retail dumps (betas, prototypes, demos, kiosks, Wii VC, Switch Online,
        // LodgeNet, add-on/dev hardware, aftermarket/unlicensed, test programs, cheat carts)
        // when sweeping a directory.
        let lower = stem.to_ascii_lowercase();
        if from_dir
            && (lower.contains("(beta")
                || lower.contains("(proto")
                || lower.contains("(demo")
                || lower.contains("(kiosk")
                || lower.contains("(unl)")
                || lower.contains("(aftermarket")
                || lower.contains("(test program")
                || lower.contains("(pirate")
                || lower.contains("(sample")
                || lower.contains("(wii virtual console")
                || lower.contains("(switch online")
                || lower.contains("(lodgenet")
                || lower.contains("(add-on")
                || lower.contains("(competition")
                || lower.contains("(not for resale")
                || lower.contains("wide-boy64")
                || lower.contains("action replay")
                || lower.contains("gameshark"))
        {
            continue;
        }
        let base = stem.split('(').next().unwrap_or(&stem).trim().to_ascii_lowercase();
        let rank = if stem.contains("(USA)") {
            100
        } else if stem.contains("(Japan, USA)") || stem.contains("(USA, Europe)") {
            90
        } else if stem.contains("(Europe)") {
            70
        } else if stem.contains("(Japan)") {
            50
        } else {
            40
        } + if stem.contains("(Rev ") { 5 } else { 0 }
            - if lower.contains("lodgenet")
                || lower.contains("kiosk")
                || lower.contains("competition")
                || lower.contains("not for resale")
            {
                30
            } else {
                0
            };

        let replace = by_title.get(&base).is_none_or(|(r, _)| rank > *r);
        if replace {
            by_title.insert(base, (rank, path));
        }
    }
    by_title.into_values().map(|(_, p)| p).collect()
}

/// Multi-threaded CPU-only trace capture across a list of ROMs.
pub(crate) fn record_library_traces(
    roms: &[PathBuf],
    out_dir: &Path,
    max_frames: u64,
    target_frames: &[u64],
    threads: usize,
    savestate: Option<&[u8]>,
    play_scripts: &[PlayScript],
) {
    let filtered: Vec<PathBuf>;
    let roms: &[PathBuf] = if !play_scripts.is_empty() {
        filtered = roms
            .iter()
            .filter(|p| {
                let name = p.file_stem().unwrap_or_default().to_string_lossy();
                find_script(play_scripts, &name).is_some()
            })
            .cloned()
            .collect();
        &filtered
    } else {
        roms
    };
    let t0 = Instant::now();
    let total = roms.len();
    let next_idx = AtomicUsize::new(0);
    let ok_count = AtomicUsize::new(0);
    let frame_count = AtomicUsize::new(0);
    let skip_count = AtomicUsize::new(0);
    let print_lock = Mutex::new(());
    let workers = threads.max(1).min(total.max(1));

    println!(
        "Recording RDP traces for {total} ROM(s) using {workers} CPU thread(s) -> {} (max_frames={max_frames}, targets={target_frames:?}, scripts={})",
        out_dir.display(),
        play_scripts.len()
    );

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= total {
                        break;
                    }
                    let rom_path = &roms[i];
                    let stem = sanitize_filename(rom_path);
                    let out_path = out_dir.join(format!("{stem}.rdpt"));
                    let game_name = rom_path.file_stem().unwrap_or_default().to_string_lossy();
                    let script = find_script(play_scripts, &game_name);
                    let t_rom = Instant::now();
                    match record_rom_trace(rom_path, max_frames, target_frames, savestate, script) {
                        Ok(trace) if !trace.frames.is_empty() => {
                            let nf = trace.frames.len();
                            let total_words: usize =
                                trace.frames.iter().map(|f| f.words.len()).sum();
                            let total_pages: usize =
                                trace.frames.iter().map(|f| f.pages.len()).sum();
                            if let Err(e) = trace.save(&out_path) {
                                let _g = print_lock.lock().unwrap();
                                eprintln!(
                                    "[{:03}/{:03}] ERR save {}: {e}",
                                    i + 1,
                                    total,
                                    trace.game_name
                                );
                            } else {
                                ok_count.fetch_add(1, Ordering::Relaxed);
                                frame_count.fetch_add(nf, Ordering::Relaxed);
                                let _g = print_lock.lock().unwrap();
                                println!(
                                    "[{:03}/{:03}] {:42} | {}f words={:<6} pages={:<4} ({:.2}s)",
                                    i + 1,
                                    total,
                                    &trace.game_name[..trace.game_name.len().min(42)],
                                    nf,
                                    total_words,
                                    total_pages,
                                    t_rom.elapsed().as_secs_f64()
                                );
                            }
                        }
                        Ok(trace) => {
                            skip_count.fetch_add(1, Ordering::Relaxed);
                            let _g = print_lock.lock().unwrap();
                            println!(
                                "[{:03}/{:03}] {:42} | no active RDP frames ({:.2}s)",
                                i + 1,
                                total,
                                &trace.game_name[..trace.game_name.len().min(42)],
                                t_rom.elapsed().as_secs_f64()
                            );
                        }
                        Err(e) => {
                            skip_count.fetch_add(1, Ordering::Relaxed);
                            let _g = print_lock.lock().unwrap();
                            println!(
                                "[{:03}/{:03}] {:42} | FAIL: {e}",
                                i + 1,
                                total,
                                rom_path.file_stem().unwrap_or_default().to_string_lossy()
                            );
                        }
                    }
                }
            });
        }
    });

    println!(
        "Recorded {} trace(s) ({} frames, {} skipped/failed) in {:.1}s -> {}",
        ok_count.load(Ordering::Relaxed),
        frame_count.load(Ordering::Relaxed),
        skip_count.load(Ordering::Relaxed),
        t0.elapsed().as_secs_f64(),
        out_dir.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_roms_filters_non_retail_dumps_from_directories_and_dedupes_regions() {
        let dir = std::env::temp_dir().join(format!("n64_discover_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let files = [
            "Mario Tennis (USA).zip",
            "Mario Tennis (USA) (Wii Virtual Console).zip",
            "Mario Tennis (USA) (LodgeNet).zip",
            "GoldenEye 007 (USA).zip",
            "GoldenEye 007 (USA, Europe) (Switch Online).zip",
            "Nintendo 64 Modem (Japan) (Add-on).zip",
            "Wide-Boy64 CGB (World) (v1.02).zip",
            "EEPROM & SRAM Erase Program (USA) (v1.2) (LodgeNet).zip",
            "40 Winks (USA) (Aftermarket) (Unl).zip",
            "Donkey Kong 64 (USA) (Demo) (Kiosk).zip",
            "Banjo-Tooie (Europe).zip",
            "Banjo-Tooie (USA).zip",
        ];
        for f in files {
            fs::write(dir.join(f), b"").unwrap();
        }

        let found = discover_roms(std::slice::from_ref(&dir), true);
        let names: Vec<String> =
            found.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(
            names,
            vec!["Banjo-Tooie (USA).zip", "GoldenEye 007 (USA).zip", "Mario Tennis (USA).zip"]
        );

        // Explicit single-file path must still be accepted even if it has a non-retail tag.
        let explicit = dir.join("Wide-Boy64 CGB (World) (v1.02).zip");
        let single = discover_roms(std::slice::from_ref(&explicit), true);
        assert_eq!(single, vec![explicit]);

        let _ = fs::remove_dir_all(&dir);
    }
}

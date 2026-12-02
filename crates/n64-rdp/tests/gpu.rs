//! What the RDP draws, on a real Vulkan device. [`device`] says which devices these tests may use.

mod device;
mod lists;

use forge_state::{StateIo, Stateful};
use lists::{List, Modes, Scene, Step, checksum};
use n64_rdp::{Gpu, Memory, Rdp, RdpState};

/// The devices that tests may use, with their names and kinds. A note is printed for each that they may not, and when there is none.
fn gpus() -> Vec<(String, device::Kind, Gpu)> {
    if let Err(why) =
        device::own_shader_cache(std::env::var("MESA_SHADER_CACHE_DIR").ok().as_deref())
    {
        println!("{why}");
        return Vec::new();
    }
    let choice = std::env::var(device::CHOICE).ok();
    let found = match n64_rdp::Device::all() {
        Ok(found) => found,
        Err(e) => {
            println!("no Vulkan, so nothing was tested: {e}");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for candidate in found {
        let kind = device::Kind::from_vulkan(candidate.kind());
        match device::allowed(kind, candidate.name(), choice.as_deref()) {
            Ok(()) => {
                // One that may be used but cannot be is a fault, and not a reason to pass.
                let gpu = candidate.open().unwrap_or_else(|e| panic!("{}: {e}", candidate.name()));
                println!("testing on {:?}", candidate.name());
                out.push((candidate.name().to_string(), kind, gpu));
            }
            Err(why) => println!("{why}"),
        }
    }
    if out.is_empty() {
        println!("there is no device that tests may use, so nothing was tested");
    }
    out
}

#[test]
#[allow(clippy::single_range_in_vec_init)]
fn one_filled_rectangle_is_in_memory_after_finish_and_nothing_else_changed() {
    for (name, _, gpu) in gpus() {
        let (mut rdp, mut memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
        memory.write(0x1000..0x9000).fill(0x11);
        let before = memory.bytes().to_vec();
        let mut list = List::default();
        list.color_image(0, 2, 32, 0x2000).scissor(0, 0, 32 * 4, 32 * 4, 0, 0);
        list.modes(&Modes { cycle: 3, ..Modes::default() }).fill_color(0xABCD_1234);
        // From pixel 4 up to and with 11, on lines 2 up to and with 5.
        list.fill_rectangle(4 * 4, 2 * 4, 11 * 4, 5 * 4).sync_full();
        rdp.commands(&list.words, &mut memory).unwrap();
        assert_eq!(rdp.pending_writes(), [0x2000..0x2400], "{name}");
        assert_eq!(memory.bytes(), before, "{name}: nothing is seen before finish");
        rdp.finish(&mut memory).unwrap();
        assert!(rdp.pending().is_empty() && rdp.pending_writes().is_empty());

        let mut expected = before;
        for y in 2..6 {
            for x in 4..12 {
                let color: [u8; 2] = if x % 2 == 0 { [0xAB, 0xCD] } else { [0x12, 0x34] };
                expected[0x2000 + (y * 32 + x) * 2..][..2].copy_from_slice(&color);
            }
        }
        let wrong: Vec<usize> =
            (0..expected.len()).filter(|i| expected[*i] != memory.bytes()[*i]).collect();
        assert!(
            wrong.is_empty(),
            "{name}: {} bytes differ, the first at {:#x?}",
            wrong.len(),
            wrong.first()
        );
    }
}

/// Runs a scene, and gives the checksums of RDRAM, its ninth bits and TMEM.
fn run(gpu: &Gpu, scene: &Scene, copy_all: bool) -> [u64; 3] {
    run_with_pictures(gpu, scene, copy_all, false).0
}

/// The same, and with `pictures` the checksums of its pictures too. Each picture's field is its number in the scene.
fn run_with_pictures(
    gpu: &Gpu,
    scene: &Scene,
    copy_all: bool,
    pictures: bool,
) -> ([u64; 3], Vec<u64>) {
    let mut sums = Vec::new();
    let mut rgba = Vec::new();
    let (mut rdp, mut memory) = Rdp::new(gpu, scene.size).unwrap();
    rdp.copy_all(copy_all);
    for step in &scene.steps {
        match step {
            Step::Write(address, bytes) => {
                memory.write(*address..address + bytes.len() as u32).copy_from_slice(bytes)
            }
            Step::Commands(words) => rdp.commands(words, &mut memory).unwrap(),
            Step::Finish => rdp.finish(&mut memory).unwrap(),
            Step::Picture(registers) if pictures => {
                let field = sums.len() as u64;
                let picture = rdp
                    .picture(&n64_rdp::ViRegisters(*registers), field, &mut memory, &mut rgba)
                    .unwrap();
                assert_eq!(rgba.len(), picture.width as usize * picture.height as usize * 4);
                sums.push(checksum(&rgba));
            }
            Step::Picture(_) => {}
        }
    }
    let state = rdp.save(&mut memory).unwrap();
    ([checksum(memory.bytes()), checksum(memory.ninth()), checksum(state.tmem())], sums)
}

/// `N64_RDP_MANY`: how many scenes of each kind. When it is not set, there is one of each kind but `long`, and a note says so: llvmpipe needs
/// many minutes to compile the hundreds of shaders of one such scene. `N64_RDP_RESULTS`: a file for the checksums of each scene, as
/// the program that runs the original prints them. It needs exactly one device.
#[test]
fn each_scene_gives_the_same_when_only_the_pending_pages_are_copied() {
    let many = std::env::var("N64_RDP_MANY").ok().and_then(|v| v.parse().ok());
    let gpus = gpus();
    let mut lines = String::new();
    for scene in lists::all(many.unwrap_or(1)) {
        if many.is_none() && scene.name.starts_with("long") {
            println!("{} was not run: N64_RDP_MANY is not set", scene.name);
            continue;
        }
        for (name, kind, gpu) in &gpus {
            if scene.name.starts_with("wild") && !device::random_allowed(*kind, name) {
                println!(
                    "{} was not run on {name}: random commands are for a CPU device only",
                    scene.name
                );
                continue;
            }
            let sums = run(gpu, &scene, false);
            assert_eq!(
                sums,
                run(gpu, &scene, true),
                "{} on {name}: a page was forgotten",
                scene.name
            );
            let [rdram, ninth, tmem] = sums;
            lines += &format!("{} {rdram:016x} {ninth:016x} {tmem:016x}\n", scene.name);
        }
    }
    if let Ok(file) = std::env::var("N64_RDP_RESULTS") {
        assert_eq!(gpus.len(), 1, "results are for one device");
        std::fs::write(file, lines).unwrap();
    }
}

#[test]
fn a_batch_without_enough_room_is_an_error_and_changes_no_memory() {
    for (name, _, gpu) in gpus() {
        let mut list = List::default();
        list.color_image(0, 2, 64, 0x2000).scissor(0, 0, 64 * 4, 64 * 4, 0, 0);
        list.modes(&Modes { cycle: 3, ..Modes::default() }).fill_color(0x1234_5678);
        // It covers 8 by 8 squares.
        list.fill_rectangle(0, 0, 63 * 4, 63 * 4).sync_full();
        for (limit, fits) in [(64, true), (63, false), (1, false), (0, false)] {
            let (mut rdp, mut memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
            rdp.limit_squares(limit).unwrap();
            memory.write(0..0x1_0000).fill(0x5A);
            let before = (memory.bytes().to_vec(), memory.ninth().to_vec());
            rdp.commands(&list.words, &mut memory).unwrap();
            let result = rdp.finish(&mut memory);
            if fits {
                result.unwrap();
                assert_ne!(memory.bytes(), before.0, "{name}: limit {limit}");
                continue;
            }
            let error = result.unwrap_err();
            assert!(!error.device_lost, "{name}: {error}");
            assert!(
                memory.bytes() == before.0 && memory.ninth() == before.1,
                "{name}: limit {limit}"
            );
            // Nothing goes on after that.
            assert_eq!(rdp.commands(&list.words, &mut memory), Err(error.clone()));
            assert_eq!(rdp.finish(&mut memory), Err(error.clone()));
            assert_eq!(rdp.save(&mut memory), Err(error));
            assert!(memory.bytes() == before.0, "{name}: limit {limit}");
        }
    }
}

/// A 16-bit image of 32 by 32 pixels at `address`, filled with one color.
fn filled(address: u32, color: u32) -> Vec<u64> {
    let mut list = List::default();
    list.color_image(0, 2, 32, address).scissor(0, 0, 32 * 4, 32 * 4, 0, 0);
    list.modes(&Modes { cycle: 3, ..Modes::default() }).fill_color(color).fill_rectangle(
        0,
        0,
        31 * 4,
        31 * 4,
    );
    list.words
}

#[test]
fn a_state_can_be_loaded_before_or_after_the_console_s_bytes_with_commands_still_pending() {
    for (name, _, gpu) in gpus() {
        for (submitted, state_first) in [(false, false), (false, true), (true, false), (true, true)]
        {
            let what = format!("{name}: submitted {submitted}, state first {state_first}");
            let (mut rdp, mut memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
            rdp.commands(&filled(0x2000, 0x1111_2222), &mut memory).unwrap();
            let state = rdp.save(&mut memory).unwrap();
            let bytes = memory.bytes().to_vec();
            assert_eq!(bytes[0x2000..0x2004], [0x11, 0x11, 0x22, 0x22], "{what}");

            // Work that must not reach memory any more, in the same pages and in others.
            let mut later = filled(0x2000, 0xAAAA_AAAA);
            later.extend(filled(0x8000, 0xBBBB_BBBB));
            if submitted {
                later.push(0x29 << 56);
            }
            rdp.commands(&later, &mut memory).unwrap();
            assert!(!rdp.pending().is_empty());
            let mut loaded = bytes.clone();
            loaded[0x2000..0x2800].fill(0x77);
            loaded[0x9000..0x9010].fill(0x99);
            if state_first {
                rdp.load(&state, &mut memory).unwrap();
            }
            memory.write(0..0x40_0000).copy_from_slice(&loaded);
            if !state_first {
                rdp.load(&state, &mut memory).unwrap();
            }
            assert!(rdp.pending().is_empty() && rdp.pending_writes().is_empty(), "{what}");
            rdp.finish(&mut memory).unwrap();
            assert!(memory.bytes() == loaded, "{what}: the console's bytes changed");
            assert_eq!(rdp.save(&mut memory).unwrap(), state, "{what}");

            // The GPU has the loaded bytes too: this draws only a part of a page, and the rest of it stays.
            let mut part = List::default();
            part.color_image(0, 2, 32, 0x2000).scissor(0, 0, 32 * 4, 32 * 4, 0, 0);
            part.modes(&Modes { cycle: 3, ..Modes::default() })
                .fill_color(0x3333_3333)
                .fill_rectangle(0, 0, 31 * 4, 0);
            rdp.commands(&part.words, &mut memory).unwrap();
            rdp.finish(&mut memory).unwrap();
            loaded[0x2000..0x2040].fill(0x33);
            assert!(memory.bytes() == loaded, "{what}: the GPU had other bytes");
        }
    }
}

#[test]
fn a_list_goes_on_from_a_state_in_its_middle_as_if_nothing_had_happened() {
    let scenes = lists::all(1);
    for (name, _, gpu) in gpus() {
        for scene in scenes.iter().filter(|s| {
            ["loads-0", "reused-0", "triangles7-0", "noise7-0"].contains(&s.name.as_str())
        }) {
            let expected = run(&gpu, scene, false);
            let words: Vec<u64> = scene
                .steps
                .iter()
                .flat_map(
                    |s| if let Step::Commands(words) = s { words.clone() } else { Vec::new() },
                )
                .collect();
            let mut cuts = vec![0];
            while let Some(first) = words.get(*cuts.last().unwrap()) {
                cuts.push(cuts.last().unwrap() + n64_rdp::length(*first));
            }
            let middle = cuts[cuts.len() / 2];
            let (mut rdp, mut memory) = Rdp::new(&gpu, scene.size).unwrap();
            for step in &scene.steps {
                if let Step::Write(address, bytes) = step {
                    memory.write(*address..address + bytes.len() as u32).copy_from_slice(bytes);
                }
            }
            rdp.commands(&words[..middle], &mut memory).unwrap();
            let state = rdp.save(&mut memory).unwrap();
            // Through a stream, into a new RDP.
            let mut io = StateIo::save();
            state.clone().state(&mut io);
            let mut read = RdpState::default();
            let mut io = StateIo::load(io.into_bytes());
            read.state(&mut io);
            assert_eq!(io.failed(), None);
            assert_eq!(read, state);
            let (mut second, mut copy) = Rdp::new(&gpu, scene.size).unwrap();
            copy.write(0..scene.size).copy_from_slice(memory.bytes());
            second.load(&read, &mut copy).unwrap();
            assert_eq!(second.save(&mut copy).unwrap(), state, "{} on {name}", scene.name);
            second.commands(&words[middle..], &mut copy).unwrap();
            let end = second.save(&mut copy).unwrap();
            let sums = [checksum(copy.bytes()), checksum(copy.ninth()), checksum(end.tmem())];
            assert_eq!(sums, expected, "{} on {name}", scene.name);

            // Another size refuses it, and nothing changes.
            let other = if scene.size == 0x40_0000 { 0x80_0000 } else { 0x40_0000 };
            let (mut third, mut memory) = Rdp::new(&gpu, other).unwrap();
            let before = third.save(&mut memory).unwrap();
            assert!(third.load(&state, &mut memory).is_err());
            assert_eq!(third.save(&mut memory).unwrap(), before);
        }
    }
}

#[test]
fn after_a_reset_only_memory_is_left_and_another_rdp_s_memory_is_refused() {
    for (name, _, gpu) in gpus() {
        let (mut rdp, mut memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
        let new = rdp.save(&mut memory).unwrap();
        let mut list = filled(0x2000, 0x1234_1234);
        list.extend(
            &lists::all(1)[0]
                .steps
                .iter()
                .find_map(|s| if let Step::Commands(w) = s { Some(w.clone()) } else { None })
                .unwrap(),
        );
        rdp.commands(&list, &mut memory).unwrap();
        rdp.reset(&mut memory).unwrap();
        assert_eq!(memory.bytes()[0x2000..0x2004], [0x12, 0x34, 0x12, 0x34], "{name}");
        memory.write_ninth(0..0x40_0000 / 8).fill(0xFF);
        assert_eq!(rdp.save(&mut memory).unwrap(), new, "{name}");

        let (mut other, mut its_memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
        assert!(
            rdp.finish(&mut its_memory).is_err() && rdp.commands(&list, &mut its_memory).is_err()
        );
        assert!(other.save(&mut memory).is_err());
        // That was a wrong call, and both go on with their own memory.
        rdp.finish(&mut memory).unwrap();
        other.finish(&mut its_memory).unwrap();
        assert!(Rdp::new(&gpu, 0x20_0000).is_err() && Rdp::new(&gpu, 0).is_err());
    }
}

/// `cargo test --release -p n64-rdp --test gpu typical -- --ignored --nocapture`. It checks nothing but that all frames work.
/// **The times are those of one machine,** and other programs that use the GPU change them.
#[test]
#[ignore = "it only measures"]
fn how_long_a_typical_frame_takes() {
    let choice = std::env::var(device::CHOICE).ok();
    if gpus().is_empty() {
        return;
    }
    for found in n64_rdp::Device::all().unwrap() {
        if device::allowed(device::Kind::from_vulkan(found.kind()), found.name(), choice.as_deref())
            .is_err()
        {
            continue;
        }
        // Off, on, on, off.
        for robust in [false, true, true, false] {
            let gpu = found.open_with(robust).unwrap();
            let (mut rdp, mut memory) = Rdp::new(&gpu, 0x80_0000).unwrap();
            let textures = lists::Random(5).bytes(0x1_0000);
            memory.write(0x30_0000..0x31_0000).copy_from_slice(&textures);
            let mut times = Vec::new();
            for frame in 0..200 {
                let list = lists::typical_frame(frame);
                // The game changes one texture in each frame.
                memory.write(0x30_0000..0x30_0800).copy_from_slice(&textures[..0x800]);
                let start = std::time::Instant::now();
                rdp.commands(&list, &mut memory).unwrap();
                let given = start.elapsed();
                rdp.finish(&mut memory).unwrap();
                times.push((start.elapsed(), given));
            }
            let first = times[0].0;
            times.drain(..20);
            times.sort();
            let (middle, given) = times[times.len() / 2];
            let (best, worst) = (times[0].0, times[times.len() - 1].0);
            println!(
                "{}: robust access {robust}: first frame {first:.1?}; frames 21 to 200: middle {middle:.2?} (of that, commands() took {given:.2?}), \
                 from {best:.2?} to {worst:.2?}; overlaps {:?}",
                found.name(),
                rdp.overlaps()
            );
        }
    }
}

/// Random, broken and extreme commands. Few different modes, as each one is a shader to compile.
fn broken(seed: u64) -> (u32, Vec<Vec<u64>>) {
    let mut r = lists::Random(seed);
    let size = if r.bit() == 0 { 0x40_0000 } else { 0x80_0000 };
    let modes: Vec<u64> = (0..3).map(|_| 0x2F << 56 | r.next() & 0x00FF_FFFF_FFFF_FFFF).collect();
    let combines: Vec<u64> =
        (0..2).map(|_| 0x3C << 56 | r.next() & 0x00FF_FFFF_FFFF_FFFF).collect();
    // Tiles are in shaders' states too, by their format and size.
    let formats: Vec<u64> = (0..2).map(|_| r.below(32) << 51).collect();
    let mut groups = Vec::new();
    for _ in 0..3 {
        let mut words = Vec::new();
        for _ in 0..100 {
            let mut word = r.next();
            let command = match r.below(24) {
                0 => {
                    words.push(modes[r.below(3) as usize]);
                    continue;
                }
                1 => {
                    words.push(combines[r.below(2) as usize]);
                    continue;
                }
                2..=8 => 0x08 + r.below(8),
                9 | 10 => [0x24, 0x25, 0x36][r.below(3) as usize],
                11..=13 => [0x30, 0x33, 0x34][r.below(3) as usize],
                14 | 15 => {
                    words.push(
                        0x35 << 56
                            | formats[r.below(2) as usize]
                            | r.next() & 0x0003_FFFF_FFFF_FFFF,
                    );
                    continue;
                }
                16 => 0x32,
                17 => 0x2D,
                18 => 0x3F,
                19 => 0x3E,
                20 => 0x3D,
                // Registers that no shader is compiled for, and what is no command.
                21 => [0x2A, 0x2B, 0x2C, 0x2E, 0x37, 0x38, 0x39, 0x3A, 0x3B][r.below(9) as usize],
                22 => 0x29,
                _ => [0x00, 0x05, 0x10, 0x23, 0x26, 0x27, 0x28, 0x31][r.below(8) as usize],
            };
            if matches!(command, 0x3D..=0x3F) && r.bit() == 0 {
                // At the end of RDRAM, past it, and at the end of what an address can say.
                let edge = [u64::from(size), 0x100_0000, 2 * u64::from(size)][r.below(3) as usize];
                word = word & !0xFF_FFFF | edge.wrapping_sub(r.below(64)) & 0xFF_FFFF;
            }
            if r.below(4) == 0 {
                // All zeros or ones in some of its parts.
                let part = 0xFFFF << (r.below(4) * 16);
                word = if r.bit() == 0 { word & !part } else { word | part };
            }
            let first = word & 0x00FF_FFFF_FFFF_FFFF | command << 56 | (r.below(4)) << 62;
            words.push(first);
            for _ in 1..n64_rdp::length(first) {
                let word = r.next();
                words.push(match r.below(6) {
                    0 => 0,
                    1 => u64::MAX,
                    2 => 0x8000_0000_7FFF_FFFF,
                    3 => word & 0x00FF_FFFF_000F_FFFF,
                    _ => word,
                });
            }
        }
        // At times, the last command is not whole.
        if r.bit() == 0 {
            words.extend([0x0F << 56 | r.next() >> 8, r.next()]);
        }
        groups.push(words);
    }
    (size, groups)
}

/// Runs the commands, and checks after each `finish` that nothing else changed.
fn run_broken(name: &str, gpu: &Gpu, seed: u64, copy_all: bool) -> [u64; 3] {
    let (size, groups) = broken(seed);
    let (mut rdp, mut memory) = Rdp::new(gpu, size).unwrap();
    rdp.copy_all(copy_all);
    let mut r = lists::Random(!seed);
    let bytes = r.bytes(size as usize);
    memory.write(0..size).copy_from_slice(&bytes);
    let ninth = r.bytes(size as usize / 8);
    memory.write_ninth(0..size / 8).copy_from_slice(&ninth);
    for words in &groups {
        let before = (memory.bytes().to_vec(), memory.ninth().to_vec());
        rdp.commands(words, &mut memory).unwrap_or_else(|e| panic!("seed {seed} on {name}: {e}"));
        let writes = rdp.pending_writes().to_vec();
        let inside = |list: &[std::ops::Range<u32>], at: u32| list.iter().any(|w| w.contains(&at));
        for write in &writes {
            assert!(
                write.end <= size
                    && inside(rdp.pending(), write.start)
                    && inside(rdp.pending(), write.end - 1),
                "seed {seed}"
            );
        }
        rdp.finish(&mut memory).unwrap_or_else(|e| panic!("seed {seed} on {name}: {e}"));
        for page in (0..size).step_by(n64_rdp::PAGE as usize).filter(|page| !inside(&writes, *page))
        {
            let (at, length) = (page as usize, n64_rdp::PAGE as usize);
            assert!(
                memory.bytes()[at..at + length] == before.0[at..at + length],
                "seed {seed} on {name}: page {page:#x} changed"
            );
            let (at, length) = (at / 8, length / 8);
            assert!(
                memory.ninth()[at..at + length] == before.1[at..at + length],
                "seed {seed} on {name}: ninth bits of {page:#x}"
            );
        }
    }
    let state = rdp.save(&mut memory).unwrap_or_else(|e| panic!("seed {seed} on {name}: {e}"));
    let overlaps = rdp.overlaps();
    println!("seed {seed}: {size:#x} bytes, {overlaps:?}");
    [checksum(memory.bytes()), checksum(memory.ninth()), checksum(state.tmem())]
}

/// `N64_RDP_SEED=5 cargo test --release -p n64-rdp --test gpu broken -- --ignored --nocapture`: one seed for each process, so that a crash is one seed's.
/// **It only ever runs on a CPU device.**
#[test]
#[ignore = "it needs N64_RDP_SEED, and a process for each seed"]
fn broken_commands_stay_inside_of_their_memory_and_give_the_same_each_time() {
    let seed = std::env::var("N64_RDP_SEED")
        .expect("N64_RDP_SEED is not set")
        .parse()
        .expect("N64_RDP_SEED is a number");
    let mut ran = 0;
    for (name, kind, gpu) in gpus() {
        if !device::random_allowed(kind, &name) {
            println!("not run on {name}: random commands are for a CPU device only");
            continue;
        }
        let first = run_broken(&name, &gpu, seed, false);
        assert_eq!(
            first,
            run_broken(&name, &gpu, seed, false),
            "seed {seed} on {name}: two runs differ"
        );
        assert_eq!(
            first,
            run_broken(&name, &gpu, seed, true),
            "seed {seed} on {name}: a page was forgotten"
        );
        ran += 1;
    }
    assert!(ran > 0, "there was no device that this may run on");
    println!("seed {seed} passed");
}

/// `N64_RDP_SEED=39 N64_RDP_UNTIL=120 ...`: runs a seed's commands up to one of them, 12 times, and prints which bytes differ, with how often color and
/// depth overlapped. It is for making a failure smaller, and only ever runs on a CPU device.
#[test]
#[ignore = "it is for looking at one seed"]
fn look_at_one_seed() {
    let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let seed = number("N64_RDP_SEED").expect("N64_RDP_SEED is not set");
    let (size, groups) = broken(seed);
    let words: Vec<u64> = groups.concat();
    let mut commands = Vec::new();
    let mut rest = &words[..];
    while let Some((command, left)) =
        rest.first().and_then(|first| rest.split_at_checked(n64_rdp::length(*first)))
    {
        commands.push(command);
        rest = left;
    }
    let until = number("N64_RDP_UNTIL").unwrap_or(commands.len() as u64) as usize;
    let list: Vec<u64> = commands[..until.min(commands.len())].concat();
    for (name, kind, gpu) in gpus() {
        if !device::random_allowed(kind, &name) {
            continue;
        }
        let mut results: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut overlaps = None;
        for _ in 0..12 {
            let (mut rdp, mut memory) = Rdp::new(&gpu, size).unwrap();
            let mut r = lists::Random(!seed);
            let bytes = r.bytes(size as usize);
            memory.write(0..size).copy_from_slice(&bytes);
            rdp.commands(&list, &mut memory).unwrap();
            rdp.finish(&mut memory).unwrap();
            overlaps = Some(rdp.overlaps());
            results.push((memory.bytes().to_vec(), memory.ninth().to_vec()));
        }
        let differ: Vec<usize> = (0..size as usize)
            .filter(|at| results.iter().any(|result| result.0[*at] != results[0].0[*at]))
            .collect();
        let ninth = (0..size as usize / 8)
            .filter(|at| results.iter().any(|result| result.1[*at] != results[0].1[*at]))
            .count();
        println!(
            "LOOK {name}: {until} of {} commands, {overlaps:?}: {} bytes and {ninth} ninth bytes differ; from {:x?} to {:x?}",
            commands.len(),
            differ.len(),
            differ.first(),
            differ.last()
        );
    }
}

/// `N64_RDP_PICTURES=file`: the checksums of each scene's pictures, after those of its memory. **Only on a CPU device for now:** the VI's registers in
/// these lists are random.
#[test]
fn each_picture_is_the_same_twice() {
    for (name, kind, gpu) in gpus() {
        if !device::random_allowed(kind, &name) {
            println!("not run on {name}: the VI's registers here are random");
            continue;
        }
        let mut lines = String::new();
        for scene in lists::all(3)
            .iter()
            .filter(|s| s.steps.iter().any(|step| matches!(step, Step::Picture(_))))
        {
            let (memory, pictures) = run_with_pictures(&gpu, scene, false, true);
            assert_eq!(
                run_with_pictures(&gpu, scene, false, true),
                (memory, pictures.clone()),
                "{} on {name}",
                scene.name
            );
            let all: Vec<String> =
                memory.iter().chain(&pictures).map(|v| format!("{v:016x}")).collect();
            lines += &format!("{} {}\n", scene.name, all.join(" "));
        }
        if let Ok(file) = std::env::var("N64_RDP_PICTURES") {
            std::fs::write(file, lines).unwrap();
        }
    }
}

/// A front end that makes its own instance and device, gives them to the RDP, and closes them after it. Only on a CPU device, whose name it checks itself.
#[test]
fn a_front_end_s_own_device_draws_the_same_and_stays_the_front_end_s() {
    use ash::vk;
    if device::own_shader_cache(std::env::var("MESA_SHADER_CACHE_DIR").ok().as_deref()).is_err()
        || gpus().is_empty()
    {
        return;
    }
    // SAFETY: this loads the system's Vulkan loader, as the crate does, and keeps it until the end of the test.
    let entry = unsafe { ash::Entry::load() }.unwrap();
    let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
    // SAFETY: the structure lives until the call is over.
    let instance = unsafe {
        entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None)
    }
    .unwrap();
    // SAFETY: the instance is valid, and so is each of its physical devices.
    let physical = unsafe { instance.enumerate_physical_devices() }.unwrap().into_iter().find(
        |physical| unsafe {
            instance.get_physical_device_properties(*physical).device_type
                == vk::PhysicalDeviceType::CPU
        },
    );
    let Some(physical) = physical else {
        println!("no CPU device, so the front end's own device was not tested");
        // SAFETY: nothing was made from it.
        unsafe { instance.destroy_instance(None) };
        return;
    };
    // SAFETY: as above.
    let family = unsafe { instance.get_physical_device_queue_family_properties(physical) }
        .iter()
        .position(|f| f.queue_flags.contains(vk::QueueFlags::COMPUTE))
        .unwrap() as u32;
    let priorities = [1.0];
    let queues = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(family)
        .queue_priorities(&priorities)];
    let names = [ash::khr::_8bit_storage::NAME.as_ptr()];
    let mut storage16 =
        vk::PhysicalDevice16BitStorageFeatures::default().storage_buffer16_bit_access(true);
    let mut storage8 =
        vk::PhysicalDevice8BitStorageFeatures::default().storage_buffer8_bit_access(true);
    let info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&names)
        .push_next(&mut storage16)
        .push_next(&mut storage8);
    // SAFETY: llvmpipe has this extension and these features, and the structures live until the call is over.
    let device = unsafe { instance.create_device(physical, &info, None) }.unwrap();
    // SAFETY: one queue of this family was made.
    let queue = unsafe { device.get_device_queue(family, 0) };
    let queue_lock = std::sync::Arc::new(std::sync::Mutex::new(()));
    let handles = n64_rdp::FrontEnd {
        instance: instance.clone(),
        physical,
        device: device.clone(),
        queue,
        family,
        small_types: false,
        queue_lock: queue_lock.clone(),
    };
    {
        // SAFETY: the handles are valid and belong together, the extension and the features were turned on, nobody else uses the queue, and
        // they are closed only after the block, when the Gpu and the Rdp are gone.
        let gpu = unsafe { Gpu::from_front_end(handles) }.unwrap();
        let (mut rdp, mut memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
        rdp.commands(&filled(0x2000, 0x1234_5678), &mut memory).unwrap();
        // The front end holds the queue's lock now and then, as it would to present a picture.
        drop(queue_lock.lock().unwrap());
        rdp.finish(&mut memory).unwrap();
        assert_eq!(memory.bytes()[0x2000..0x2004], [0x12, 0x34, 0x56, 0x78]);
        assert_eq!(memory.bytes()[0x2000 + 32 * 32 * 2 - 2..0x2000 + 32 * 32 * 2], [0x56, 0x78]);
    }
    // SAFETY: nothing of the RDP is left, and the crate does not close a front end's device.
    unsafe {
        device.device_wait_idle().unwrap();
        device.destroy_device(None);
        instance.destroy_instance(None);
    }
}

/// The bytes of an image after `list`, with each kind of poison: a value that every buffer for the work of one batch has before it.
fn with_poisons(gpu: &Gpu, list: &[u64], setup: &dyn Fn(&mut n64_rdp::Rdram)) -> Vec<Vec<u8>> {
    [None, Some(0), Some(u32::MAX), Some(0x5A5A_A5A5)]
        .into_iter()
        .map(|poison| {
            let (mut rdp, mut memory) = Rdp::new(gpu, 0x40_0000).unwrap();
            rdp.poison(poison);
            setup(&mut memory);
            rdp.commands(list, &mut memory).unwrap();
            rdp.finish(&mut memory).unwrap();
            memory.bytes().to_vec()
        })
        .collect()
}

#[test]
fn a_primitive_on_all_1024_lines_looks_only_at_lines_that_its_batch_worked_out() {
    for (name, kind, gpu) in gpus() {
        if !device::random_allowed(kind, &name) {
            continue;
        }
        let mut r = lists::Random(11);
        let texture = r.bytes(32 * 32 * 2);
        let mut list = List::default();
        list.texture_image(0, 2, 32, 0x10_0000);
        list.tile(7, [0, 2], 8, 0, 0, [0; 4], [0; 4]);
        list.tile_area(0x34, 7, [0, 0, 31 * 4, 31 * 4]).pipe_sync();
        list.tile(0, [0, 2], 8, 0, 0, [0, 0, 5, 0], [0, 0, 5, 0]);
        list.tile_area(0x32, 0, [0, 0, 31 * 4, 31 * 4]);
        list.color_image(0, 2, 32, 0x20_0000).depth_image(0x30_0000);
        // The scissor box ends after line 1,023, so the rectangle has all 1,024 lines.
        list.scissor(0, 0, 32 * 4, 0xFFF, 0, 0);
        // One cycle, whose combiner uses texel 1: that is the texel of the next pixel, and at the end of a line, of the next line.
        list.modes(&Modes::default()).primitive(0, 0, u32::MAX);
        list.combine_as([2, 15, 3, 7], [2, 7, 3, 7]);
        // It ends in the middle of pixel 16, which is the last one on each line and is drawn.
        list.texture_rectangle(false, 0, [0, 0, 16 * 4 + 2, 0xFFF], [0, 0], [3 << 10, 1 << 10]);
        list.sync_full();
        let results = with_poisons(&gpu, &list.words, &|memory| {
            memory.write(0x10_0000..0x10_0800).copy_from_slice(&texture);
        });
        let image = 0x20_0000..0x20_0000 + 32 * 1024 * 2;
        let last = 0x20_0000 + (1023 * 32 + 16) * 2;
        assert_ne!(results[0][last..last + 2], [0, 0], "{name}: the last pixel was not drawn");
        for (i, result) in results.iter().enumerate() {
            let differ: Vec<usize> =
                image.clone().filter(|at| result[*at] != results[0][*at]).collect();
            assert!(
                differ.is_empty(),
                "{name}: poison {i} changed {} bytes from {:#x?}",
                differ.len(),
                differ.first()
            );
        }
    }
}

#[test]
fn color_and_depth_at_one_address_with_8_bit_pixels_read_memory_as_it_was_before_the_batch() {
    for (name, kind, gpu) in gpus() {
        if !device::random_allowed(kind, &name) {
            continue;
        }
        let (width, rows) = (640, 100);
        let mut list = List::default();
        // A pixel's depth is in the color of two other pixels, which the same rectangle draws.
        list.color_image(4, 1, width, 0x20_0000).depth_image(0x20_0000);
        list.scissor(0, 0, width * 4, rows * 4, 0, 0);
        list.modes(&Modes { z_compare: 1, z_primitive: 1, ..Modes::default() });
        list.primitive_depth(0x1000, 1).push(0x3C << 56);
        list.fill_rectangle(0, 0, width * 4, rows * 4).sync_full();
        for _ in 0..8 {
            let results = with_poisons(&gpu, &list.words, &|memory| {
                // Depth there is the largest that there is, so that every pixel passes.
                memory.write(0x20_0000..0x24_0000).fill(0xFF);
                memory.write_ninth(0x20_0000 / 8..0x24_0000 / 8).fill(0xFF);
            });
            for result in &results {
                let image = &result[0x20_0000..][..(width * rows) as usize];
                // The rectangle has all 100 lines, as it is drawn in one cycle.
                let drawn = image.iter().filter(|byte| **byte == 0).count();
                assert_eq!(drawn, image.len(), "{name}: some pixels failed their depth test");
            }
        }
    }
}

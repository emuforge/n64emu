//! What the RDP draws, on a real Vulkan device. [`device`] says which devices these tests may use.

mod broken;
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
        // Lines 2 to 5, of 64 bytes each: the bytes, and not the page.
        assert_eq!(rdp.pending_writes(), [0x2080..0x2180], "{name}");
        assert!(rdp.pending().contains(&(0x2000..0x2400)), "{name}: {:x?}", rdp.pending());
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
    run_at_scale(gpu, scene, copy_all, pictures, 1)
}

/// The same, with an upscaled picture at `scale` beside the exact one, and one of those after each exact picture, whose checksum is not kept.
fn run_at_scale(
    gpu: &Gpu,
    scene: &Scene,
    copy_all: bool,
    pictures: bool,
    scale: u32,
) -> ([u64; 3], Vec<u64>) {
    let mut sums = Vec::new();
    let mut rgba = Vec::new();
    let (mut rdp, mut memory) = Rdp::new(gpu, scene.size).unwrap();
    rdp.set_render_scale(scale).unwrap();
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
                // Only what the VI shows, inside of the whole picture, and every dot has alpha 255.
                let [x, y] = picture.at;
                assert!(
                    x + picture.width <= picture.whole[0] && y + picture.height <= picture.whole[1]
                );
                assert!(
                    rgba.as_chunks::<4>().0.iter().all(|dot| dot[3] == 255),
                    "a dot is not opaque"
                );
                sums.push(checksum(&rgba));
                if scale > 1 {
                    let registers = n64_rdp::ViRegisters(*registers);
                    let big =
                        rdp.picture_scaled(&registers, field, &mut memory, &mut rgba).unwrap();
                    assert_eq!(rgba.len(), big.width as usize * big.height as usize * 4);
                    assert_eq!(
                        [big.width, big.height],
                        [picture.width * scale, picture.height * scale]
                    );
                }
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

/// `cargo test --release -p n64-rdp --test gpu one_at_a_time -- --ignored --nocapture`: the CPU's time in [`Rdp::commands`] when a console gives the
/// commands of a typical frame one at a time, and asks for [`Rdp::pending`] after each. It checks nothing. **The times are those of one machine.**
#[test]
#[ignore = "it only measures"]
fn how_long_commands_take_one_at_a_time() {
    for (name, _, gpu) in gpus() {
        let (mut rdp, mut memory) = Rdp::new(&gpu, 0x80_0000).unwrap();
        let textures = lists::Random(5).bytes(0x1_0000);
        memory.write(0x30_0000..0x31_0000).copy_from_slice(&textures);
        let (mut inside, mut calls, mut pages, mut pending_ranges) =
            (std::time::Duration::ZERO, 0u64, 0u64, 0u64);
        let frames = 200;
        for frame in 0..frames {
            let list = lists::typical_frame(frame);
            let mut rest = &list[..];
            while let Some(first) = rest.first() {
                let (command, left) = rest.split_at(n64_rdp::length(*first).min(rest.len()));
                rest = left;
                let start = std::time::Instant::now();
                rdp.commands(command, &mut memory).unwrap();
                let ranges = rdp.pending();
                inside += start.elapsed();
                calls += 1;
                pending_ranges += ranges.len() as u64;
                pages += ranges
                    .iter()
                    .map(|r| u64::from((r.end - r.start) / n64_rdp::PAGE))
                    .sum::<u64>();
            }
            rdp.finish(&mut memory).unwrap();
        }
        println!(
            "{name}: {calls} calls in {frames} frames, {:.2?} in commands() for each frame, {:.2?} for each call; on average {} pages pending in {} ranges",
            inside / frames as u32,
            inside / calls as u32,
            pages / calls,
            pending_ranges / calls
        );
    }
}

/// How one run of a seed differs from the plain one.
#[derive(Clone, Copy, Debug, Default)]
struct Way {
    copy_all: bool,
    poison: Option<u32>,
    /// After so many lists, the state goes through a stream into a new RDP, which goes on with the rest.
    move_after: Option<usize>,
    /// Whether that RDP takes the state before the console writes its bytes.
    state_first: bool,
}

/// The commands of a seed that are kept, for making a failure smaller: `N64_RDP_KEEP`, as numbers of commands over all of its lists, such as `3-17,20`.
/// Without it, all are kept.
fn kept() -> Option<Vec<std::ops::RangeInclusive<usize>>> {
    let text = std::env::var("N64_RDP_KEEP").ok()?;
    let range = |part: &str| {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        first.trim().parse().unwrap()..=last.trim().parse().unwrap()
    };
    Some(text.split(',').filter(|part| !part.trim().is_empty()).map(range).collect())
}

/// The commands of one list that are kept, and the number of the first command of the next list.
fn keep(
    words: &[u64],
    first: usize,
    kept: Option<&[std::ops::RangeInclusive<usize>]>,
) -> (Vec<u64>, usize) {
    let (mut out, mut number, mut rest) = (Vec::new(), first, words);
    while let Some(word) = rest.first() {
        // What is left at the end, if it is no whole command, stays with the last one.
        let length = n64_rdp::length(*word).min(rest.len());
        if kept.is_none_or(|kept| kept.iter().any(|range| range.contains(&number))) {
            out.extend(&rest[..length]);
        }
        rest = &rest[length..];
        number += 1;
    }
    (out, number)
}

/// Says what failed, and whether the device was lost.
fn failed(what: &str, error: &n64_rdp::Error) -> ! {
    let lost = if error.device_lost { "DEVICE LOST: " } else { "" };
    panic!("{lost}{what}: {error}")
}

/// Runs a seed's acts in one way. Gives a checksum of RDRAM with its ninth bits after each list, those of each picture, and at the end those of RDRAM,
/// the ninth bits and TMEM. After each `finish` it checks that no page outside of `pending_writes` changed.
fn run_seed(
    name: &str,
    gpu: &Gpu,
    number: u64,
    seed: &broken::Seed,
    way: Way,
) -> (Vec<u64>, n64_rdp::Overlaps, usize) {
    let what = format!("seed {number} on {name}, {way:?}");
    let new = || {
        let (mut rdp, memory) = Rdp::new(gpu, seed.size).unwrap_or_else(|e| failed(&what, &e));
        rdp.copy_all(way.copy_all);
        rdp.poison(way.poison);
        (rdp, memory)
    };
    let (mut rdp, mut memory) = new();
    let kept = kept();
    let (mut sums, mut rgba, mut lists, mut commands, mut drawn) =
        (Vec::new(), Vec::new(), 0, 0, 0);
    let inside = |list: &[std::ops::Range<u32>], at: u32| list.iter().any(|w| w.contains(&at));
    for act in &seed.acts {
        match act {
            broken::Act::Write(at, bytes) => {
                memory.write(*at..at + bytes.len() as u32).copy_from_slice(bytes);
            }
            broken::Act::WriteNinth(at, bytes) => {
                memory.write_ninth(*at..at + bytes.len() as u32).copy_from_slice(bytes);
            }
            broken::Act::Commands(words) => {
                let (words, next) = keep(words, commands, kept.as_deref());
                commands = next;
                let before = (memory.bytes().to_vec(), memory.ninth().to_vec());
                rdp.commands(&words, &mut memory).unwrap_or_else(|e| failed(&what, &e));
                let writes = rdp.pending_writes().to_vec();
                for write in &writes {
                    assert!(
                        write.end <= seed.size
                            && inside(rdp.pending(), write.start)
                            && inside(rdp.pending(), write.end - 1),
                        "{what}: a write that is not pending"
                    );
                }
                rdp.finish(&mut memory).unwrap_or_else(|e| failed(&what, &e));
                // Nothing outside of what `pending_writes` named changed: with `copy_all`, whole pages come back, so a byte that commands
                // wrote outside of it shows here.
                let mut outside = Vec::new();
                let mut at = 0;
                for write in &writes {
                    outside.push(at..write.start);
                    at = write.end;
                }
                outside.push(at..seed.size);
                for part in outside.into_iter().filter(|part| !part.is_empty()) {
                    let (at, end) = (part.start as usize, part.end as usize);
                    assert!(
                        memory.bytes()[at..end] == before.0[at..end],
                        "{what}: bytes in {part:#x?} changed"
                    );
                    assert!(
                        memory.ninth()[at / 8..end / 8] == before.1[at / 8..end / 8],
                        "{what}: ninth bits in {part:#x?} changed"
                    );
                }
                drawn += before.0.iter().zip(memory.bytes()).filter(|(a, b)| a != b).count();
                sums.push(checksum(memory.bytes()) ^ checksum(memory.ninth()).rotate_left(1));
                lists += 1;
                if way.move_after == Some(lists) {
                    let state = rdp.save(&mut memory).unwrap_or_else(|e| failed(&what, &e));
                    let mut io = StateIo::save();
                    state.clone().state(&mut io);
                    let mut read = RdpState::default();
                    let mut io = StateIo::load(io.into_bytes());
                    read.state(&mut io);
                    assert_eq!(io.failed(), None, "{what}");
                    let (mut second, mut copy) = new();
                    if way.state_first {
                        second.load(&read, &mut copy).unwrap_or_else(|e| failed(&what, &e));
                    }
                    copy.write(0..seed.size).copy_from_slice(memory.bytes());
                    if !way.state_first {
                        second.load(&read, &mut copy).unwrap_or_else(|e| failed(&what, &e));
                    }
                    assert!(
                        copy.ninth() == memory.ninth(),
                        "{what}: the state has other ninth bits"
                    );
                    (rdp, memory) = (second, copy);
                }
            }
            broken::Act::Picture(registers) => {
                let field = sums.len() as u64;
                let picture = rdp
                    .picture(&n64_rdp::ViRegisters(*registers), field, &mut memory, &mut rgba)
                    .unwrap_or_else(|e| failed(&what, &e));
                assert_eq!(
                    rgba.len(),
                    picture.width as usize * picture.height as usize * 4,
                    "{what}"
                );
                let field = picture.field.map_or(0, |f| f as u64 + 1);
                sums.push(checksum(&rgba) ^ u64::from(picture.height) << 40 ^ field << 56);
            }
            broken::Act::Reset => rdp.reset(&mut memory).unwrap_or_else(|e| failed(&what, &e)),
        }
    }
    let state = rdp.save(&mut memory).unwrap_or_else(|e| failed(&what, &e));
    sums.extend([checksum(memory.bytes()), checksum(memory.ninth()), checksum(state.tmem())]);
    if kept.is_some() {
        println!(
            "seed {number}: {commands} commands, {} kept",
            commands_kept(seed, kept.as_deref())
        );
    }
    (sums, rdp.overlaps(), drawn)
}

fn commands_kept(seed: &broken::Seed, kept: Option<&[std::ops::RangeInclusive<usize>]>) -> usize {
    let mut first = 0;
    let mut count = 0;
    for act in &seed.acts {
        if let broken::Act::Commands(words) = act {
            let (words, next) = keep(words, first, kept);
            let (_, whole) = keep(&words, 0, None);
            count += whole;
            first = next;
        }
    }
    count
}

/// `N64_RDP_SEED=5 cargo test --release -p n64-rdp --test gpu broken -- --ignored --nocapture`: one seed for each process, so that a crash is one seed's.
/// It runs on a CPU device, or on a real one whose exact name is in [`device::RANDOM`] too.
///
/// Three runs: a plain one; one that copies all of RDRAM, fills the buffers of each batch with ones first, and on a CPU device has no robust buffer
/// access and calculates with 32-bit numbers only; and one that fills them with another pattern and goes on in a new RDP from a saved state after half
/// of its lists. All three give the same. It prints a checksum of the plain run's results, which [`many_seeds_each_in_a_process_of_its_own`] compares
/// with that of another process. With `N64_RDP_ONLY_PLAIN`, only the plain run is made.
#[test]
#[ignore = "it needs N64_RDP_SEED, and a process for each seed"]
fn broken_commands_stay_inside_of_their_memory_and_give_the_same_each_time() {
    let number: u64 = std::env::var("N64_RDP_SEED")
        .expect("N64_RDP_SEED is not set")
        .parse()
        .expect("N64_RDP_SEED is a number");
    let only_plain = std::env::var("N64_RDP_ONLY_PLAIN").is_ok();
    let seed = broken::seed(number);
    let lists = seed.acts.iter().filter(|a| matches!(a, broken::Act::Commands(_))).count();
    let pictures = seed.acts.iter().filter(|a| matches!(a, broken::Act::Picture(_))).count();
    let mut ran = 0;
    for (name, kind, gpu) in gpus() {
        if !device::random_allowed(kind, &name) {
            println!(
                "not run on {name}: random commands are for a CPU device, or one that {} names",
                device::RANDOM
            );
            continue;
        }
        let (plain, overlaps, drawn) = run_seed(&name, &gpu, number, &seed, Way::default());
        println!(
            "sums of seed {number}: {:016x}",
            checksum(&plain.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())
        );
        // Without robust buffer access, a read outside of a buffer gives what is there, and a write changes it. Only on a CPU device, and there
        // the shaders also calculate with 32-bit numbers only.
        let unguarded = if kind == device::Kind::Cpu && !only_plain {
            let found =
                n64_rdp::Device::all().unwrap().into_iter().find(|d| d.name() == name).unwrap();
            found.open_for_tests(false, false).unwrap_or_else(|e| failed(&name, &e))
        } else {
            gpu.clone()
        };
        let ways = [
            (&unguarded, Way { copy_all: true, poison: Some(u32::MAX), ..Way::default() }),
            (
                &gpu,
                Way {
                    poison: Some(0x5A5A_A5A5),
                    move_after: Some(lists.div_ceil(2)),
                    state_first: number % 2 == 1,
                    ..Way::default()
                },
            ),
        ];
        for (gpu, way) in ways.into_iter().filter(|_| !only_plain) {
            let (sums, _, _) = run_seed(&name, gpu, number, &seed, way);
            if let Some(i) =
                (0..plain.len().max(sums.len())).find(|i| plain.get(*i) != sums.get(*i))
            {
                panic!(
                    "seed {number} on {name}: {way:?} differs from the plain run in its checksum {i} of {}",
                    plain.len()
                );
            }
        }
        println!(
            "seed {number} on {name}: {} {:#x}, {lists} lists, {pictures} pictures, {} commands, {drawn} bytes drawn, {overlaps:?}",
            seed.kind,
            seed.size,
            commands_kept(&seed, None)
        );
        ran += 1;
    }
    assert!(ran > 0, "there was no device that this may run on");
    println!("seed {number} passed");
}

/// `N64_RDP_SEEDS=0-999 cargo test --release -p n64-rdp --test gpu seed_sizes -- --ignored --nocapture`: each seed's number of commands and of pictures,
/// without a device, so that seeds can be run smallest first.
#[test]
#[ignore = "it only prints"]
fn seed_sizes() {
    let seeds = std::env::var("N64_RDP_SEEDS").expect("N64_RDP_SEEDS is not set, such as 0-999");
    let (first, last) = seeds.split_once('-').expect("a range such as 0-999");
    for number in first.parse::<u64>().unwrap()..=last.parse().unwrap() {
        let seed = broken::seed(number);
        let pictures = seed.acts.iter().filter(|a| matches!(a, broken::Act::Picture(_))).count();
        println!("size {number} {} {pictures} {}", commands_kept(&seed, None), seed.kind);
    }
}

/// Runs many seeds of [`broken_commands_stay_inside_of_their_memory_and_give_the_same_each_time`], each in a process of its own with a time limit:
/// `N64_RDP_SEEDS=0-999 N64_RDP_PROCESSES=6 N64_RDP_SECONDS=300 N64_RDP_FAILURES=folder cargo test --release -p n64-rdp --test gpu many_seeds -- --ignored --nocapture`.
/// `N64_RDP_SEEDS` can also be a file with a seed on each line, which run in that order. `N64_RDP_PASSED` is a file for the line of each seed that passed.
///
/// A crash, a time limit, a Vulkan error and a failed check are each a failure. Nothing is tried again. Each failure's output goes into its own file.
/// On a CPU device, each seed runs again in a second process with llvmpipe's work on one thread (`LP_NUM_THREADS=1`), so in another order, and its plain
/// run has to give the same checksums. That process starts when the first one is done, so that it finds the shaders in the shader cache. `N64_RDP_MAIN_THREADS` sets `LP_NUM_THREADS` for the first process of each seed, which has to be more than 1.
/// **On a real GPU** (one that [`device::RANDOM`] names), one process runs at a time, and the first failure ends it.
///
/// While it runs, `N64_RDP_PROGRESS` names a file that it replaces at least every 10 seconds and after each seed: the run (`N64_RDP_RUN`) and its driver,
/// seeds done, passed, failed, timed out, when it began, the time so far and an estimate of the time left. `N64_RDP_SUMMARY` names a file with the
/// summary and each failure so far. `N64_RDP_EARLIER` carries on from an earlier run of the same seeds: how many passed there, and words that say which.
#[test]
#[ignore = "it runs a process for each seed, and needs N64_RDP_SEEDS"]
fn many_seeds_each_in_a_process_of_its_own() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let number = |name: &str, default: u64| {
        std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    };
    let seeds = std::env::var("N64_RDP_SEEDS").expect("N64_RDP_SEEDS is not set, such as 0-999");
    let order: Vec<u64> = match seeds.split_once('-') {
        Some((first, last)) if !seeds.contains('/') => {
            (first.parse().unwrap()..=last.parse().unwrap()).collect()
        }
        _ => std::fs::read_to_string(&seeds)
            .unwrap()
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect(),
    };
    let on_gpu = std::env::var(device::RANDOM).is_ok();
    let processes = if on_gpu { 1 } else { number("N64_RDP_PROCESSES", 4) as usize };
    let limit = Duration::from_secs(number("N64_RDP_SECONDS", 300));
    let folder = std::env::var("N64_RDP_FAILURES").ok();
    // Each seed. On a CPU device, each seed again on one thread when its first process is done: then the shaders that it compiled are in
    // the shader cache, and the second process does not compile them again.
    let jobs: Vec<(u64, bool)> = order.iter().map(|seed| (*seed, false)).collect();
    let mut second = std::collections::VecDeque::<u64>::new();
    let began = Instant::now();
    let began_at = Command::new("date")
        .arg("-Iseconds")
        .output()
        .map_or(String::new(), |o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let run = std::env::var("N64_RDP_RUN").unwrap_or_else(|_| seeds.clone());
    let driver = std::env::var(device::RANDOM).unwrap_or_else(|_| {
        format!("a CPU device ({})", std::env::var("VK_DRIVER_FILES").unwrap_or_default())
    });
    let main_threads = std::env::var("N64_RDP_MAIN_THREADS").ok();
    // Such as "2102 seeds 0 to 2101 of an earlier run; none failed".
    let earlier = std::env::var("N64_RDP_EARLIER").unwrap_or_else(|_| "0".into());
    let earlier_passed: u64 = earlier.split(' ').next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let (mut timed_out, mut failures, mut last_report) =
        (Vec::<u64>::new(), String::new(), Instant::now());
    let (mut running, mut next) = (Vec::new(), 0);
    let mut done = std::collections::BTreeMap::<u64, Vec<Result<(String, String), String>>>::new();
    let (mut failed, mut passed, mut apart, mut slowest) = (Vec::new(), 0u64, 0u64, Duration::ZERO);
    let (mut kinds, mut passed_lines) =
        (std::collections::BTreeMap::<String, u64>::new(), String::new());
    while next < jobs.len() || !running.is_empty() || !second.is_empty() {
        let stop = on_gpu && !failed.is_empty();
        while !stop && running.len() < processes && (next < jobs.len() || !second.is_empty()) {
            let (seed, one_thread) = match second.pop_front() {
                Some(seed) => (seed, true),
                None => {
                    next += 1;
                    jobs[next - 1]
                }
            };
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--ignored",
                    "--exact",
                    "broken_commands_stay_inside_of_their_memory_and_give_the_same_each_time",
                    "--nocapture",
                ])
                .env("N64_RDP_SEED", seed.to_string())
                .env_remove("N64_RDP_KEEP")
                .env_remove("N64_RDP_ONLY_PLAIN")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if one_thread {
                command.env("LP_NUM_THREADS", "1").env("N64_RDP_ONLY_PLAIN", "1");
            } else if let Some(threads) = &main_threads {
                command.env("LP_NUM_THREADS", threads);
            }
            running.push((seed, one_thread, Instant::now(), command.spawn().unwrap()));
        }
        if stop && running.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        let mut seed_done = false;
        let mut i = 0;
        while i < running.len() {
            let late = running[i].2.elapsed() > limit;
            if late {
                let _ = running[i].3.kill();
            }
            if !late && running[i].3.try_wait().unwrap().is_none() {
                i += 1;
                continue;
            }
            let (seed, one_thread, start, child) = running.swap_remove(i);
            let out = child.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).to_string()
                + &String::from_utf8_lossy(&out.stderr);
            slowest = slowest.max(start.elapsed());
            let sums = text.lines().find(|l| l.starts_with("sums of seed")).map(str::to_string);
            let result = match sums {
                Some(sums)
                    if !late
                        && out.status.success()
                        && text.contains(&format!("seed {seed} passed")) =>
                {
                    let line = text
                        .lines()
                        .find(|l| l.starts_with("seed ") && l.contains(" lists, "))
                        .unwrap_or("")
                        .to_string();
                    Ok((sums, format!("{line}; {:.1} s", start.elapsed().as_secs_f64())))
                }
                _ => {
                    let why =
                        if late { "time limit".to_string() } else { format!("{}", out.status) };
                    let file = format!("{seed}{}.txt", if one_thread { "-one-thread" } else { "" });
                    if let Some(folder) = &folder {
                        std::fs::write(format!("{folder}/{file}"), format!("{why}\n{text}"))
                            .unwrap();
                    }
                    let line = text
                        .lines()
                        .find(|l| l.contains("panicked") || l.contains("DEVICE LOST"))
                        .unwrap_or("");
                    Err(format!("{why}{}: {line}", if one_thread { " on one thread" } else { "" }))
                }
            };
            if late {
                timed_out.push(seed);
            }
            if !on_gpu && !one_thread {
                second.push_back(seed);
            }
            let results = done.entry(seed).or_default();
            results.push(result);
            if results.len() < if on_gpu { 1 } else { 2 } {
                continue;
            }
            let results = done.remove(&seed).unwrap();
            seed_done = true;
            let errors: Vec<&String> = results.iter().filter_map(|r| r.as_ref().err()).collect();
            let sums: Vec<&String> =
                results.iter().filter_map(|r| r.as_ref().ok().map(|(s, _)| s)).collect();
            if !errors.is_empty() || sums.windows(2).any(|w| w[0] != w[1]) {
                let why = if errors.is_empty() {
                    format!("another order of work gave other results: {sums:?}")
                } else {
                    format!("{errors:?}")
                };
                println!("FAILED: seed {seed}: {why}");
                failures += &format!("FAILED: seed {seed}: {why}\n");
                failed.push(seed);
                continue;
            }
            passed += 1;
            let line = results
                .iter()
                .filter_map(|r| r.as_ref().ok())
                .map(|(_, line)| line.clone())
                .max_by_key(|l| l.contains("Overlaps"))
                .unwrap();
            apart += u64::from(line.contains("different_address: 0"));
            if let Some(kind) = line.split(": ").nth(1).and_then(|l| l.split(' ').next()) {
                *kinds.entry(kind.to_string()).or_default() += 1;
            }
            passed_lines += &format!("{line}\n");
        }
        if seed_done
            || last_report.elapsed() > Duration::from_secs(10)
            || next >= jobs.len() && running.is_empty() && second.is_empty()
        {
            last_report = Instant::now();
            let finished = passed + failed.len() as u64;
            let so_far = began.elapsed().as_secs();
            let left = (so_far * (order.len() as u64 - finished))
                .checked_div(finished)
                .map_or("not known yet".to_string(), |left| format!("{left} s"));
            let mut sorted = failed.clone();
            sorted.sort_unstable();
            let text = format!(
                "run: {run}, on {driver}\nseeds done: {} of {}\npassed: {}\nfailed: {} {sorted:?}\ntimed out: {} {timed_out:?}\nbegan: {began_at}\n\
                 time so far: {so_far} s\nestimated time left: {left}\nseeds per minute in this run: {:.1}\nearlier: {earlier}\n",
                finished + earlier_passed,
                order.len() as u64 + earlier_passed,
                passed + earlier_passed,
                failed.len(),
                timed_out.len(),
                finished as f64 * 60.0 / began.elapsed().as_secs_f64()
            );
            if let Ok(file) = std::env::var("N64_RDP_PROGRESS") {
                std::fs::write(format!("{file}.new"), &text).unwrap();
                std::fs::rename(format!("{file}.new"), &file).unwrap();
            }
            if let Ok(file) = std::env::var("N64_RDP_SUMMARY") {
                std::fs::write(format!("{file}.new"), format!("{text}{failures}")).unwrap();
                std::fs::rename(format!("{file}.new"), &file).unwrap();
            }
        }
    }
    if let Ok(file) = std::env::var("N64_RDP_PASSED") {
        std::fs::write(file, passed_lines).unwrap();
    }
    failed.sort_unstable();
    println!(
        "seeds {seeds}: {passed} passed, {} failed {:?}; {:.0?} in all, the slowest process {:.1?}; {apart} of the passed ones had no color and depth that \
         overlap at different addresses; kinds {kinds:?}",
        failed.len(),
        &failed[..failed.len().min(30)],
        began.elapsed(),
        slowest
    );
    assert!(failed.is_empty(), "{} seeds failed", failed.len());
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
    let Ok(entry) = (unsafe { ash::Entry::load() }) else {
        println!("no system Vulkan loader, so the front end's own device was not tested");
        return;
    };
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
        external_fd: false,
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
    assert_eq!(std::sync::Arc::strong_count(&queue_lock), 1, "something still has the device");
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

/// Runs a scene without its own finishes, and before each write does what the rule says: `finish` before a write where [`Rdp::pending`]
/// is, or, with `send`, `finish` only where [`Rdp::pending_writes`] is and `send` where only [`Rdp::unsent`] is. Gives the checksums and
/// how many sends there were.
fn run_with_rule(gpu: &Gpu, scene: &Scene, send: bool) -> ([u64; 3], usize) {
    let touches = |all: &[std::ops::Range<u32>], at: u32, length: usize| {
        all.iter().any(|r| r.start < at + length as u32 && at < r.end)
    };
    let (mut rdp, mut memory) = Rdp::new(gpu, scene.size).unwrap();
    let mut sends = 0;
    for step in &scene.steps {
        match step {
            Step::Write(at, bytes) => {
                let finish = if send { rdp.pending_writes() } else { rdp.pending() };
                if touches(finish, *at, bytes.len()) {
                    rdp.finish(&mut memory).unwrap();
                } else if send && touches(rdp.unsent(), *at, bytes.len()) {
                    rdp.send(&mut memory).unwrap();
                    sends += 1;
                }
                memory.write(*at..at + bytes.len() as u32).copy_from_slice(bytes);
            }
            Step::Commands(words) => rdp.commands(words, &mut memory).unwrap(),
            Step::Finish | Step::Picture(_) => {}
        }
    }
    let state = rdp.save(&mut memory).unwrap();
    ([checksum(memory.bytes()), checksum(memory.ninth()), checksum(state.tmem())], sends)
}

/// The scene with its commands cut into pieces of 16 whole commands, and a write where loads read textures between the pieces.
fn with_texture_writes(scene: &Scene) -> Scene {
    let mut steps = Vec::new();
    let mut place = 0u32;
    for step in &scene.steps {
        let Step::Commands(words) = step else {
            steps.push(step.clone());
            continue;
        };
        let mut rest = &words[..];
        while !rest.is_empty() {
            let mut length = 0;
            for _ in 0..16 {
                if length < rest.len() {
                    length += n64_rdp::length(rest[length]);
                }
            }
            let (piece, more) = rest.split_at(length.min(rest.len()));
            steps.push(Step::Commands(piece.to_vec()));
            rest = more;
            place = (place + 0x1234) % 0x1_0000;
            let bytes = (0..64).map(|i| (place as u8).wrapping_mul(31).wrapping_add(i)).collect();
            steps.push(Step::Write(lists::TEXTURES + place, bytes));
        }
    }
    Scene { steps, ..scene.clone() }
}

/// What a full sync can hold back is what a picture waits longer, so it is only a little work, and nothing right after a wait.
#[test]
fn a_full_sync_holds_back_only_a_little_work_and_none_after_a_wait() {
    let submits = |rdp: &Rdp| {
        rdp.host_times().iter().find(|(name, ..)| *name == "submit").map(|(_, calls, _)| *calls)
    };
    // `times` fills of a whole image, and a full sync.
    let fills = |width: u64, height: u64, times: usize| {
        let mut list = List::default();
        list.color_image(0, 2, width, 0x10_0000).scissor(0, 0, width * 4, height * 4, 0, 0);
        list.modes(&Modes { cycle: 3, ..Modes::default() }).fill_color(0x1234_5678);
        for _ in 0..times {
            list.fill_rectangle(0, 0, (width - 1) * 4, (height - 1) * 4);
        }
        list.sync_full();
        list.words
    };
    for (name, _, gpu) in gpus() {
        for (scale, calm, list, given) in [
            (1, true, fills(32, 32, 1), false),
            (1, true, fills(320, 240, 1), false),
            (1, true, fills(320, 240, 3), true),
            (2, true, fills(320, 240, 1), true),
            (1, false, fills(32, 32, 1), true),
        ] {
            let (mut rdp, mut memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
            rdp.set_render_scale(scale).unwrap();
            if calm {
                rdp.never_hurry();
            }
            rdp.commands(&fills(32, 32, 1), &mut memory).unwrap();
            rdp.finish(&mut memory).unwrap();
            rdp.time_waits(true);
            let before = submits(&rdp);
            rdp.commands(&list, &mut memory).unwrap();
            assert_eq!(submits(&rdp) != before, given, "{name}: scale {scale}, calm {calm}");
        }
    }
}

/// Each scene's commands and writes many times over, with a picture now and then.
#[test]
fn commands_put_together_for_the_gpu_give_the_same_as_commands_given_at_each_full_sync() {
    let sums = |gpu: &Gpu, scene: &Scene, pictures: bool, together: bool| {
        let (mut rdp, mut memory) = Rdp::new(gpu, scene.size).unwrap();
        if together {
            rdp.never_hurry();
        }
        let (mut sums, mut rgba) = (Vec::new(), Vec::new());
        for turn in 0..12u8 {
            for step in &scene.steps {
                match step {
                    Step::Write(at, bytes) => {
                        let range = *at..*at + bytes.len() as u32;
                        if rdp.pending().iter().any(|r| r.start < range.end && range.start < r.end)
                        {
                            rdp.finish(&mut memory).unwrap();
                        }
                        let new: Vec<u8> = bytes.iter().map(|b| b.wrapping_add(turn)).collect();
                        memory.write(range).copy_from_slice(&new);
                    }
                    Step::Commands(words) => rdp.commands(words, &mut memory).unwrap(),
                    Step::Picture(registers) if pictures && turn % 4 == 3 => {
                        let registers = n64_rdp::ViRegisters(*registers);
                        rdp.picture(&registers, turn.into(), &mut memory, &mut rgba).unwrap();
                        sums.push(checksum(&rgba));
                    }
                    Step::Finish | Step::Picture(_) => {}
                }
            }
        }
        let state = rdp.save(&mut memory).unwrap();
        sums.extend([checksum(memory.bytes()), checksum(memory.ninth()), checksum(state.tmem())]);
        sums
    };
    for (name, kind, gpu) in gpus() {
        let random = device::random_allowed(kind, &name);
        for scene in lists::all(1) {
            if scene.name.starts_with("long") || scene.name.starts_with("wild") && !random {
                continue;
            }
            assert_eq!(
                sums(&gpu, &scene, random, false),
                sums(&gpu, &scene, random, true),
                "{} on {name}",
                scene.name
            );
        }
    }
}

#[test]
fn a_write_where_commands_only_read_needs_only_send_and_gives_the_same_as_finishing_first() {
    let scenes = lists::all(1);
    for (name, kind, gpu) in gpus() {
        let mut sends = 0;
        for scene in &scenes {
            if scene.name.starts_with("long")
                || scene.name.starts_with("wild") && !device::random_allowed(kind, &name)
            {
                continue;
            }
            let scene = with_texture_writes(scene);
            let (finished, _) = run_with_rule(&gpu, &scene, false);
            let (sent, more) = run_with_rule(&gpu, &scene, true);
            assert_eq!(finished, sent, "{} on {name}", scene.name);
            sends += more;
        }
        assert!(sends > 0, "{name}: no scene had a write where commands only read");
        println!("{name}: {sends} sends");
    }
}

#[test]
fn the_exact_bytes_and_pictures_are_the_same_with_an_upscaled_picture_beside_them() {
    let scenes = lists::all(1);
    for (name, kind, gpu) in gpus() {
        for scene in &scenes {
            if scene.name.starts_with("long")
                || scene.name.starts_with("wild") && !device::random_allowed(kind, &name)
            {
                continue;
            }
            let pictures = device::random_allowed(kind, &name);
            let exact = run_at_scale(&gpu, scene, false, pictures, 1);
            for scale in [2, 4] {
                let beside = run_at_scale(&gpu, scene, false, pictures, scale);
                assert_eq!(exact, beside, "{} on {name} at {scale}", scene.name);
            }
        }
    }
}

/// Runs a scene with its pictures as [`run_with_pictures`] does, but **without the `finish` right before them,** so that commands are still
/// pending when they are made. Each picture is made twice: at once, and started to be taken at the next picture, after the one made at once
/// there. After the last one is started, the commands fill the color image with another color, the console writes over it, and one more
/// picture is made at once: none of that may change the one that is taken then. Gives the checksums of the pictures made at once and of
/// those taken later, and how many pictures were made while something was pending.
fn run_with_late_pictures(gpu: &Gpu, scene: &Scene) -> (Vec<u64>, Vec<u64>, usize) {
    let mut steps = scene.steps.clone();
    if let Some(first) = steps.iter().position(|step| matches!(step, Step::Picture(_)))
        && first > 0
        && matches!(steps[first - 1], Step::Finish)
    {
        steps.remove(first - 1);
    }
    let (mut now, mut later, mut pending) = (Vec::new(), Vec::new(), 0);
    let mut rgba = Vec::new();
    let (mut rdp, mut memory) = Rdp::new(gpu, scene.size).unwrap();
    let mut take = |rdp: &mut Rdp, later: &mut Vec<u64>| {
        if let Some(picture) = rdp.take_picture(&mut rgba).unwrap() {
            assert_eq!(rgba.len(), picture.width as usize * picture.height as usize * 4);
            later.push(checksum(&rgba));
            assert_eq!(rdp.take_picture(&mut rgba).unwrap(), None, "a picture was taken twice");
        }
    };
    let mut last = None;
    for step in &steps {
        match step {
            Step::Write(address, bytes) => {
                memory.write(*address..address + bytes.len() as u32).copy_from_slice(bytes)
            }
            Step::Commands(words) => rdp.commands(words, &mut memory).unwrap(),
            Step::Finish => rdp.finish(&mut memory).unwrap(),
            Step::Picture(registers) => {
                let (registers, field) = (n64_rdp::ViRegisters(*registers), now.len() as u64);
                pending += usize::from(!rdp.pending().is_empty());
                let before = rdp.pending().to_vec();
                let mut picture = Vec::new();
                rdp.picture(&registers, field, &mut memory, &mut picture).unwrap();
                assert_eq!(rdp.pending(), before, "a picture finished");
                now.push(checksum(&picture));
                take(&mut rdp, &mut later);
                rdp.start_picture(&registers, field, &mut memory).unwrap();
                last = Some((registers, field));
            }
        }
    }
    if let Some((registers, field)) = last {
        let mut over = List::default();
        over.color_image(0, 2, 32, lists::COLOR).scissor(0, 0, 32 * 4, 32 * 4, 0, 0);
        over.modes(&Modes { cycle: 3, ..Modes::default() }).fill_color(0x1234_5678);
        over.fill_rectangle(0, 0, 31 * 4, 31 * 4).sync_full();
        rdp.commands(&over.words, &mut memory).unwrap();
        rdp.finish(&mut memory).unwrap();
        memory.write(lists::COLOR..lists::COLOR + 0x800).fill(0x5A);
        rdp.picture(&registers, field, &mut memory, &mut Vec::new()).unwrap();
    }
    take(&mut rdp, &mut later);
    (now, later, pending)
}

#[test]
fn a_picture_needs_no_finish_and_one_taken_later_is_the_one_that_was_started() {
    for (name, kind, gpu) in gpus() {
        if !device::random_allowed(kind, &name) {
            println!("not run on {name}: the VI's registers here are random");
            continue;
        }
        let mut pending = 0;
        for scene in lists::all(1)
            .iter()
            .filter(|s| s.steps.iter().any(|step| matches!(step, Step::Picture(_))))
        {
            let (_, finished) = run_with_pictures(&gpu, scene, false, true);
            let (now, later, more) = run_with_late_pictures(&gpu, scene);
            assert_eq!(now, finished, "{} on {name}: made at once", scene.name);
            assert_eq!(later, finished, "{} on {name}: taken later", scene.name);
            pending += more;
        }
        assert!(pending > 0, "{name}: no picture was made while commands were pending");
        println!("{name}: {pending} pictures while commands were pending");
    }
}

/// Two fills into images on one page, with the console's writes next to the first image on that page in between, by one of three rules:
/// `finish` before each write (0), only where [`Rdp::pending_writes`] is (1), or the same with all of RDRAM copied there and back (2). Gives
/// RDRAM and its ninth bits at the end, and how many writes needed no `finish`.
fn next_to_an_image(gpu: &Gpu, rule: u32) -> (Vec<u8>, Vec<u8>, usize) {
    let (mut rdp, mut memory) = Rdp::new(gpu, 0x40_0000).unwrap();
    rdp.copy_all(rule == 2);
    for (i, byte) in memory.write(0..0x1_0000).iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(7);
    }
    let fill = |address: u32, width: u64, top: u64, lines: u64, value: u32| {
        let mut list = List::default();
        list.color_image(0, 2, width, address).scissor(0, 0, width * 4, lines * 4, 0, 0);
        list.modes(&Modes { cycle: 3, ..Modes::default() }).fill_color(value);
        list.fill_rectangle(0, top * 4, (width - 1) * 4, (lines - 1) * 4).sync_full();
        list.words
    };
    let mut alone = 0;
    let mut write =
        |rdp: &mut Rdp, memory: &mut n64_rdp::Rdram, at: u32, length: u32, ninth: bool| {
            let range = at..at + length;
            let touches =
                rdp.pending_writes().iter().any(|w| w.start < range.end && range.start < w.end);
            if rule == 0 || touches {
                rdp.finish(memory).unwrap();
            } else {
                alone += 1;
            }
            for (i, byte) in memory.write(range.clone()).iter_mut().enumerate() {
                *byte = 0xC0 ^ i as u8;
            }
            if ninth {
                memory.write_ninth(at / 8..(at + length) / 8).fill(0xA5);
            }
        };
    // 32 by 6 at 2000, so up to 2180, and 16 by 2 at 2300, both on the page from 2000 to 23FF. Then lines 4 to 7 of an image at 3000:
    // above them is the console's.
    rdp.commands(&fill(0x2000, 32, 0, 6, 0x1111_2222), &mut memory).unwrap();
    write(&mut rdp, &mut memory, 0x2200, 0x40, true);
    write(&mut rdp, &mut memory, 0x2180, 0x8, false);
    rdp.commands(&fill(0x2300, 16, 0, 2, 0x3333_4444), &mut memory).unwrap();
    write(&mut rdp, &mut memory, 0x2240, 0x40, true);
    write(&mut rdp, &mut memory, 0x2340, 0x10, false);
    rdp.commands(&fill(0x3000, 32, 4, 8, 0x5555_6666), &mut memory).unwrap();
    write(&mut rdp, &mut memory, 0x3000, 0x100, true);
    rdp.finish(&mut memory).unwrap();
    (memory.bytes().to_vec(), memory.ninth().to_vec(), alone)
}

#[test]
fn the_console_writes_next_to_an_image_on_its_page_without_finish_and_both_stay() {
    for (name, _, gpu) in gpus() {
        let (bytes, ninth, alone) = next_to_an_image(&gpu, 0);
        assert_eq!(alone, 0);
        for rule in [1, 2] {
            let (other_bytes, other_ninth, alone) = next_to_an_image(&gpu, rule);
            assert_eq!(alone, 5, "{name}, rule {rule}: a write next to an image waited");
            assert!(other_bytes == bytes, "{name}, rule {rule}: other bytes");
            assert!(other_ninth == ninth, "{name}, rule {rule}: other ninth bits");
        }
        // Both fills are there, and so are the console's writes
        assert_eq!(bytes[0x2000..0x2004], [0x11, 0x11, 0x22, 0x22], "{name}");
        assert_eq!(bytes[0x2300..0x2304], [0x33, 0x33, 0x44, 0x44], "{name}");
        assert_eq!(bytes[0x2200..0x2202], [0xC0, 0xC1], "{name}");
        assert_eq!(bytes[0x2180], 0xC0, "{name}");
        assert_eq!(bytes[0x3000..0x3002], [0xC0, 0xC1], "{name}");
        assert_eq!(bytes[0x3000 + 4 * 64..][..4], [0x55, 0x55, 0x66, 0x66], "{name}");
    }
}

/// Runs `scene` at `scale` with a forced rasterizer mode (`Some(true)` = ubershader, `Some(false)` = specialized,
/// `None` = hybrid) and returns checksums of `(RDRAM, ninth bits, TMEM)`, exact pictures, scaled pictures, and `shader_list()`.
fn run_with_rasterizer_mode(
    gpu: &Gpu,
    scene: &Scene,
    scale: u32,
    pictures: bool,
    force_uber: Option<bool>,
) -> ([u64; 3], Vec<u64>, Vec<u64>, Vec<u8>) {
    let mut exact_pics = Vec::new();
    let mut scaled_pics = Vec::new();
    let mut rgba = Vec::new();
    let (mut rdp, mut memory) = Rdp::new(gpu, scene.size).unwrap();
    rdp.force_ubershader(force_uber);
    rdp.set_render_scale(scale).unwrap();
    for step in &scene.steps {
        match step {
            Step::Write(address, bytes) => {
                memory.write(*address..address + bytes.len() as u32).copy_from_slice(bytes);
            }
            Step::Commands(words) => rdp.commands(words, &mut memory).unwrap(),
            Step::Finish => rdp.finish(&mut memory).unwrap(),
            Step::Picture(registers) if pictures => {
                let field = exact_pics.len() as u64;
                let regs = n64_rdp::ViRegisters(*registers);
                rdp.picture(&regs, field, &mut memory, &mut rgba).unwrap();
                exact_pics.push(checksum(&rgba));
                if scale > 1 {
                    rdp.picture_scaled(&regs, field, &mut memory, &mut rgba).unwrap();
                    scaled_pics.push(checksum(&rgba));
                }
            }
            Step::Picture(_) => {}
        }
    }
    let state = rdp.save(&mut memory).unwrap();
    let sums = [checksum(memory.bytes()), checksum(memory.ninth()), checksum(state.tmem())];
    (sums, exact_pics, scaled_pics, rdp.shader_list())
}

#[test]
fn the_ubershader_gives_the_same_bytes_and_pictures_as_specialized_shaders() {
    let scenes = lists::all(1);
    for (name, kind, gpu) in gpus() {
        for scene in &scenes {
            if scene.name.starts_with("long")
                || scene.name.starts_with("wild") && !device::random_allowed(kind, &name)
            {
                continue;
            }
            let has_pictures = scene.steps.iter().any(|step| matches!(step, Step::Picture(_)));
            let pictures = has_pictures
                && (scene.name.starts_with("solid") || device::random_allowed(kind, &name));
            // 1x: compare specialized vs ubershader vs hybrid across all scene kinds (fill, copy, 1/2-cycle, LOD, TLUT, dither, noise, etc.).
            let (spec_mem, spec_pics, _, _) =
                run_with_rasterizer_mode(&gpu, scene, 1, pictures, Some(false));
            let (uber_mem, uber_pics, _, _) =
                run_with_rasterizer_mode(&gpu, scene, 1, pictures, Some(true));
            let (hyb_mem, hyb_pics, _, hyb_list) =
                run_with_rasterizer_mode(&gpu, scene, 1, pictures, None);
            assert_eq!(
                uber_mem, spec_mem,
                "{} on {name} at 1x: ubershader memory differs",
                scene.name
            );
            assert_eq!(
                uber_pics, spec_pics,
                "{} on {name} at 1x: ubershader picture differs",
                scene.name
            );
            assert_eq!(hyb_mem, spec_mem, "{} on {name} at 1x: hybrid memory differs", scene.name);
            assert_eq!(
                hyb_pics, spec_pics,
                "{} on {name} at 1x: hybrid picture differs",
                scene.name
            );
            assert!(!hyb_list.is_empty(), "{} on {name}: shader_list is empty", scene.name);

            // 2x and 4x: verify scaled output (including scaled pictures) is bit-identical between specialized, ubershader, and hybrid.
            if scene.name.starts_with("solid")
                || scene.name.starts_with("triangles7")
                || scene.name.starts_with("copy")
                || scene.name.starts_with("texrect")
            {
                for scale in [2, 4] {
                    let (s_mem, s_exact, s_scaled, _) =
                        run_with_rasterizer_mode(&gpu, scene, scale, pictures, Some(false));
                    let (u_mem, u_exact, u_scaled, _) =
                        run_with_rasterizer_mode(&gpu, scene, scale, pictures, Some(true));
                    let (h_mem, h_exact, h_scaled, h_list) =
                        run_with_rasterizer_mode(&gpu, scene, scale, pictures, None);
                    assert_eq!(
                        u_mem, s_mem,
                        "{} on {name} at {scale}x: ubershader memory differs",
                        scene.name
                    );
                    assert_eq!(
                        u_exact, s_exact,
                        "{} on {name} at {scale}x: ubershader exact picture differs",
                        scene.name
                    );
                    assert_eq!(
                        u_scaled, s_scaled,
                        "{} on {name} at {scale}x: ubershader scaled picture differs",
                        scene.name
                    );
                    assert_eq!(
                        h_mem, s_mem,
                        "{} on {name} at {scale}x: hybrid memory differs",
                        scene.name
                    );
                    assert_eq!(
                        h_exact, s_exact,
                        "{} on {name} at {scale}x: hybrid exact picture differs",
                        scene.name
                    );
                    assert_eq!(
                        h_scaled, s_scaled,
                        "{} on {name} at {scale}x: hybrid scaled picture differs",
                        scene.name
                    );
                    // Feed the recorded shader list (including scaled fixed shaders) into compile_ahead and verify output stays identical.
                    let (mut rdp, mut memory) = Rdp::new(&gpu, scene.size).unwrap();
                    rdp.set_render_scale(scale).unwrap();
                    rdp.compile_ahead(&h_list);
                    for step in &scene.steps {
                        match step {
                            Step::Write(address, bytes) => {
                                memory
                                    .write(*address..address + bytes.len() as u32)
                                    .copy_from_slice(bytes);
                            }
                            Step::Commands(words) => rdp.commands(words, &mut memory).unwrap(),
                            Step::Finish => rdp.finish(&mut memory).unwrap(),
                            Step::Picture(_) => {}
                        }
                    }
                    let state = rdp.save(&mut memory).unwrap();
                    let sums = [
                        checksum(memory.bytes()),
                        checksum(memory.ninth()),
                        checksum(state.tmem()),
                    ];
                    assert_eq!(
                        sums, s_mem,
                        "{} on {name} at {scale}x after compile_ahead",
                        scene.name
                    );
                }
            }
        }
    }
}

#[test]
fn upscaled_dirty_sync_tracks_cpu_writes_overlapping_passes_and_loads() {
    for (name, _, gpu) in gpus() {
        let fb = 0x10_0000u32;
        let (width, height) = (64u32, 64u32);
        let regs = n64_rdp::ViRegisters(lists::registers(
            2 | 1 << 4 | 1 << 16,
            fb,
            width,
            height,
            false,
            0,
        ));
        let fresh_scaled_checksum = |bytes: &[u8], ninth: &[u8]| {
            let (mut r, mut m) = Rdp::new(&gpu, 0x40_0000).unwrap();
            r.set_render_scale(2).unwrap();
            m.write(0..0x40_0000).copy_from_slice(bytes);
            m.write_ninth(0..0x40_0000 / 8).copy_from_slice(ninth);
            let mut rgba = Vec::new();
            r.picture_scaled(&regs, 0, &mut m, &mut rgba).unwrap();
            checksum(&rgba)
        };

        let run_sequence = |copy_all: bool| {
            let (mut rdp, mut memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
            rdp.copy_all(copy_all);
            rdp.set_render_scale(2).unwrap();
            let mut rgba = Vec::new();

            // 1. Fill framebuffer blue via RDP (`63*4 + 3` covers all 128 subpixel columns at 2x).
            let mut list = List::default();
            list.color_image(0, 2, u64::from(width), fb)
                .depth_image(0x20_0000)
                .scissor(0, 0, u64::from(width) * 4, u64::from(height) * 4, 0, 0)
                .modes(&Modes { cycle: 3, ..Modes::default() })
                .fill_color(0x003F_003F)
                .fill_rectangle(0, 0, u64::from(width - 1) * 4 + 3, u64::from(height - 1) * 4 + 3)
                .sync_full();
            rdp.commands(&list.words, &mut memory).unwrap();
            rdp.picture_scaled(&regs, 0, &mut memory, &mut rgba).unwrap();
            let pic1 = checksum(&rgba);

            // 2. Partial-row draw (top = 20, height = 40, no depth update).
            let mut list = List::default();
            list.color_image(0, 2, u64::from(width), fb)
                .depth_image(0x20_0000)
                .scissor(0, 0, u64::from(width) * 4, u64::from(height) * 4, 0, 0)
                .modes(&Modes { cycle: 3, ..Modes::default() })
                .fill_color(0xF801_F801)
                .fill_rectangle(0, 20 * 4, u64::from(width - 1) * 4 + 3, 39 * 4 + 3)
                .sync_full();
            rdp.commands(&list.words, &mut memory).unwrap();
            rdp.picture_scaled(&regs, 0, &mut memory, &mut rgba).unwrap();
            let pic2 = checksum(&rgba);
            assert_ne!(pic2, pic1, "{name}: partial-row draw did not update scaled picture");

            // 3. CPU write into rows 10..20 (after finish so CPU owns the bytes) must appear in scaled picture.
            rdp.finish(&mut memory).unwrap();
            for pixel in
                memory.write(fb + 10 * width * 2..fb + 20 * width * 2).as_chunks_mut::<2>().0
            {
                *pixel = [0x07, 0xC1]; // green in RGBA5551
            }
            rdp.picture_scaled(&regs, 0, &mut memory, &mut rgba).unwrap();
            let pic3 = checksum(&rgba);
            assert_ne!(pic3, pic2, "{name}: CPU write was missed by dirty upscale_sync");
            assert_eq!(
                pic3,
                fresh_scaled_checksum(memory.bytes(), memory.ninth()),
                "{name}: scaled picture after CPU write differs from fresh sync"
            );

            // 4. Overlapping color & depth at different addresses (`passes = [1, 2]`, un-upscaled): must mark dirty and show up.
            let mut list = List::default();
            list.color_image(0, 2, u64::from(width), fb)
                .depth_image(fb + 0x40)
                .scissor(0, 0, u64::from(width) * 4, u64::from(height) * 4, 0, 0)
                .modes(&Modes { cycle: 3, ..Modes::default() })
                .fill_color(0xFFFF_FFFF)
                .fill_rectangle(0, 40 * 4, u64::from(width - 1) * 4 + 3, 55 * 4 + 3)
                .sync_full();
            rdp.commands(&list.words, &mut memory).unwrap();
            rdp.finish(&mut memory).unwrap();
            rdp.picture_scaled(&regs, 0, &mut memory, &mut rgba).unwrap();
            let pic4 = checksum(&rgba);
            assert_ne!(
                pic4, pic3,
                "{name}: un-upscaled overlap pass was missed by dirty upscale_sync"
            );
            assert_eq!(
                pic4,
                fresh_scaled_checksum(memory.bytes(), memory.ninth()),
                "{name}: scaled picture after overlap pass differs from fresh sync"
            );

            // 5. Save/load resets GPU memory and must re-sync all dirty pages.
            let state = rdp.save(&mut memory).unwrap();
            for pixel in memory.write(fb..fb + width * height * 2).as_chunks_mut::<2>().0 {
                *pixel = [0xFF, 0xC1]; // yellow
            }
            rdp.load(&state, &mut memory).unwrap();
            rdp.picture_scaled(&regs, 0, &mut memory, &mut rgba).unwrap();
            let pic5 = checksum(&rgba);
            assert_ne!(pic5, pic4, "{name}: Rdp::load did not mark upscaled pages dirty");
            assert_eq!(
                pic5,
                fresh_scaled_checksum(memory.bytes(), memory.ninth()),
                "{name}: scaled picture after Rdp::load differs from fresh sync"
            );

            [pic1, pic2, pic3, pic4, pic5]
        };

        // Dirty-range sync (`copy_all = false`) must match full-range sync (`copy_all = true`) at every step.
        assert_eq!(
            run_sequence(false),
            run_sequence(true),
            "{name}: dirty upscale_sync differs from full upscale_sync"
        );
    }
}

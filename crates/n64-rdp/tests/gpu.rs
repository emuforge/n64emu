//! What the RDP draws, on a real Vulkan device. [`device`] says which devices these tests may use.

mod device;
mod lists;

use lists::{List, Modes, Scene, Step, checksum};
use n64_rdp::{Gpu, Memory, Rdp};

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
    let (mut rdp, mut memory) = Rdp::new(gpu, scene.size).unwrap();
    rdp.copy_all(copy_all);
    for step in &scene.steps {
        match step {
            Step::Write(address, bytes) => {
                memory.write(*address..address + bytes.len() as u32).copy_from_slice(bytes)
            }
            Step::Commands(words) => rdp.commands(words, &mut memory).unwrap(),
            Step::Finish => rdp.finish(&mut memory).unwrap(),
            // The VI's filters are not there yet. A picture changes no memory.
            Step::Picture(_) => {}
        }
    }
    let state = rdp.save(&mut memory).unwrap();
    [checksum(memory.bytes()), checksum(memory.ninth()), checksum(state.tmem())]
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
            if scene.name.starts_with("wild") && !device::random_allowed(*kind) {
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

//! Pictures in shared buffers (`Rdp::share`), read by a front end of the tests' own: a second Vulkan instance and device that imports the
//! exported memory and semaphores. [`device`] says which devices these tests may use. **One quick check only:** one image in five pictures (`docs/hw/rdp.md`).

#![cfg(unix)]

mod device;
mod importer;
mod lists;

use importer::{Importer, Weaver};
use lists::{List, Modes};
use n64_rdp::{Gpu, Rdp, ViRegisters};

/// The devices that tests may use, with their names and kinds, as in `tests/gpu.rs`.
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

/// The devices of [`gpus`] that can share pictures. For each that cannot, a note says why, and that `Rdp::share` refuses it.
fn sharing_gpus() -> Vec<(String, device::Kind, Gpu)> {
    gpus()
        .into_iter()
        .filter(|(name, _, gpu)| {
            let (mut rdp, _) = Rdp::new(gpu, 0x40_0000).unwrap();
            match rdp.share(true) {
                Ok(()) => true,
                Err(why) => {
                    println!("not tested on {name}, which cannot share pictures: {why}");
                    false
                }
            }
        })
        .collect()
}

/// The same registers, interlaced, with the field that `line` gives (0: odd, 1: even).
fn interlaced(mut registers: [u32; 14], line: u32) -> [u32; 14] {
    registers[0] |= 1 << 6;
    registers[4] = line;
    registers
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
    list.sync_full();
    list.words
}

/// One image, in a new color before each picture: not interlaced, then two fields that follow each other (woven), then one that does not
/// follow (each row twice), at scale 1 and from the upscaled copy at 2. Each shared picture is read by the importer one call later and has
/// to be the picture of `picture` or `picture_scaled`, woven by `Weaver`'s rules.
#[test]
fn a_shared_picture_is_the_picture_woven_as_weaver_does_it() {
    for (name, _, gpu) in sharing_gpus() {
        let mut importer = Importer::new(gpu.uuids()).unwrap();
        let (mut rdp, mut memory) = Rdp::new(&gpu, 0x40_0000).unwrap();
        rdp.set_render_scale(2).unwrap();
        rdp.share(true).unwrap();
        let plain = lists::registers(2, lists::COLOR, 32, 32, false, 0);
        let steps = [
            (plain, true, false),
            (interlaced(plain, 0), false, false),
            (interlaced(plain, 1), true, false),
            (interlaced(plain, 1), false, true),
            (plain, true, true),
            ([0; 14], true, true),
        ];
        let mut weaver = Weaver::default();
        let mut wanted = None;
        let mut woven = 0;
        for (call, (registers, follows, scaled)) in steps.into_iter().enumerate() {
            let registers = ViRegisters(registers);
            rdp.commands(
                &filled(lists::COLOR, 0x0101_0101 * (call as u32 + 1) * 0x11),
                &mut memory,
            )
            .unwrap();
            let mut rgba = Vec::new();
            let picture = if scaled {
                rdp.picture_scaled(&registers, call as u64, &mut memory, &mut rgba)
            } else {
                rdp.picture(&registers, call as u64, &mut memory, &mut rgba)
            }
            .unwrap();
            let (picture, rgba, fits) = weaver.weave(picture, follows, &rgba);
            woven += usize::from(fits);
            let shared =
                rdp.shared_picture(&registers, call as u64, &mut memory, scaled, follows).unwrap();
            importer.take(shared.buffers);
            let got = importer.show(shared.picture.as_ref());
            let got = shared.picture.map(|p| p.picture).zip(got);
            assert_eq!(got, wanted, "{name}: the picture of call {}", call.wrapping_sub(1));
            wanted = (picture.width > 0).then_some((picture, rgba));
        }
        importer.show(None);
        assert_eq!(woven, 1, "{name}");
        println!("{name}: the shared pictures were the same");
    }
}

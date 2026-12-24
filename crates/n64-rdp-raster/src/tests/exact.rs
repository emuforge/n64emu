//! The same commands and registers for the exact RDP, through its public interface.

use n64_rdp::{Device, Memory as _, Rdp, Rdram};

use super::lists::{self, Corner, List};
use super::{COLOR, DEPTH, Pixels, RDRAM, Ram, SECOND, TEXTURE, WIDTH, device, quarters};
use super::{registers, start};
use crate::{Raster, ViRegisters};

fn exact(ram: &Ram) -> Option<(Rdp, Rdram)> {
    let name = std::env::var("N64_RASTER_TEST_DEVICE").ok()?;
    let device = Device::all().ok()?.into_iter().find(|d| d.name() == name)?;
    let (rdp, mut memory) = Rdp::new(&device.open().ok()?, RDRAM as u32).ok()?;
    memory.write(0..RDRAM as u32).copy_from_slice(&ram.now);
    Some((rdp, memory))
}

/// How many of the 64 by 32 pixels differ by more than a few steps of the 5 bits that memory keeps.
fn differ(p: &Pixels, memory: &Rdram, address: u32) -> usize {
    let bytes = &memory.bytes()[address as usize..][..(WIDTH * 32 * 2) as usize];
    let wrong = bytes.as_chunks::<2>().0.iter().zip(&p.all).filter(|(b, got)| {
        let v = u16::from_be_bytes(**b);
        [11, 6, 1].into_iter().zip(**got).any(|(s, got)| {
            let five = (v >> s & 31) as u8;
            got.abs_diff(five << 3 | five >> 2) > 12
        })
    });
    wrong.count()
}

/// Draws a list with both, and gives the pixels that differ at 1x.
fn both(raster: &mut Raster, ram: &mut Ram, list: &List, address: u32) -> usize {
    let (mut rdp, mut memory) = exact(ram).expect("the exact RDP");
    rdp.commands(&list.words, &mut memory).unwrap();
    rdp.finish(&mut memory).unwrap();
    raster.restart(&[0; 4096]);
    raster.commands(&list.words, ram).unwrap();
    differ(&Pixels::of(raster, address, 1), &memory, address)
}

#[test]
fn the_exact_rdp_draws_the_same_at_1x() {
    let Some((uuid, _guard)) = device() else { return };
    let mut raster = Raster::new(uuid, RDRAM as u32).unwrap();
    let mut ram = Ram::new();
    if exact(&ram).is_none() {
        println!("skipped: the exact RDP does not run on this device");
        return;
    }
    quarters(&mut ram, TEXTURE);

    let mut shaded = start(COLOR);
    shaded.modes(0, lists::OPAQUE).combine(lists::SHADE);
    let corner = |x, y, c| Corner { color: Some(c), ..Corner::at(x, y) };
    shaded.triangle([
        corner(3.0, 2.0, [255.0, 0.0, 0.0, 255.0]),
        corner(60.0, 9.0, [0.0, 255.0, 0.0, 255.0]),
        corner(20.0, 30.0, [0.0, 0.0, 255.0, 255.0]),
    ]);

    let mut textured = start(COLOR);
    textured.load(TEXTURE, 8, 8).modes(0, lists::OPAQUE).combine(lists::TEXEL);
    textured.texture_rectangle([4, 4, 12, 12], [0, 0], 1.0);
    textured.texture_rectangle([16, 4, 32, 20], [0, 0], 0.5);
    let corner = |x: f32, y: f32| Corner {
        texel: Some([(x - 40.0) / 2.0, (y - 4.0) / 2.0]),
        ..Corner::at(x, y)
    };
    textured.triangle([corner(40.0, 4.0), corner(56.0, 4.0), corner(40.0, 20.0)]);

    let mut deep = List::new();
    deep.color_image(DEPTH, WIDTH).scissor(0, 0, WIDTH, 32).fill(0xFFFC, [0, 0, WIDTH, 32]);
    deep.color_image(COLOR, WIDTH).depth_image(DEPTH).fill(0x0001, [0, 0, WIDTH, 32]);
    deep.modes(0, lists::OPAQUE | lists::DEPTH).combine(lists::PRIMITIVE);
    let corner = |x, y, z| Corner { z: Some(z), ..Corner::at(x, y) };
    deep.primitive(0xFF00_00FF);
    deep.triangle([corner(2.0, 2.0, 0.1), corner(60.0, 2.0, 0.9), corner(2.0, 30.0, 0.1)]);
    deep.primitive(0x0000_FFFF);
    deep.triangle([corner(2.0, 2.0, 0.5), corner(60.0, 2.0, 0.5), corner(60.0, 30.0, 0.5)]);

    let mut mixed = start(COLOR);
    mixed.fill(0x003F, [0, 0, WIDTH, 32]);
    mixed.modes(0, lists::TRANSLUCENT).combine(lists::PRIMITIVE).primitive(0xFF00_0080);
    mixed.rectangle([8, 8, 24, 24]);

    let mut again = shaded_copy(&shaded);
    again.color_image(SECOND, WIDTH).fill(0x0001, [0, 0, WIDTH, 32]);
    again.load_part(COLOR, WIDTH, [0, 0, 32, 32]);
    again.modes(0, lists::OPAQUE).combine(lists::TEXEL);
    again.texture_rectangle([16, 0, 48, 32], [0, 0], 1.0);

    for (name, list, address, most) in [
        // Pixels on an edge can be on either side of it.
        ("shaded", &shaded, COLOR, 64),
        ("textured", &textured, COLOR, 32),
        ("depth", &deep, COLOR, 96),
        ("mixed", &mixed, COLOR, 0),
        ("framebuffer", &again, SECOND, 64),
    ] {
        let wrong = both(&mut raster, &mut ram, list, address);
        println!("{name}: {wrong} of 2048 pixels differ");
        assert!(wrong <= most, "{name}: {wrong} pixels differ");
    }
}

fn shaded_copy(list: &List) -> List {
    List { words: list.words.clone() }
}

#[test]
fn pictures_have_the_exact_rdps_shape_place_and_field() {
    let Some((uuid, _guard)) = device() else { return };
    let mut raster = Raster::new(uuid, RDRAM as u32).unwrap();
    let mut ram = Ram::new();
    let Some((mut rdp, mut memory)) = exact(&ram) else {
        println!("skipped: the exact RDP does not run on this device");
        return;
    };
    let mut all: Vec<ViRegisters> = Vec::new();
    let usual = registers(COLOR);
    for (lines, h, v) in [
        (525, 0x006C_02EC, 0x0025_01FF),
        (625, 0x0080_0300, 0x005F_0239),
        (625, 0x0080_0300, 0x002F_0269),
        (525, 0x0064_02F8, 0x0013_020F),
        (525, 0x008C_02D0, 0x0035_01E1),
        (524, 0x006D_02ED, 0x0024_01FE),
    ] {
        // On the console the field is bit 0, and the bits above it count half lines.
        for (serrate, current) in [(0, 0), (0, 1), (1, 0), (1, 1), (1, 0x20A), (1, 0x20B)] {
            let mut r = usual;
            r.0[0] |= serrate << 6;
            r.0[4] = current;
            r.0[6] = lines;
            r.0[9] = h;
            r.0[10] = v;
            all.push(r);
        }
    }
    let mut rgba = Vec::new();
    for r in &all {
        for field in 0..4 {
            let wanted = rdp.picture(r, field, &mut memory, &mut rgba).unwrap();
            raster.start_picture(r, field, &mut ram).unwrap();
            let got = raster.take_picture(&mut rgba).unwrap().unwrap();
            assert_eq!(got, wanted, "field {field} of {r:08X?}");
        }
    }
    println!("{} pictures", all.len() * 4);
}

/// In copy mode, a texel's own alpha bit decides in the exact RDP. The base compares it with the blend color's alpha.
#[test]
fn copy_mode_compares_with_the_blend_colors_alpha() {
    let Some((uuid, _guard)) = device() else { return };
    let mut raster = Raster::new(uuid, RDRAM as u32).unwrap();
    let mut ram = Ram::new();
    if exact(&ram).is_none() {
        println!("skipped: the exact RDP does not run on this device");
        return;
    }
    let texels: Vec<u16> = (0..64).map(|i| if i % 8 < 4 { 0xF801 } else { 0x07C0 }).collect();
    ram.write(TEXTURE, &texels);
    for alpha in [0, 1, 255] {
        let mut list = start(COLOR);
        list.load(TEXTURE, 8, 8).modes(lists::COPY, 1).blend(alpha);
        list.texture_rectangle([16, 8, 24, 16], [0, 0], 4.0);
        let wrong = both(&mut raster, &mut ram, &list, COLOR);
        // With 0, the base draws the 32 texels without alpha too.
        assert_eq!(wrong, if alpha == 0 { 32 } else { 0 }, "a blend alpha of {alpha}");
    }
}

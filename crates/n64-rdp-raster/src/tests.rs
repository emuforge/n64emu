//! Command lists of our own, drawn on a GPU, and their pixels.
//!
//! They run on the device whose exact name is in `N64_RASTER_TEST_DEVICE`, one after the other. Without it they are
//! skipped, and say so. They fail if there is no such device.

mod exact;
mod lists;
#[cfg(unix)]
mod shared;

use std::ops::Range;
use std::sync::{Mutex, MutexGuard, PoisonError};

use self::lists::{Corner, List};
use crate::gpu::Renderer;
use crate::{Error, Picture, Raster, Source, ViRegisters};

pub(super) const RDRAM: usize = 4 << 20;
const COLOR: u32 = 0x10_0000;
const SECOND: u32 = 0x18_0000;
const DEPTH: u32 = 0x20_0000;
const TEXTURE: u32 = 0x30_0000;
const WIDTH: u32 = 64;

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const BLACK: [u8; 4] = [0, 0, 0, 255];

/// One test uses the GPU at a time.
static GPU: Mutex<()> = Mutex::new(());

/// The device to test on, or a note that none is named. Panics if the one that is named is not there.
pub(super) fn device() -> Option<([u8; 16], MutexGuard<'static, ()>)> {
    let Ok(name) = std::env::var("N64_RASTER_TEST_DEVICE") else {
        println!("skipped: N64_RASTER_TEST_DEVICE names no device");
        return None;
    };
    let uuid = crate::gpu::vk::device_named(&name)
        .unwrap_or_else(|e| panic!("N64_RASTER_TEST_DEVICE: {e}"));
    Some((uuid, GPU.lock().unwrap_or_else(PoisonError::into_inner)))
}

/// RDRAM, with the exact RDP's bytes beside those that are there at once.
pub(super) struct Ram {
    pub now: Vec<u8>,
    pub exact: Vec<u8>,
    pub waits: u32,
}

impl Ram {
    pub fn new() -> Ram {
        Ram { now: vec![0; RDRAM], exact: vec![0; RDRAM], waits: 0 }
    }

    /// The processor writes halfwords.
    pub fn write(&mut self, address: u32, values: &[u16]) {
        for (i, v) in values.iter().enumerate() {
            let at = address as usize + i * 2;
            self.now[at..at + 2].copy_from_slice(&v.to_be_bytes());
            self.exact[at..at + 2].copy_from_slice(&v.to_be_bytes());
        }
    }
}

impl Source for Ram {
    fn now(&mut self, range: Range<u32>) -> &[u8] {
        &self.now[range.start as usize..range.end as usize]
    }

    fn exact(&mut self, range: Range<u32>) -> Result<&[u8], Error> {
        self.waits += 1;
        Ok(&self.exact[range.start as usize..range.end as usize])
    }
}

/// A framebuffer's pixels, at a scale.
struct Pixels {
    scale: u32,
    width: u32,
    all: Vec<[u8; 4]>,
}

impl Pixels {
    fn of(raster: &mut Raster, address: u32, scale: u32) -> Pixels {
        let (width, all) = raster.renderer.pixels(address).unwrap().expect("a framebuffer");
        assert_eq!(width, WIDTH * scale);
        Pixels { scale, width, all }
    }

    /// Checks every pixel of the larger image that is in this part of the console's one.
    fn check(&self, area: [u32; 4], color: [u8; 4]) {
        let [left, top, right, bottom] = area.map(|v| v * self.scale);
        for y in top..bottom {
            for x in left..right {
                let got = self.all[(y * self.width + x) as usize];
                let near = (0..3).all(|i| got[i].abs_diff(color[i]) <= 1);
                assert!(near, "({x}, {y}) at {}x: {got:?} and not {color:?}", self.scale);
            }
        }
    }

    /// In the console's pixels, which can be parts of one.
    fn at(&self, x: f32, y: f32) -> [u8; 4] {
        let at = |v: f32| (v * self.scale as f32) as u32;
        self.all[(at(y) * self.width + at(x)) as usize]
    }
}

/// Runs a test at every scale and with both formats of color: with the shader for every state, and again when those for single states are
/// there.
fn at_every_scale(test: impl Fn(&mut Raster, &mut Ram, u32)) {
    let Some((uuid, _guard)) = device() else { return };
    for (scale, deep) in [1, 2, 4].into_iter().flat_map(|s| [(s, true), (s, false)]) {
        let mut raster = Raster::new(uuid, RDRAM as u32).unwrap();
        raster.renderer = Renderer::new(uuid, deep).unwrap();
        raster.set_scale(scale).unwrap();
        test(&mut raster, &mut Ram::new(), scale);
        raster.renderer.settle_pipelines().unwrap();
        raster.restart(&[0; 4096]);
        test(&mut raster, &mut Ram::new(), scale);
    }
}

/// A list for one image of 64 by 32 pixels, filled with black.
fn start(color: u32) -> List {
    let mut list = List::new();
    list.color_image(color, WIDTH).scissor(0, 0, WIDTH, 32).fill(0x0001, [0, 0, WIDTH, 32]);
    list
}

#[test]
fn a_fill_covers_its_rectangle_and_rdram_is_around_it() {
    at_every_scale(|raster, ram, scale| {
        // Green, as the processor left it.
        ram.write(COLOR, &[0x07C1; 64 * 32]);
        let mut list = List::new();
        list.color_image(COLOR, WIDTH).scissor(0, 0, WIDTH, 32).fill(0xF801, [8, 4, 24, 12]);
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        p.check([8, 4, 24, 12], RED);
        p.check([0, 0, 64, 4], GREEN);
        p.check([0, 4, 8, 12], GREEN);
        p.check([24, 4, 64, 12], GREEN);
        assert_eq!(ram.waits, 0);
    });
}

#[test]
fn a_flat_triangle_has_straighter_edges_at_a_larger_scale() {
    at_every_scale(|raster, ram, scale| {
        let mut list = start(COLOR);
        list.modes(0, lists::OPAQUE).combine(lists::PRIMITIVE).primitive(0xFF00_00FF);
        list.triangle([(8.0, 4.0), (40.0, 4.0), (8.0, 28.0)].map(|(x, y)| Corner::at(x, y)));
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        p.check([8, 4, 20, 16], RED);
        p.check([0, 0, 8, 32], BLACK);
        p.check([42, 0, 64, 32], BLACK);
        // The long edge goes through (24, 16).
        let part = 1.0 / scale as f32;
        assert_eq!(p.at(24.0 - 1.5 * part, 16.0 - 1.5 * part), RED);
        assert_eq!(p.at(24.0 + 1.5 * part, 16.0 + 1.5 * part), BLACK);
    });
}

#[test]
fn a_shaded_triangle_goes_from_one_color_to_another() {
    at_every_scale(|raster, ram, scale| {
        let mut list = start(COLOR);
        list.modes(0, lists::OPAQUE).combine(lists::SHADE);
        let corner =
            |x, y, red| Corner { color: Some([red, 0.0, 255.0, 255.0]), ..Corner::at(x, y) };
        list.triangle([corner(0.0, 0.0, 0.0), corner(64.0, 0.0, 255.0), corner(0.0, 32.0, 0.0)]);
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        for x in [4.0f32, 16.0, 32.0, 48.0] {
            let [red, green, blue, _] = p.at(x, 2.0);
            let wanted = (x + 0.5 / scale as f32) * 255.0 / 64.0;
            assert!((f32::from(red) - wanted).abs() < 3.0, "{red} at {x}, and not {wanted}");
            assert_eq!((green, blue), (0, 255));
        }
    });
}

/// 8 by 8 texels: red, green, blue and white quarters.
fn quarters(ram: &mut Ram, address: u32) {
    let texels: Vec<u16> = (0..64)
        .map(|i| match (i % 8 / 4, i / 32) {
            (0, 0) => 0xF801,
            (_, 0) => 0x07C1,
            (0, _) => 0x003F,
            _ => 0xFFFF,
        })
        .collect();
    ram.write(address, &texels);
}

#[test]
fn a_texture_is_drawn_by_a_rectangle_and_by_triangles() {
    at_every_scale(|raster, ram, scale| {
        quarters(ram, TEXTURE);
        let mut list = start(COLOR);
        list.load(TEXTURE, 8, 8).modes(0, lists::OPAQUE).combine(lists::TEXEL);
        // One texel for a pixel, and one for two pixels.
        list.texture_rectangle([4, 4, 12, 12], [0, 0], 1.0);
        list.texture_rectangle([16, 4, 32, 20], [0, 0], 0.5);
        let corner =
            |x: f32, y: f32| Corner { texel: Some([x - 40.0, y - 4.0]), ..Corner::at(x, y) };
        list.triangle([corner(40.0, 4.0), corner(48.0, 4.0), corner(40.0, 12.0)]);
        list.triangle([corner(48.0, 4.0), corner(48.0, 12.0), corner(40.0, 12.0)]);
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        for (x, size) in [(4, 4), (16, 8), (40, 4)] {
            p.check([x, 4, x + size, 4 + size], RED);
            p.check([x + size, 4, x + 2 * size, 4 + size], GREEN);
            p.check([x, 4 + size, x + size, 4 + 2 * size], BLUE);
            p.check([x + size, 4 + size, x + 2 * size, 4 + 2 * size], [255; 4]);
        }
        p.check([32, 0, 40, 32], BLACK);
    });
}

#[test]
fn copy_mode_leaves_out_texels_without_alpha() {
    at_every_scale(|raster, ram, scale| {
        let texels: Vec<u16> = (0..64).map(|i| if i % 8 < 4 { 0xF801 } else { 0x07C0 }).collect();
        ram.write(TEXTURE, &texels);
        let mut list = start(COLOR);
        list.load(TEXTURE, 8, 8).modes(lists::COPY, 1);
        list.texture_rectangle([16, 8, 24, 16], [0, 0], 4.0);
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        p.check([16, 8, 20, 16], RED);
        p.check([20, 8, 24, 16], BLACK);
        p.check([0, 0, 16, 32], BLACK);
    });
}

#[test]
fn noise_leaves_black_as_it_is_and_the_mean_of_others() {
    at_every_scale(|raster, ram, scale| {
        for level in [0u32, 1, 40, 128, 255] {
            let mut list = start(COLOR);
            list.modes(0, lists::OPAQUE).dither(2, 3).combine(lists::PRIMITIVE);
            list.primitive((level * 0x0101_0100) | 0xFF).rectangle([0, 0, WIDTH, 32]);
            raster.commands(&list.words, ram).unwrap();
            let p = Pixels::of(raster, COLOR, scale);
            let all: Vec<f64> = p
                .all
                .iter()
                .take((WIDTH * 32 * scale * scale) as usize)
                .map(|p| f64::from(p[0]))
                .collect();
            let mean = all.iter().sum::<f64>() / all.len() as f64;
            assert!(
                (mean - f64::from(level)).abs() < 0.3,
                "{level} at {scale}x has a mean of {mean}"
            );
            let varies = all.iter().any(|&v| (v - f64::from(level)).abs() > 2.0);
            assert_eq!(varies, matches!(level, 40 | 128), "{level} at {scale}x");
        }
    });
}

/// Games draw a picture again through tiles whose size says nothing. They still get the larger framebuffer, and nothing waits for RDRAM.
#[test]
fn a_tile_without_an_end_reads_a_framebuffer_at_its_full_size() {
    at_every_scale(|raster, ram, scale| {
        let mut list = start(COLOR);
        list.modes(0, lists::OPAQUE).combine(lists::PRIMITIVE).primitive(0xFF00_00FF);
        list.triangle([Corner::at(0.0, 0.0), Corner::at(32.0, 0.0), Corner::at(0.0, 16.0)]);
        list.color_image(SECOND, WIDTH).fill(0x0001, [0, 0, WIDTH, 32]);
        list.load_part(COLOR, WIDTH, [0, 0, 32, 16]).endless_tile(32);
        list.modes(0, lists::OPAQUE).combine(lists::TEXEL);
        list.texture_rectangle([0, 0, 32, 16], [0, 0], 1.0);
        let waits = ram.waits;
        raster.commands(&list.words, ram).unwrap();
        let (from, to) = (Pixels::of(raster, COLOR, scale), Pixels::of(raster, SECOND, scale));
        for y in 0..16 * scale {
            let row = (y * from.width) as usize..(y * from.width + 32 * scale) as usize;
            assert_eq!(from.all[row.clone()], to.all[row], "row {y} at {scale}x");
        }
        assert_eq!(ram.waits, waits);
    });
}

/// The RSP rounds the slopes of edges, so an edge ends a little beside the corner that it goes to. Triangles that share one have the same
/// slope for it, and between them no pixel is left out or drawn twice.
#[test]
fn triangles_that_share_an_edge_have_no_pixel_between_them() {
    // In quarters of a pixel, as the RSP has them.
    let shapes: [&[[u32; 3]]; 3] = [
        &[[100, 48, 0], [0, 0, 1], [252, 0, 1], [252, 124, 1], [0, 124, 1], [0, 0, 1]],
        &[
            [33, 90, 0],
            [0, 0, 1],
            [126, 0, 1],
            [252, 0, 1],
            [252, 124, 1],
            [201, 124, 1],
            [0, 124, 1],
            [0, 0, 1],
        ],
        &[[127, 0, 0], [0, 0, 1], [0, 80, 1], [127, 80, 1], [252, 80, 1], [252, 0, 1]],
    ];
    at_every_scale(|raster, ram, scale| {
        for (i, shape) in shapes.iter().enumerate() {
            let mut list = start(COLOR);
            list.modes(0, lists::TRANSLUCENT).combine(lists::PRIMITIVE).primitive(0xFFFF_FF80);
            let corner = |c: &[u32; 3]| Corner::at(c[0] as f32 / 4.0, c[1] as f32 / 4.0);
            for pair in shape[1..].windows(2) {
                list.rounded_triangle(
                    [corner(&shape[0]), corner(&pair[0]), corner(&pair[1])],
                    0x3F,
                );
            }
            raster.commands(&list.words, ram).unwrap();
            let p = Pixels::of(raster, COLOR, scale);
            let bottom = shape.iter().map(|c| c[1]).max().unwrap() / 4;
            let mut wrong = Vec::new();
            for (y, x) in
                (scale..bottom * scale).flat_map(|y| (scale..62 * scale).map(move |x| (y, x)))
            {
                // Around a corner, the ends of the edges are where they are.
                let near = |c: &[u32; 3]| {
                    (x * 4).abs_diff(c[0] * scale) <= 4 && (y * 4).abs_diff(c[1] * scale) <= 4
                };
                let got = p.all[(y * p.width + x) as usize][0];
                if !shape.iter().any(near) && got.abs_diff(128) > 4 {
                    wrong.push((x, y, got));
                }
            }
            assert!(
                wrong.is_empty(),
                "shape {i} at {scale}x: {} pixels, {:?}",
                wrong.len(),
                &wrong[..wrong.len().min(6)]
            );
        }
    });
}

/// See-through fans around a corner, with every corner on a quarter of a pixel. Inside of a fan each pixel is drawn once, and outside of it
/// none is, also right at the corners.
#[test]
fn fans_draw_what_is_inside_of_them_once() {
    let mut seed = 1u32;
    let mut random = move |n: u32| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (seed >> 16) % n
    };
    // Eight corners around the middle one, each in a part of its own, so that the fan goes around it once.
    let fans: Vec<[[i32; 2]; 9]> = (0..60)
        .map(|_| {
            let middle = [104 + random(48) as i32, 48 + random(24) as i32];
            let ways = [[-1, -1], [0, -1], [1, -1], [1, 0], [1, 1], [0, 1], [-1, 1], [-1, 0]];
            let mut fan = [middle; 9];
            for (corner, way) in fan[1..].iter_mut().zip(ways) {
                for (i, most) in [96, 44].into_iter().enumerate() {
                    corner[i] += way[i] * (8 + random(most - 8) as i32);
                }
            }
            fan
        })
        .collect();
    at_every_scale(|raster, ram, scale| {
        for (n, fan) in fans.iter().enumerate() {
            // Slopes that are exact but for their last bits, and rougher ones.
            let rough = [0x3, 0x3F][n % 2];
            let mut list = start(COLOR);
            list.modes(0, lists::TRANSLUCENT).combine(lists::PRIMITIVE).primitive(0xFFFF_FF80);
            let triangles: Vec<[[i32; 2]; 3]> =
                (1..9).map(|i| [fan[0], fan[i], fan[i % 8 + 1]]).collect();
            for t in &triangles {
                let corners = t.map(|[x, y]| Corner::at(x as f32 / 4.0, y as f32 / 4.0));
                list.rounded_triangle(corners, rough);
            }
            raster.commands(&list.words, ram).unwrap();
            let p = Pixels::of(raster, COLOR, scale);
            let scale = scale as i32;
            for (y, x) in (0..32 * scale).flat_map(|y| (0..64 * scale).map(move |x| (y, x))) {
                // On which side of each edge the pixel is, in quarters of a pixel times the scale.
                let sides = |t: &[[i32; 2]; 3]| {
                    [0, 1, 2].map(|i| {
                        let ([ax, ay], [bx, by]) = (t[i], t[(i + 1) % 3]);
                        (bx - ax) * (4 * y - ay * scale) - (by - ay) * (4 * x - ax * scale)
                    })
                };
                let outer = triangles.iter().any(|t| {
                    let s = sides(t);
                    s[1] == 0 && s[0] >= 0 && s[2] >= 0
                });
                let inside = triangles.iter().any(|t| sides(t).iter().all(|&s| s >= 0));
                // A pixel on the outline belongs to either side.
                let got = p.all[(y * p.width as i32 + x) as usize][0];
                let once = got.abs_diff(128) <= 4;
                assert!(
                    if outer {
                        once || got == 0
                    } else if inside {
                        once
                    } else {
                        got == 0
                    },
                    "fan {n} at {scale}x: {got} at {x}, {y}, {fan:?}"
                );
            }
        }
    });
}

#[test]
fn the_nearer_triangle_is_seen_and_a_far_one_is_not() {
    at_every_scale(|raster, ram, scale| {
        let mut list = List::new();
        // Depth is cleared as a color image, as games do it.
        list.color_image(DEPTH, WIDTH).scissor(0, 0, WIDTH, 32);
        list.fill(0xFFFC, [0, 0, WIDTH, 32]);
        list.color_image(COLOR, WIDTH).depth_image(DEPTH).fill(0x0001, [0, 0, WIDTH, 32]);
        list.modes(0, lists::OPAQUE | lists::DEPTH).combine(lists::PRIMITIVE);
        let square = |list: &mut List, x: f32, z: f32| {
            let corner = |dx, y| Corner { z: Some(z), ..Corner::at(x + dx, y) };
            list.triangle([corner(0.0, 4.0), corner(24.0, 4.0), corner(0.0, 28.0)]);
            list.triangle([corner(24.0, 4.0), corner(24.0, 28.0), corner(0.0, 28.0)]);
        };
        list.primitive(0xFF00_00FF);
        square(&mut list, 4.0, 0.25);
        list.primitive(0x0000_FFFF);
        square(&mut list, 16.0, 0.5);
        list.primitive(0x00FF_00FF);
        square(&mut list, 32.0, 0.125);
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        p.check([4, 4, 28, 28], RED);
        p.check([28, 4, 32, 28], BLUE);
        p.check([32, 4, 56, 28], GREEN);
        p.check([56, 0, 64, 32], BLACK);
    });
}

#[test]
fn half_an_alpha_mixes_with_what_is_there() {
    at_every_scale(|raster, ram, scale| {
        let mut list = start(COLOR);
        list.fill(0x003F, [0, 0, WIDTH, 32]);
        list.modes(0, lists::TRANSLUCENT).combine(lists::PRIMITIVE).primitive(0xFF00_0080);
        list.rectangle([8, 8, 24, 24]);
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        let [red, green, blue, _] = p.at(16.0, 16.0);
        assert!(red.abs_diff(128) <= 2 && green == 0 && blue.abs_diff(127) <= 2, "{red} {blue}");
        p.check([0, 0, 8, 32], BLUE);
    });
}

#[test]
fn a_framebuffer_is_a_texture_at_the_larger_size() {
    at_every_scale(|raster, ram, scale| {
        // A triangle, whose edge has the larger scale's steps, and a copy of a part of it.
        let mut list = start(COLOR);
        list.modes(0, lists::OPAQUE).combine(lists::PRIMITIVE).primitive(0xFF00_00FF);
        list.triangle([(0.0, 0.0), (32.0, 0.0), (0.0, 32.0)].map(|(x, y)| Corner::at(x, y)));
        list.color_image(SECOND, WIDTH).fill(0x0001, [0, 0, WIDTH, 32]);
        list.load_part(COLOR, WIDTH, [0, 0, 32, 32]);
        list.modes(0, lists::OPAQUE).combine(lists::TEXEL);
        list.texture_rectangle([16, 0, 48, 32], [0, 0], 1.0);
        raster.commands(&list.words, ram).unwrap();
        let first = Pixels::of(raster, COLOR, scale);
        let second = Pixels::of(raster, SECOND, scale);
        second.check([0, 0, 16, 32], BLACK);
        second.check([48, 0, 64, 32], BLACK);
        let mut edges = 0;
        for y in 0..32 * scale {
            for x in 0..32 * scale {
                let a = first.all[(y * first.width + x) as usize];
                let b = second.all[(y * second.width + x + 16 * scale) as usize];
                assert_eq!(a[..3], b[..3], "({x}, {y}) at {scale}x");
                edges += u32::from(a == RED && x == 32 * scale - 1 - y);
            }
        }
        // The edge has a step for each row of the larger image.
        let line = (0..32 * scale).filter(|y| {
            let row = (y * second.width) as usize;
            let red = |x: u32| second.all[row + (x + 16 * scale) as usize][0] > 128;
            let end = (0..32 * scale).filter(|x| red(*x)).count() as u32;
            end.abs_diff(32 * scale - y) <= 1
        });
        assert_eq!(line.count() as u32, 32 * scale, "{edges}");
        assert_eq!(ram.waits, 0, "nothing was read back");
    });
}

#[test]
fn a_framebuffer_is_read_as_another_format() {
    at_every_scale(|raster, ram, scale| {
        // 0x80FF as a color. As intensity and alpha it is a gray of 0x80.
        let mut list = start(COLOR);
        list.fill(0x80FF, [0, 0, 32, 32]);
        list.color_image(SECOND, WIDTH).fill(0x0001, [0, 0, WIDTH, 32]);
        list.load_part(COLOR, WIDTH, [0, 0, 32, 32]).tile_format(lists::IA16, 32);
        list.modes(0, lists::OPAQUE).combine(lists::TEXEL);
        list.texture_rectangle([0, 0, 32, 32], [0, 0], 1.0);
        raster.commands(&list.words, ram).unwrap();
        let [red, green, blue, _] = Pixels::of(raster, SECOND, scale).at(8.0, 8.0);
        assert!(red.abs_diff(0x80) <= 4 && red == green && green == blue, "{red} {green} {blue}");
    });
}

#[test]
fn what_the_processor_writes_into_a_framebuffer_is_there() {
    at_every_scale(|raster, ram, scale| {
        let mut list = start(COLOR);
        list.fill(0xF801, [0, 0, WIDTH, 32]);
        raster.commands(&list.words, ram).unwrap();
        // Four pixels on row 3. The rest of RDRAM is not what the exact RDP will leave there.
        let at = COLOR + (3 * WIDTH + 8) * 2;
        ram.write(at, &[0x07C1; 4]);
        raster.written(at..at + 8);
        let mut list = List::new();
        list.color_image(COLOR, WIDTH).scissor(0, 0, WIDTH, 32).fill(0x003F, [0, 16, WIDTH, 32]);
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        p.check([8, 3, 12, 4], GREEN);
        p.check([0, 3, 8, 4], RED);
        p.check([0, 4, WIDTH, 16], RED);
        p.check([0, 16, WIDTH, 32], BLUE);

        // Written over as a whole, it is taken from RDRAM again.
        ram.write(COLOR, &[0x07C1; 64 * 32]);
        raster.written(COLOR..COLOR + 64 * 32 * 2);
        let mut list = List::new();
        list.color_image(COLOR, WIDTH).scissor(0, 0, WIDTH, 32).fill(0xF801, [0, 0, 8, 8]);
        raster.commands(&list.words, ram).unwrap();
        let p = Pixels::of(raster, COLOR, scale);
        p.check([0, 0, 8, 8], RED);
        p.check([8, 0, WIDTH, 8], GREEN);
    });
}

#[test]
fn what_an_earlier_call_drew_is_waited_for_only_when_a_texture_needs_it() {
    at_every_scale(|raster, ram, scale| {
        let mut list = start(COLOR);
        list.fill(0xF801, [0, 0, WIDTH, 32]);
        raster.commands(&list.words, ram).unwrap();
        // As a block with lines of another length, the framebuffer's copy does not fit.
        ram.exact[COLOR as usize..][..128].copy_from_slice(&[0x07, 0xC1].repeat(64));
        let mut list = start(SECOND);
        list.load(COLOR, 8, 8);
        raster.commands(&list.words, ram).unwrap();
        assert_eq!(ram.waits, 0);
        let mut list = List::new();
        list.color_image(SECOND, WIDTH).scissor(0, 0, WIDTH, 32);
        list.modes(0, lists::OPAQUE).combine(lists::TEXEL);
        list.texture_rectangle([0, 0, 8, 8], [0, 0], 1.0);
        raster.commands(&list.words, ram).unwrap();
        assert_eq!(ram.waits, 1);
        Pixels::of(raster, SECOND, scale).check([0, 0, 8, 8], GREEN);
    });
}

/// 320 by 240 pixels of 16 bits on NTSC, without interlacing, gamma or noise.
pub(super) fn registers(origin: u32) -> ViRegisters {
    ViRegisters([
        0x0000_3202,
        origin,
        320,
        2,
        0,
        0x03E5_2239,
        525,
        0xC15,
        0x0C15_0C15,
        0x006C_02EC,
        0x0025_01FF,
        0x000E_0204,
        0x200,
        0x400,
    ])
}

fn picture(raster: &mut Raster, r: &ViRegisters, ram: &mut Ram) -> (Picture, Vec<u8>) {
    let mut rgba = Vec::new();
    raster.start_picture(r, 0, ram).unwrap();
    let picture = raster.take_picture(&mut rgba).unwrap().expect("a picture");
    assert_eq!(rgba.len(), (picture.width * picture.height * 4) as usize);
    (picture, rgba)
}

#[test]
fn the_vi_shows_a_framebuffer_that_was_drawn() {
    at_every_scale(|raster, ram, scale| {
        let mut list = List::new();
        list.color_image(COLOR, 320).scissor(0, 0, 320, 240).fill(0xF801, [0, 0, 160, 240]);
        list.fill(0x003F, [160, 0, 320, 240]).full_sync();
        raster.commands(&list.words, ram).unwrap();
        let (p, rgba) = picture(raster, &registers(COLOR), ram);
        assert_eq!((p.width, p.height, p.field), (625 * scale, 237 * scale, None));
        let at = |x: u32, y: u32| {
            let i = ((y * p.width + x) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        // Dot 320 of the line is pixel 160, and the first eight dots are not shown.
        for y in [0, p.height / 2, p.height - 1] {
            assert_eq!(at(0, y), RED);
            assert_eq!(at((320 - 8) * scale - 2 * scale, y), RED);
            assert_eq!(at((320 - 8) * scale + 2 * scale, y), BLUE);
            assert_eq!(at(p.width - 1, y), BLUE);
        }
        assert_eq!(ram.waits, 0);
    });
}

#[test]
fn the_vi_shows_what_the_processor_drew() {
    at_every_scale(|raster, ram, scale| {
        ram.write(COLOR, &[0x07C1; 320 * 240]);
        ram.write(COLOR, &[0xF801; 320 * 100]);
        let (p, rgba) = picture(raster, &registers(COLOR), ram);
        assert_eq!((p.width, p.height), (625 * scale, 237 * scale));
        let at = |y: u32| rgba[(y * scale * p.width * 4) as usize..][..4].to_vec();
        assert_eq!((at(0), at(95)), (RED.to_vec(), RED.to_vec()));
        assert_eq!((at(105), at(236)), (GREEN.to_vec(), GREEN.to_vec()));
        // Off, it shows nothing.
        let mut r = registers(COLOR);
        r.0[0] = 0;
        assert_eq!(picture(raster, &r, ram).0, Picture::default());
        assert!(raster.take_picture(&mut Vec::new()).unwrap().is_none());
    });
}

#[test]
fn random_commands_do_not_fail() {
    let Some((uuid, _guard)) = device() else { return };
    let mut raster = Raster::new(uuid, RDRAM as u32).unwrap();
    let mut ram = Ram::new();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for b in &mut ram.now {
        *b = random() as u8;
    }
    ram.exact.copy_from_slice(&ram.now);
    for round in 0..40 {
        raster.set_scale([1, 2, 4][round % 3]).unwrap();
        let mut words = Vec::new();
        for _ in 0..60 {
            let mut first = random() & 0x3FFF_FFFF_FFFF_FFFF;
            if random() % 4 != 0 {
                // Mostly commands that draw or set something for draws.
                let kinds = [
                    0x08, 0x0A, 0x0C, 0x0F, 0x24, 0x25, 0x30, 0x33, 0x34, 0x35, 0x36, 0x2F, 0x3C,
                    0x3D,
                ];
                first = first & !(0x3F << 56) | kinds[random() as usize % kinds.len()] << 56;
            }
            if matches!(first >> 56, 0x3D..=0x3F) {
                // Images in RDRAM, and not too wide, most of the time.
                first &= !(0x300 << 32 | 0xC0_0007);
            }
            words.push(first);
            words.extend((1..n64_rdp::length(first)).map(|_| random()));
        }
        raster.commands(&words, &mut ram).unwrap();
        let at = random() as u32 % (RDRAM as u32 - 64);
        raster.written(at..at + 64);
        let mut r = registers(random() as u32 & 0x3F_FFF8);
        r.0[2] = 1 + random() as u32 % 1023;
        r.0[0] = 2 | random() as u32 & 0x49;
        picture(&mut raster, &r, &mut ram);
    }
}

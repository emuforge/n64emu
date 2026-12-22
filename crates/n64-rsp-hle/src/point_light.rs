//! The lights of Conker's Bad Fur Day, which have positions.
//!
//! Two microcodes have them: `F3DEXBG.NoN 2.08`, and one that has the banner of `F3DEX.NoN 2.08`.
//! The formulas are fitted to what both make of synthetic display lists on the LLE RSP, and gave
//! the same colours in all of some 7,500 random cases.

use crate::gfx_setup::{Mtx, cosine, dir_to_model, rcp};
use crate::{Gbi2Rev, gfx_setup::Arith};

/// Bytes of a light: two for `gSPLookAt` come first, then the lights, and the ambient one.
pub(crate) const LIGHT_SIZE: usize = 48;
const MAX_LIGHTS: usize = 16;
const ARITH: Arith = Arith::Gbi2(Gbi2Rev::V208);

#[derive(Clone, Copy, Debug, Default)]
struct PointLight {
    rgb: [u8; 3],
    dir: [i8; 3],
    dir_model: [i32; 3],
    power: u8,
    at: [i16; 4],
}

/// The lights, and what the microcode needs to place a corner among them.
#[derive(Clone, Debug)]
pub(crate) struct PointLights {
    /// The microcode has normals: `x` and `y` in a table, and `z` in the vertex.
    pub(crate) with_normals: bool,
    lights: [PointLight; MAX_LIGHTS],
    count: usize,
    /// `G_MOVEWORD` `0x10`: scale (whole, then fraction) and offset from clip space to the space of
    /// the lights. The microcode keeps each twice, for the two corners that it computes at once.
    /// Only the second copy is used here, as the game gives both the same.
    space: [[i16; 4]; 3],
    /// `x` and `y` of the normals of 32 vertices.
    normals: [i8; 64],
}

/// What a corner is lit by.
pub(crate) struct Corner {
    pub(crate) clip: [i32; 4],
    pub(crate) normal: [i32; 3],
    pub(crate) rgb: [u8; 3],
    /// `G_LIGHTING` alone lights by distance only; with `0x40_0000` the normal counts too.
    pub(crate) by_normal: bool,
}

impl PointLights {
    pub(crate) fn new(with_normals: bool) -> Self {
        Self {
            with_normals,
            lights: [PointLight::default(); MAX_LIGHTS],
            count: 0,
            space: [[0; 4]; 3],
            normals: [0; 64],
        }
    }

    /// `G_MW_NUMLIGHT`. `false` for a number that the microcode does not take: it hangs with an
    /// even number of lights.
    pub(crate) fn set_count(&mut self, bytes: u32) -> bool {
        self.count = bytes as usize / LIGHT_SIZE;
        self.count < MAX_LIGHTS && (self.count == 0 || self.count % 2 == 1)
    }

    pub(crate) fn set_space(&mut self, offset: usize, word: u32) {
        if offset < 48 && offset & 8 != 0 {
            let lane = offset >> 1 & 2;
            self.space[offset >> 4][lane] = (word >> 16) as i16;
            self.space[offset >> 4][lane + 1] = word as i16;
        }
    }

    pub(crate) fn set_normals(&mut self, raw: &[u8; 64]) {
        self.normals = raw.map(|b| b as i8);
    }

    pub(crate) fn set_light(&mut self, index: usize, raw: &[u8; LIGHT_SIZE]) {
        if let Some(light) = self.lights.get_mut(index) {
            let dir = [raw[8] as i8, raw[9] as i8, raw[10] as i8];
            let at = [40, 42, 44, 46].map(|o| i16::from_be_bytes([raw[o], raw[o + 1]]));
            let rgb = [raw[4], raw[5], raw[6]];
            *light = PointLight { rgb, dir, power: raw[12], at, ..PointLight::default() };
        }
    }

    /// Turns the directions into the space of the model.
    pub(crate) fn turn(&mut self, mv: &Mtx) {
        for light in &mut self.lights[..self.count] {
            light.dir_model = dir_to_model(mv, light.dir, ARITH);
        }
    }

    /// The normal of the vertex in a slot, whose own part is `z`.
    pub(crate) fn normal(&self, slot: usize, z: i8) -> [i32; 3] {
        let at = |i: usize| i32::from(self.normals.get(i).copied().unwrap_or(0));
        [at(slot * 2), at(slot * 2 + 1), i32::from(z)]
    }

    /// The colour of a corner.
    pub(crate) fn light(&self, corner: &Corner) -> [u8; 3] {
        let clamp = |v: i64| v.clamp(-0x8000, 0x7FFF);
        let [whole, fraction, offset] = &self.space;
        let at: [i64; 4] = std::array::from_fn(|k| {
            let scale = i64::from(whole[k]) << 16 | i64::from(fraction[k] as u16);
            let v = i64::from(corner.clip[k]) + (i64::from(offset[k]) << 16);
            let v = v.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
            clamp((v * scale) >> 32)
        });
        let facing =
            |light: &PointLight| i64::from(cosine(corner.normal, light.dir_model).clamp(0, 0x7FFF));

        let ambient = self.lights[self.count].rgb;
        let mut sum = ambient.map(|c| (i64::from(c) << 8) * 0x7FFF + 0x8000);
        let (last, near) = match self.lights[..self.count].split_last() {
            Some((last, near)) => (Some(last), near),
            None => (None, &[][..]),
        };
        for light in near {
            let apart: i64 = (0..4).map(|k| clamp(i64::from(light.at[k]) - at[k]).pow(2)).sum();
            let near = i64::from(rcp(apart.clamp(1, i64::from(i32::MAX)) as i32));
            // 1.16: a light of power 1 has half of its colour at a distance of 64.
            let part = ((i64::from(light.power) * near) >> 4).min(0x1_0000);
            let by = if corner.by_normal && self.with_normals { facing(light) } else { 0x8000 };
            for (sum, c) in sum.iter_mut().zip(light.rgb) {
                *sum += (((i64::from(c) << 7) * part) >> 16) * by * 2;
            }
        }
        // The last light has a direction only, and needs normals.
        if let Some(light) = last.filter(|_| self.with_normals) {
            let by = facing(light);
            for (sum, c) in sum.iter_mut().zip(light.rgb) {
                *sum += (i64::from(c) << 8) * by;
            }
        }
        std::array::from_fn(|k| {
            let light = (sum[k] >> 16).min(0x7FFF);
            ((light * (i64::from(corner.rgb[k]) << 8) + 0x8000) >> 23) as u8
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A light of power 8 at `at`, one without colour, and one with a direction.
    fn lights(with_normals: bool, at: [i16; 4]) -> PointLights {
        let mut lights = PointLights::new(with_normals);
        let light = |rgb: [u8; 3], power: u8, at: [i16; 4]| {
            let mut raw = [0; LIGHT_SIZE];
            raw[4..7].copy_from_slice(&rgb);
            raw[10] = 127;
            raw[12] = power;
            for (i, v) in at.iter().enumerate() {
                raw[40 + 2 * i..42 + 2 * i].copy_from_slice(&v.to_be_bytes());
            }
            raw
        };
        assert!(lights.set_count(3 * LIGHT_SIZE as u32));
        lights.set_light(0, &light([255; 3], 8, at));
        lights.set_light(1, &light([0; 3], 0, [0; 4]));
        lights.set_light(2, &light([0, 0, 200], 0, [0; 4]));
        // The space of the lights is clip space.
        for (offset, word) in [(8, 0x0001_0001), (12, 0x0001_0000)] {
            lights.set_space(offset, word);
        }
        lights.turn(&Mtx::IDENTITY);
        lights
    }

    fn corner(normal: [i32; 3], by_normal: bool) -> Corner {
        Corner { clip: [0; 4], normal, rgb: [255; 3], by_normal }
    }

    #[test]
    fn a_light_falls_off_with_the_square_of_its_distance() {
        let at = |x| lights(false, [x, 0, 0, 0]).light(&corner([0; 3], false))[0];
        // As the LLE RSP gives it.
        assert_eq!([at(64), at(128), at(234), at(256)], [254, 254, 76, 63]);
    }

    #[test]
    fn the_offset_is_added_before_the_scale() {
        let mut l = lights(false, [-300, 0, 0, 0]);
        l.set_space(8, 0xFFFF_0001); // x times -1
        l.set_space(40, 100 << 16);
        let mut c = corner([0; 3], false);
        c.clip[0] = 134 << 16;
        // (134 + 100) * -1 is 66 away from the light.
        assert_eq!(l.light(&c)[0], 254);
        l.set_space(40, 0);
        c.clip[0] = 66 << 16; // -66 is 234 away
        assert_eq!(l.light(&c)[0], 76);
    }

    #[test]
    fn the_normal_counts_only_with_its_mode_and_in_the_microcode_that_has_normals() {
        let front = [0, 0, 127];
        let far = [234, 0, 0, 0];
        let red = |with_normals, normal, by_normal| {
            lights(with_normals, far).light(&corner(normal, by_normal))[0]
        };
        assert_eq!(red(true, [0; 3], false), 76);
        assert_eq!(red(true, [0; 3], true), 0);
        assert!(red(true, front, true) > 70);
        assert_eq!(red(false, [0; 3], true), 76);
        let blue = |with_normals| lights(with_normals, far).light(&corner(front, false))[2];
        assert!(blue(true) > 200);
        assert_eq!(blue(false), 76);
    }

    #[test]
    fn an_even_number_of_lights_is_not_taken() {
        let mut lights = PointLights::new(true);
        assert_eq!([0, 48, 96, 144].map(|n| lights.set_count(n)), [true, true, false, true]);
    }
}

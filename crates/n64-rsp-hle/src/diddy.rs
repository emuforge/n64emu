//! What Rare's microcodes for Diddy Kong Racing and for Jet Force Gemini have in place of Fast3D's
//! matrices, vertices and triangles.
//!
//! The commands were learnt from display lists of the games and from what the exact RSP makes of
//! them. The rest of the microcodes is Fast3D's.

use crate::gfx_setup::Mtx;

/// Bytes of a vertex: a place of three numbers and a colour.
pub(crate) const VERTEX_BYTES: usize = 10;
/// Bytes of a triangle: flags, three vertices and the texture coordinates of each corner.
pub(crate) const TRIANGLE_BYTES: usize = 16;

/// The matrices and the place of the next vertex.
#[derive(Debug)]
pub(crate) struct Diddy {
    /// Model to clip space. A game loads one, and later chooses it by its number.
    matrices: [Mtx; 4],
    chosen: usize,
    /// Vertices are placed around the first vertex of the buffer, which stands in clip space.
    pub(crate) around_first: bool,
    /// Where vertices go that are added to those before them.
    next: usize,
    /// Jet Force Gemini's microcode: a vertex command has its first place, and matrices can be
    /// joined with the first one.
    jet: bool,
    /// What the addresses of Jet Force Gemini's matrices and vertices count from.
    bases: [u32; 2],
}

impl Diddy {
    pub(crate) fn new(jet: bool) -> Self {
        let matrices = [Mtx::IDENTITY; 4];
        Self { matrices, chosen: 0, around_first: false, next: 0, jet, bases: [0; 2] }
    }

    /// `0xBF`: where the matrices and the vertices of a model lie.
    pub(crate) fn set_bases(&mut self, w0: u32, w1: u32) {
        self.bases = [w0 & 0x00FF_FFFF, w1 & 0x00FF_FFFF];
    }

    pub(crate) fn matrix_base(&self) -> u32 {
        self.bases[0]
    }

    pub(crate) fn vertex_base(&self) -> u32 {
        self.bases[1]
    }

    pub(crate) fn jet(&self) -> bool {
        self.jet
    }

    pub(crate) fn matrix(&self) -> &Mtx {
        &self.matrices[self.chosen]
    }

    /// `0x01`: loads the matrix whose number stands in bits 22 and 23, or 16 and 17 in Jet Force
    /// Gemini, and chooses it.
    pub(crate) fn load(&mut self, w0: u32, matrix: Mtx) {
        if self.jet {
            self.chosen = (w0 >> 16 & 3) as usize;
            let joined = w0 >> 23 & 1 != 0;
            self.matrices[self.chosen] =
                if joined { matrix.mul(&self.matrices[0]) } else { matrix };
        } else {
            self.choose(w0 >> 16);
            self.matrices[self.chosen] = matrix;
        }
    }

    /// Chooses a matrix by its number times 64.
    pub(crate) fn choose(&mut self, at: u32) {
        self.chosen = (at >> 6 & 3) as usize;
    }

    /// The first place and the number of the vertices of `0x04`.
    pub(crate) fn vertices(&mut self, w0: u32) -> (usize, usize) {
        let count = (w0 >> 19 & 31) as usize;
        if self.jet {
            return ((w0 >> 9 & 0x7F) as usize, count);
        }
        let count = count + 1;
        let first = match (w0 >> 16 & 1 != 0, self.around_first) {
            (false, _) => 0,
            (true, false) => self.next,
            (true, true) => 1,
        };
        self.next = first + count;
        (first, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scaled(x: i32) -> Mtx {
        let mut m = Mtx::IDENTITY;
        m.0[0][0] = x << 16;
        m
    }

    #[test]
    fn a_loaded_matrix_is_chosen_and_stays_for_later() {
        let mut d = Diddy::new(false);
        d.load(0x0100_0040, scaled(2));
        d.load(0x0140_0040, scaled(3));
        assert_eq!(d.matrix().0[0][0], 3 << 16);
        d.choose(0);
        assert_eq!(d.matrix().0[0][0], 2 << 16);
    }

    #[test]
    fn vertices_are_added_after_those_before_or_after_the_first_of_a_sprite() {
        let mut d = Diddy::new(false);
        assert_eq!(d.vertices(0x0400_0000 | 9 << 19), (0, 10));
        assert_eq!(d.vertices(0x0401_0000 | 3 << 19), (10, 4));
        assert_eq!(d.vertices(0x0401_0000 | 3 << 19), (14, 4));
        d.around_first = true;
        assert_eq!(d.vertices(0x0401_0000 | 3 << 19), (1, 4));
    }

    #[test]
    fn a_vertex_command_of_jet_force_gemini_has_its_first_place() {
        let mut d = Diddy::new(true);
        assert_eq!(d.vertices(0x0410_001C), (0, 2));
        assert_eq!(d.vertices(0x0418_0000 | 12 << 9 | 28), (12, 3));
    }
}

//! The highlight of `F3DFLX.Rej`, which is `F3DLX.Rej` with another use of `G_TEXTURE_GEN`.
//!
//! The alpha of a lit vertex comes from a table of 256 entries that the display list loads with
//! command `0xD6`. The entry is 128 plus the dot product of the normal with a vector, which lies in
//! the place of the second `LookAt` light. Texture coordinates stay the vertex's own. All of it was
//! watched on the exact RSP with our own tables, vectors and vertices.

/// The command `0xD6` as it loads the table: 256 bytes to `0x8B0` of the RSP's memory.
pub(crate) const LOAD_TABLE: u32 = 0xD622_C0FF;

#[derive(Debug)]
pub(crate) struct Highlight {
    /// Of any length. The microcode makes it one long after the model matrix, as it does with a
    /// light, but not when it is short (under about 1/16): this is not followed here.
    pub vector: [f32; 3],
    /// Before it is loaded, the microcode reads what its memory happens to hold.
    pub table: Option<[u8; 256]>,
}

impl Highlight {
    pub fn new() -> Self {
        Self { vector: [0.0; 3], table: None }
    }

    /// Takes the vector from the 16 bytes of the second `LookAt` light.
    pub fn load_vector(&mut self, raw: &[u8; 16]) {
        self.vector = std::array::from_fn(|i| {
            f32::from(i16::from_be_bytes([raw[8 + i * 2], raw[9 + i * 2]])) / 32768.0
        });
    }

    /// The alpha of a vertex with this normal, for the vector in the model's space.
    pub fn alpha(&self, vector: [f32; 3], normal: [i8; 3]) -> u8 {
        // The largest number of the vector unit is a little less than one.
        let part = |(v, n): (&f32, i8)| v.min(32767.0 / 32768.0) * f32::from(n);
        let dot: f32 = vector.iter().zip(normal).map(part).sum();
        let entry = (dot.floor() as i32 + 128).clamp(0, 255);
        self.table.map_or(0, |table| table[entry as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_follows_the_normal_as_on_the_exact_rsp() {
        let mut highlight = Highlight::new();
        // The table holds its own numbers.
        highlight.table = Some(std::array::from_fn(|i| i as u8));
        let half = 0.5f32.sqrt();
        for (vector, normal, expected) in [
            ([1.0, 0.0, 0.0], [127, 0, 0], 254),
            ([1.0, 0.0, 0.0], [-100, 0, 0], 28),
            ([half, half, 0.0], [0, 100, 0], 198),
            ([half, half, 0.0], [120, 120, 0], 255),
            ([half, half, 0.0], [-120, -120, 0], 0),
        ] {
            assert_eq!(highlight.alpha(vector, normal), expected, "{vector:?} {normal:?}");
        }
    }
}

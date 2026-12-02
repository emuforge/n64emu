//! Puts the two fields of an interlaced picture together.

use crate::{Parity, Picture};

/// Makes a whole picture of each field and the one before it, for whoever shows them.
///
/// **It is no part of the console.** [`Console::picture`](crate::Console::picture) gives one field, which depends on nothing but the
/// console. This keeps the last field as well, so what it gives depends on which pictures it was given. It is not in a
/// state, and nothing that compares pictures should use it.
///
/// **Its first picture has each row of the one field twice,** and so has the first one after a state was loaded
/// ([`Weaver::forget`]), and each one that does not come right after one of the other field and the same size.
#[derive(Clone, Debug, Default)]
pub struct Weaver {
    last: Vec<u8>,
    /// What the last field was, and its number.
    of: Option<(Picture, u64)>,
    woven: Vec<u8>,
}

impl Weaver {
    /// Forgets the last field. It is needed after a state was loaded, and when the game changes.
    pub fn forget(&mut self) {
        self.of = None;
    }

    /// Takes a picture and its frame's number, which is one more for each frame. It gives the whole picture, with its width and height. One that is
    /// not interlaced is given back as it is.
    pub fn weave<'a>(
        &'a mut self,
        picture: Picture,
        frame: u64,
        rgba: &'a [u8],
    ) -> (&'a [u8], (u32, u32)) {
        let Picture { width, height, field, .. } = picture;
        let row = width as usize * 4;
        let Some(field) = field.filter(|_| row > 0 && rgba.len() == row * height as usize) else {
            self.of = None;
            return (rgba, (width, height));
        };
        let other = match field {
            Parity::Even => Parity::Odd,
            Parity::Odd => Parity::Even,
        };
        let before = Picture { field: Some(other), ..picture };
        let fits = self.of.is_some_and(|(of, at)| of == before && at.wrapping_add(1) == frame);
        self.woven.clear();
        for at in (0..rgba.len()).step_by(row) {
            let now = &rgba[at..at + row];
            let last = if fits { &self.last[at..at + row] } else { now };
            let (first, second) = if field == Parity::Even { (now, last) } else { (last, now) };
            self.woven.extend_from_slice(first);
            self.woven.extend_from_slice(second);
        }
        self.last.clear();
        self.last.extend_from_slice(rgba);
        self.of = Some((picture, frame));
        (&self.woven, (width, height * 2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field with one dot in each of its two rows.
    fn field(parity: Parity, rows: [u8; 2]) -> (Picture, Vec<u8>) {
        let picture = Picture { width: 1, height: 2, field: Some(parity), ..Picture::default() };
        (picture, rows.iter().flat_map(|&row| [row; 4]).collect())
    }

    fn weave(weaver: &mut Weaver, (picture, rgba): &(Picture, Vec<u8>), frame: u64) -> Vec<u8> {
        let (woven, size) = weaver.weave(*picture, frame, rgba);
        assert_eq!(size, (1, 4));
        woven.iter().copied().step_by(4).collect()
    }

    #[test]
    fn two_fields_that_follow_each_other_become_one_picture() {
        let mut weaver = Weaver::default();
        let even = field(Parity::Even, [1, 2]);
        let odd = field(Parity::Odd, [3, 4]);
        assert_eq!(weave(&mut weaver, &even, 7), [1, 1, 2, 2]);
        assert_eq!(weave(&mut weaver, &odd, 8), [1, 3, 2, 4]);
        assert_eq!(weave(&mut weaver, &even, 9), [1, 3, 2, 4]);
        // Not the other field, not the next frame, and after a state
        assert_eq!(weave(&mut weaver, &even, 10), [1, 1, 2, 2]);
        assert_eq!(weave(&mut weaver, &odd, 12), [3, 3, 4, 4]);
        weaver.forget();
        assert_eq!(weave(&mut weaver, &even, 13), [1, 1, 2, 2]);
    }

    #[test]
    fn a_picture_that_is_not_interlaced_is_given_back() {
        let mut weaver = Weaver::default();
        let picture = Picture { width: 1, height: 1, field: None, ..Picture::default() };
        assert_eq!(weaver.weave(picture, 0, &[1, 2, 3, 4]), (&[1, 2, 3, 4][..], (1, 1)));
        // Neither does one whose size is wrong stop it
        let wrong = Picture { width: 5, height: 5, field: Some(Parity::Odd), ..Picture::default() };
        assert_eq!(weaver.weave(wrong, 1, &[9]), (&[9][..], (5, 5)));
    }
}

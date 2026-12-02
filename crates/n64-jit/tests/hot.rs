//! The hot list's bytes: they come back as they were, and no bytes make reading them panic.

use n64_jit::{HotList, Source};

/// Numbers that look random and are the same in each run (xorshift64*).
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn list(numbers: &mut Numbers) -> HotList {
    let units = (0..numbers.below(6))
        .map(|_| {
            let words = (0..numbers.below(40)).map(|_| numbers.next() as u32).collect();
            let source = Source {
                space: numbers.next() as u8,
                address: numbers.next(),
                mode: numbers.next() as u32,
                words,
            };
            (source, (0..numbers.below(5)).map(|_| numbers.next()).collect())
        })
        .collect();
    HotList { front_end: *b"TOY ", units }
}

#[test]
fn a_list_comes_back_from_its_bytes_as_it_was() {
    let mut numbers = Numbers(0x1234_5678);
    for _ in 0..200 {
        let list = list(&mut numbers);
        assert_eq!(HotList::from_bytes(&list.to_bytes()), Some(list));
    }
    assert_eq!(HotList::from_bytes(&HotList::default().to_bytes()), Some(HotList::default()));
}

#[test]
fn the_bytes_begin_with_the_magic_number_the_version_and_the_front_end_in_little_endian() {
    let list = HotList {
        front_end: *b"RSP ",
        units: vec![(
            Source { space: 2, address: 0x1000, mode: 3, words: [0xAABB_CCDD].into() },
            vec![0x1004],
        )],
    };
    let bytes = list.to_bytes();
    assert_eq!(bytes[..8], *b"n64jhot\0");
    assert_eq!(bytes[8..12], 1u32.to_le_bytes());
    assert_eq!(bytes[12..16], *b"RSP ");
    assert_eq!(bytes[16..20], 1u32.to_le_bytes());
    assert_eq!(bytes[20], 2);
    assert_eq!(bytes[21..25], 3u32.to_le_bytes());
    assert_eq!(bytes[25..33], 0x1000u64.to_le_bytes());
    assert_eq!(bytes[33..37], 1u32.to_le_bytes());
    assert_eq!(bytes[37..41], 0xAABB_CCDDu32.to_le_bytes());
    assert_eq!(bytes[41..45], 1u32.to_le_bytes());
    assert_eq!(bytes[45..53], 0x1004u64.to_le_bytes());
    assert_eq!(bytes.len(), 53);
}

#[test]
fn bytes_that_are_cut_off_or_have_more_after_the_list_are_no_list() {
    let mut numbers = Numbers(99);
    for _ in 0..50 {
        let bytes = list(&mut numbers).to_bytes();
        for end in 0..bytes.len() {
            assert_eq!(HotList::from_bytes(&bytes[..end]), None, "{end} of {}", bytes.len());
        }
        let mut more = bytes.clone();
        more.push(0);
        assert_eq!(HotList::from_bytes(&more), None);
    }
}

#[test]
fn a_list_of_another_version_or_without_the_magic_number_is_no_list() {
    let mut bytes = HotList::default().to_bytes();
    bytes[8] = 2;
    assert_eq!(HotList::from_bytes(&bytes), None);
    let mut bytes = HotList::default().to_bytes();
    bytes[0] = b'N';
    assert_eq!(HotList::from_bytes(&bytes), None);
}

#[test]
fn random_and_changed_bytes_never_make_reading_panic() {
    let mut numbers = Numbers(7);
    for _ in 0..20_000 {
        // Random bytes, with the right beginning half of the time, so that the counts are read too
        let length = numbers.below(200) as usize;
        let mut bytes: Vec<u8> = (0..length).map(|_| numbers.next() as u8).collect();
        if numbers.below(2) == 0 && bytes.len() >= 12 {
            bytes[..8].copy_from_slice(b"n64jhot\0");
            bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        }
        let _ = HotList::from_bytes(&bytes);
    }
    for _ in 0..2000 {
        // A list with some of its bytes changed: huge counts among them
        let mut bytes = list(&mut numbers).to_bytes();
        for _ in 0..1 + numbers.below(4) {
            let at = numbers.below(bytes.len() as u64) as usize;
            bytes[at] = numbers.next() as u8;
        }
        if let Some(list) = HotList::from_bytes(&bytes) {
            assert_eq!(list.to_bytes(), bytes);
        }
    }
    // Counts of u32::MAX with no bytes after them
    let mut bytes = HotList::default().to_bytes();
    bytes[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(HotList::from_bytes(&bytes), None);
    bytes.extend([0; 13]);
    bytes.extend(u32::MAX.to_le_bytes());
    assert_eq!(HotList::from_bytes(&bytes), None);
}

#[test]
fn several_lists_come_back_from_their_bytes_and_one_that_cannot_be_read_is_left_out() {
    let mut numbers = Numbers(4242);
    for _ in 0..100 {
        let lists: Vec<HotList> = (0..numbers.below(4)).map(|_| list(&mut numbers)).collect();
        let bytes = HotList::join(&lists);
        assert_eq!(HotList::split(&bytes), Some(lists.clone()));
        for end in 0..bytes.len() {
            assert_eq!(HotList::split(&bytes[..end]), None);
        }
    }
    // A list of another version among them
    let lists = [list(&mut numbers), list(&mut numbers)];
    let mut bytes = HotList::join(&lists);
    bytes[16 + 4 + 8] = 9;
    assert_eq!(HotList::split(&bytes), Some(vec![lists[1].clone()]));
    // Random bytes with the right beginning
    for _ in 0..20_000 {
        let mut bytes: Vec<u8> = (0..numbers.below(120)).map(|_| numbers.next() as u8).collect();
        if bytes.len() >= 12 {
            bytes[..8].copy_from_slice(b"n64jhots");
            bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        }
        let _ = HotList::split(&bytes);
    }
}
